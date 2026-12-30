//! The desk is private UI state in the project's own database. It is deliberately
//! outside materials, transcripts, search and Agent prompts. Only files explicitly
//! attached to a turn cross that boundary.
use crate::{bad, business, conflict, not_found, store, transport, App};
use anyhow::Result;
use hyper::{body::Incoming, Method, StatusCode};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{collections::BTreeMap, path::Path};

const LIMIT: usize = 32 * 1024 * 1024;

fn snapshot(db: &Connection) -> Result<Value> {
    let saved = db
        .query_row(
            "SELECT r.value, s.value FROM web_settings r CROSS JOIN web_settings s
         WHERE r.key='desk.revision' AND s.key='desk.state'",
            [],
            |row| Ok((row.get::<_, u64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((revision, data)) = saved else {
        return Ok(json!({"revision":0,"state":null}));
    };
    let state: Value = serde_json::from_str(&data)?;
    Ok(json!({"revision":revision,"state":state}))
}

fn save(db: &mut Connection, input: Value) -> Result<Value> {
    let expected = input["revision"]
        .as_u64()
        .ok_or_else(|| bad("缺少工作区版本号"))?;
    let state = &input["state"];
    if state["schema"] != 1
        || !state["projects"].is_array()
        || !state["settings"].is_object()
        || state["personal"] == true
    {
        return Err(bad("请检查工作区数据格式，个人演示不能写入项目"));
    }
    let data = serde_json::to_string(state)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = tx
        .query_row(
            "SELECT value FROM web_settings WHERE key='desk.revision'",
            [],
            |row| row.get::<_, u64>(0),
        )
        .optional()?
        .unwrap_or(0);
    if expected != current {
        return Err(conflict(
            "其他窗口已更新工作区。请先复制未保存的改动，刷新后再编辑。",
        ));
    }
    let revision = current + 1;
    tx.execute(
        "INSERT OR REPLACE INTO web_settings(key,value) VALUES('desk.revision',?),('desk.state',?)",
        params![revision, data],
    )?;
    tx.commit()?;
    Ok(json!({"revision":revision}))
}

// Return only the indexes. Existing preview payloads can include large excerpts
// and must not be fetched just to resolve one attachment.
fn originals(db: &Connection, project: &str, hash: Option<&String>) -> Result<Value> {
    let mut query = db.prepare(
        "SELECT m.id, v.version, v.blob_sha256, v.size_bytes, v.version=m.latest_version
         FROM web_materials w JOIN materials m ON m.id=w.id
         JOIN material_versions v ON v.material_id=m.id AND v.project_id=m.project_id
         WHERE w.visible=1 AND m.kind NOT IN ('tracking','report')
           AND m.project_id=?1 AND (?2 IS NULL OR v.blob_sha256=?2)
         ORDER BY (v.version=m.latest_version) DESC, v.rowid DESC",
    )?;
    let rows = query.query_map(params![project,hash], |row| {
        Ok(json!({"materialId": row.get::<_,String>(0)?, "version":row.get::<_,u32>(1)?,
            "id":row.get::<_,String>(2)?, "size":row.get::<_,u64>(3)?, "current":row.get::<_,bool>(4)?}))
    })?;
    Ok(Value::Array(rows.collect::<rusqlite::Result<_>>()?))
}

// Called under the existing upload write lock. Normal Workbench uploads still
// version by filename. The new desk can contain unrelated files named alike:
// never advance a previous owner's head merely because the names coincide.
pub(super) fn upload_name(root: &Path, project: &str, name: &str, hash: &str) -> Result<String> {
    let db = store::db(root)?;
    let path = Path::new(name);
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
    let current = db
        .query_row(
            "SELECT m.id FROM web_materials w JOIN materials m ON w.id=m.id
         JOIN material_versions v ON m.id=v.material_id AND v.version=m.latest_version
         WHERE w.visible=1 AND m.kind NOT IN ('tracking','report')
           AND m.project_id=?1 AND v.blob_sha256=?2
           AND lower(substr(m.id,-length(?3)))=lower(?3)
         ORDER BY (m.id=?4) DESC LIMIT 1",
            params![project, hash, format!(".{ext}"), name],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    if let Some(existing) = current {
        return Ok(existing);
    }
    let available = |candidate: &str| -> Result<bool> {
        Ok(!db.query_row(
            "SELECT EXISTS(SELECT 1 FROM materials WHERE id=?)",
            [candidate],
            |r| r.get::<_, bool>(0),
        )? && !root.join("uploads").join(candidate).try_exists()?)
    };
    if available(name)? {
        return Ok(name.to_owned());
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("原件");
    let suffix = format!(
        " ({}){}{}",
        &hash[..12],
        if ext.is_empty() { "" } else { "." },
        ext
    );
    let len = stem.floor_char_boundary(255usize.saturating_sub(suffix.len()));
    let candidate = format!("{}{suffix}", &stem[..len]);
    transport::name(&candidate)?;
    if !available(&candidate)? {
        return Err(conflict("同名文件已存在，请使用不同的文件名。"));
    }
    Ok(candidate)
}

pub(super) async fn route(
    app: &App,
    project: &str,
    root: &Path,
    tail: &[&str],
    method: &Method,
    q: &BTreeMap<String, String>,
    body: Incoming,
) -> Result<transport::Reply> {
    let result = match tail {
        [] if method == Method::GET => snapshot(&store::db(root)?)?,
        [] if method == Method::PUT => {
            let bytes = transport::bytes(body, LIMIT).await?;
            let app = app.clone();
            let project = project.to_owned();
            tokio::task::spawn_blocking(move || -> Result<Value> {
                let request =
                    serde_json::from_slice(&bytes).map_err(|_| bad("工作区数据必须为 JSON"))?;
                let root = app.project(&project)?;
                save(&mut store::db(&root)?, request)
            })
            .await??
        }
        ["originals"] if method == Method::GET => {
            originals(&store::db(root)?, project, q.get("sha256"))?
        }
        ["notifications", id, "resolve"] if method == Method::POST => {
            // Acknowledging the notice is independent of any underlying approval.
            let _guard = app.writes.lock().unwrap();
            let mut db = store::db(&app.project(project)?)?;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let at = store::now(&tx)?;
            let changed = tx.execute(
                "UPDATE notifications SET read=1,read_at=coalesce(read_at,?1),
                   meta_json=json_insert(meta_json,'$.resolvedAt',?1)
                 WHERE id=?2 AND kind!='desk-market'",
                params![at, id],
            )?;
            if changed == 0 {
                return Err(not_found());
            }
            let notice = business::one(&tx, &format!("{} WHERE id=?", business::NOTICES), [id])?;
            tx.commit()?;
            business::emit(
                app,
                project,
                "notification.updated",
                "notification",
                &notice,
            );
            notice
        }
        _ => return Err(not_found()),
    };
    Ok(transport::json_response(StatusCode::OK, result))
}
