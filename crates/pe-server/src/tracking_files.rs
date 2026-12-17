use crate::{bad, business as b, conflict, store, transport};
use anyhow::{Context, Result};
use rusqlite::{params, Connection};
use serde_json::Value;
use std::{
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
};

pub fn hash(path: &Path) -> Result<String> {
    Ok(pe_store::hash_stream(fs::File::open(path)?, io::sink())?.0)
}
pub fn parent(root: &Path, rel: &str) -> Result<PathBuf> {
    let rel = transport::relative(rel)?;
    let mut dir = root.canonicalize()?;
    for segment in rel.parent().context("缺少目录")?.components() {
        dir.push(segment);
        match fs::symlink_metadata(&dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return Err(bad("跟踪文件目录无效")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&dir)?,
            Err(e) => return Err(e.into()),
        }
    }
    Ok(dir)
}
pub fn head(c: &Connection, id: &str) -> Result<Value> {
    b::one(c,"SELECT json_object('id',m.id,'name',m.name,'version',v.version,'sha256',v.blob_sha256,'blob',v.rel_path,'rel',f.rel) FROM materials m JOIN material_versions v ON v.material_id=m.id AND v.version=m.latest_version JOIN tracking_files f ON f.id=m.id WHERE m.id=?",[id])
}
pub fn check(root: &Path, h: &Value) -> Result<PathBuf> {
    let verify = |key| -> Result<PathBuf> {
        let p = transport::inside(root, b::required(h, key)?)
            .map_err(|_| conflict("工作文件或归档已变化"))?;
        if hash(&p)? != h["sha256"] {
            return Err(conflict("工作文件 SHA-256 已变化"));
        }
        Ok(p)
    };
    verify("rel")?;
    verify("blob")
}
pub fn register(
    c: &Connection,
    root: &Path,
    p: &str,
    id: &str,
    rel: &str,
    reader: impl Read,
) -> Result<Value> {
    let parent_hash = pe_store::hash_stream(p.as_bytes(), io::sink())?.0;
    let dir = parent(root, &format!("blobs/{parent_hash}/content"))?;
    let mut temp = tempfile::NamedTempFile::new_in(&dir)?;
    let (sha, size) = pe_store::hash_stream(reader, &mut temp)?;
    temp.as_file().sync_all()?;
    let immutable = dir.join(&sha);
    match temp.persist_noclobber(&immutable) {
        Ok(_) => {}
        Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
            if hash(&immutable)? != sha {
                return Err(conflict("归档哈希不匹配"));
            }
        }
        Err(e) => return Err(e.error.into()),
    }
    let target = transport::relative(rel)?;
    let name = target
        .file_name()
        .and_then(|f| f.to_str())
        .context("文件名无效")?;
    let at = store::now(c)?;
    c.execute("INSERT INTO materials(id,project_id,name,kind,updated_at) VALUES(?,?,?,'tracking',?) ON CONFLICT(id) DO NOTHING",params![id,p,name,at])?;
    c.execute(
        "INSERT OR IGNORE INTO tracking_files VALUES(?,?)",
        params![id, rel],
    )?;
    c.execute("INSERT OR IGNORE INTO web_materials VALUES(?,1)", [id])?;
    let n:i64=c.query_row("UPDATE materials SET latest_version=latest_version+1,updated_at=? WHERE project_id=? AND id=? RETURNING latest_version",params![at,p,id],|r|r.get(0))?;
    c.execute("INSERT INTO material_versions(material_id,version,project_id,rel_path,blob_sha256,size_bytes,parsed_at,summary_json) VALUES(?,?,?,?,?,?,?,?)",params![id,n,p,format!("blobs/{parent_hash}/{sha}"),sha,size,at,if name.ends_with(".xlsx"){r#"{"type":"workbook"}"#}else{r#"{"type":"text"}"#}])?;
    c.execute("UPDATE facts SET lifecycle='stale' WHERE material_id=? AND project_id=? AND lifecycle='active'",params![id,p])?;
    c.execute("INSERT OR IGNORE INTO tracking_sync VALUES(?)", [id])?;
    head(c, id)
}
// SQLite is the commit point. Replay a committed group of file mirrors following
// interruption between the database commit and the last atomic rename.
pub fn sync(c: &Connection, root: &Path) -> Result<()> {
    for id in b::rows(
        c,
        "SELECT json_quote(id) FROM tracking_sync ORDER BY rowid",
        [],
    )? {
        let id = id.as_str().unwrap();
        let h = head(c, id)?;
        let rel = b::required(&h, "rel")?;
        let dir = parent(root, rel)?;
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        let (sha, _) = pe_store::hash_stream(
            fs::File::open(transport::inside(root, b::required(&h, "blob")?)?)?,
            &mut temp,
        )?;
        if sha != h["sha256"] {
            return Err(conflict("恢复归档哈希不匹配"));
        }
        temp.as_file().sync_all()?;
        temp.persist(root.join(rel))?;
        c.execute("DELETE FROM tracking_sync WHERE id=?", [id])?;
    }
    Ok(())
}
pub fn is_controlled(id: &str) -> bool {
    id.starts_with("working:") || id.starts_with("state:")
}
