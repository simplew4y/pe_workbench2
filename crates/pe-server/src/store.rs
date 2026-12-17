use crate::{bad, conflict, not_found, App};
use anyhow::Result;
use pe_core::{ProjectId, SessionId, TurnId};
use pe_store::Store;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};
pub fn db(root: &Path) -> Result<Connection> {
    let c = Connection::open(root.join("research.sqlite"))?;
    c.busy_timeout(Duration::from_secs(10))?;
    c.pragma_update(None, "foreign_keys", "ON")?;
    Ok(c)
}
fn catalog(a: &App) -> Result<Connection> {
    let c = Connection::open(a.config.data_dir.join("projects.sqlite"))?;
    c.busy_timeout(Duration::from_secs(10))?;
    Ok(c)
}
fn provision(a: &App, id: &str, name: &str) -> Result<PathBuf> {
    let root = a.config.data_dir.join("projects").join(id);
    for f in ["uploads", "exports"] {
        std::fs::create_dir_all(root.join(f))?;
    }
    let store = Store::open(root.join("research.sqlite"))?;
    let c = db(&root)?;
    if !c.query_row(
        "SELECT EXISTS(SELECT 1 FROM projects WHERE id=?)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        store.create_project(
            &ProjectId(id.into()),
            name,
            root.to_str().ok_or_else(|| bad("项目路径无效"))?,
        )?;
    }
    c.execute_batch("CREATE TABLE IF NOT EXISTS web_sessions(id TEXT PRIMARY KEY,title TEXT NOT NULL,model TEXT NOT NULL,thinking TEXT NOT NULL,created TEXT NOT NULL,updated TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS web_session_files(session TEXT PRIMARY KEY REFERENCES web_sessions(id), attachments TEXT NOT NULL);
 CREATE TABLE IF NOT EXISTS web_turns(id TEXT PRIMARY KEY,session TEXT NOT NULL REFERENCES web_sessions(id),question TEXT NOT NULL,started TEXT NOT NULL,finished TEXT,status TEXT NOT NULL,reason TEXT NOT NULL DEFAULT '',tools TEXT NOT NULL DEFAULT '[]',revised INTEGER NOT NULL DEFAULT 0);
 CREATE TABLE IF NOT EXISTS web_turn_files(turn_id TEXT PRIMARY KEY REFERENCES web_turns(id) ON DELETE CASCADE, attachments TEXT NOT NULL, inherited INTEGER NOT NULL DEFAULT 0);
 CREATE TABLE IF NOT EXISTS web_materials(id TEXT PRIMARY KEY, visible INTEGER NOT NULL DEFAULT 1);")?;
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS web_settings(key TEXT PRIMARY KEY,value NOT NULL)",
    )?;
    c.execute_batch(include_str!("business.sql"))?;
    c.execute_batch(include_str!("tracking.sql"))?;
    c.execute(
        "INSERT OR REPLACE INTO web_settings(key,value) VALUES('asr_enabled',?)",
        [a.config.asr_enabled],
    )?;
    Ok(root)
}
pub fn init(a: &App) -> Result<()> {
    let c = catalog(a)?;
    c.execute_batch("CREATE TABLE IF NOT EXISTS catalog(id TEXT PRIMARY KEY,name TEXT NOT NULL,note TEXT NOT NULL,accent TEXT NOT NULL,deleted INTEGER NOT NULL DEFAULT 0)")?;
    c.execute("INSERT OR IGNORE INTO catalog(id,name,note,accent) VALUES('default','默认投研项目','Rust 本地工作台','slate')",[])?;
    let mut stmt = c.prepare("SELECT id,name FROM catalog WHERE deleted=0")?;
    for row in stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))? {
        let (id, n) = row?;
        let root = provision(a, &id, &n)?;
        db(&root)?.execute("UPDATE web_turns SET status='cancelled',reason='服务重启，轮次已中断',finished=strftime('%Y-%m-%dT%H:%M:%fZ','now') WHERE status='running' AND NOT EXISTS(SELECT 1 FROM turn_events e WHERE e.turn_id=web_turns.id AND e.kind='research.delivery')",[])?;
        recover_review(&root, &id)?;
        crate::materials::recover_uploads(&root, &id)?;
        crate::business::recover(&root)?;
    }
    Ok(())
}
fn recover_review(root: &Path, project: &str) -> Result<()> {
    let c = db(root)?;
    let mut store = Store::open(root.join("research.sqlite"))?;
    let mut query=c.prepare("SELECT DISTINCT t.session FROM web_turns t JOIN turn_events p ON p.turn_id=t.id AND p.project_id=? AND p.seq=1 WHERE json_extract(p.payload_json,'$.status')='pending' AND NOT EXISTS(SELECT 1 FROM turn_events done WHERE done.project_id=p.project_id AND done.turn_id=t.id AND done.seq=3)")?;
    let sessions = query
        .query_map([project], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let project = ProjectId(project.into());
    for session in sessions {
        let session = SessionId(session);
        for mut out in store.session_deliveries(&project, &session)? {
            if out["status"] != "pending" {
                continue;
            }
            let turn = TurnId(out["id"].as_str().expect("durable turn id").to_owned());
            let reason = "服务重启时独立审校尚未完成";
            let mut audit = out["audit"].as_array().cloned().unwrap_or_default();
            audit.push(json!({"status":"Unavailable","reason":reason}));
            out["audit"] = json!(audit);
            out["reason"] = json!(reason);
            out["status"] = json!("partial");
            store.complete_review(
                &project,
                &session,
                &turn,
                &serde_json::from_value(out["timing"].clone())?,
                &out,
                &json!(audit),
            )?;
        }
    }
    c.execute("UPDATE web_turns SET status='delivered',finished=coalesce(finished,strftime('%Y-%m-%dT%H:%M:%fZ','now')) WHERE status='running' AND EXISTS(SELECT 1 FROM turn_events e WHERE e.turn_id=web_turns.id AND e.kind='research.delivery')",[])?;
    Ok(())
}
pub fn project_path(a: &App, id: &str) -> Result<PathBuf> {
    if !catalog(a)?.query_row(
        "SELECT EXISTS(SELECT 1 FROM catalog WHERE id=? AND deleted=0)",
        [id],
        |r| r.get::<_, bool>(0),
    )? {
        return Err(not_found());
    }
    Ok(a.config.data_dir.join("projects").join(id))
}
pub fn projects(a: &App) -> Result<Value> {
    let c = catalog(a)?;
    let mut st =
        c.prepare("SELECT id,name,note,accent FROM catalog WHERE deleted=0 ORDER BY rowid")?;
    let vals=st.query_map([],|r|Ok(json!({"id":r.get::<_,String>(0)?,"name":r.get::<_,String>(1)?,"note":r.get::<_,String>(2)?,"accent":r.get::<_,String>(3)?})))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(vals))
}
fn string<'a>(v: &'a Value, key: &str, default: &'a str) -> Result<&'a str> {
    v.get(key).map_or(Ok(default), |x| {
        x.as_str().ok_or_else(|| bad("字段必须是字符串"))
    })
}
pub fn create(a: &App, v: &Value) -> Result<Value> {
    let _guard = a.writes.lock().unwrap();
    let id = pe_agent::turn_id();
    let n = string(v, "name", "")?.trim();
    if n.is_empty() {
        return Err(bad("需要项目名称"));
    }
    let note = string(v, "note", "")?;
    let accent = string(v, "accent", "slate")?;
    provision(a, &id, n)?;
    catalog(a)?.execute(
        "INSERT INTO catalog(id,name,note,accent) VALUES(?,?,?,?)",
        params![id, n, note, accent],
    )?;
    Ok(json!({"id":id,"name":n,"note":note,"accent":accent}))
}
pub fn patch(a: &App, id: &str, v: &Value) -> Result<Value> {
    let _guard = a.writes.lock().unwrap();
    a.project(id)?;
    let c = catalog(a)?;
    let (n, note, accent): (String, String, String) = c.query_row(
        "SELECT name,note,accent FROM catalog WHERE id=?",
        [id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    let n = string(v, "name", &n)?.trim();
    if n.is_empty() {
        return Err(bad("需要项目名称"));
    }
    let note = string(v, "note", &note)?;
    let accent = string(v, "accent", &accent)?;
    c.execute(
        "UPDATE catalog SET name=?,note=?,accent=? WHERE id=?",
        params![n, note, accent, id],
    )?;
    Ok(json!({"id":id,"name":n,"note":note,"accent":accent}))
}
pub fn delete(a: &App, id: &str) -> Result<Value> {
    let _guard = a.writes.lock().unwrap();
    a.project(id)?;
    if id == "default" || a.jobs.lock().unwrap().get(id).copied().unwrap_or(0) > 0 {
        return Err(conflict("默认项目或运行中的项目不能删除"));
    }
    catalog(a)?.execute("UPDATE catalog SET deleted=1 WHERE id=?", [id])?;
    Ok(json!({"deleted":true,"id":id}))
}
pub fn now(c: &Connection) -> Result<String> {
    Ok(
        c.query_row("SELECT strftime('%Y-%m-%dT%H:%M:%fZ','now')", [], |r| {
            r.get(0)
        })?,
    )
}
fn session_row(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let model: String = r.get(2)?;
    Ok(
        json!({"id":r.get::<_,String>(0)?,"title":r.get::<_,String>(1)?,"model":model,"thinkingLevel":r.get::<_,String>(3)?,"createdAt":r.get::<_,String>(4)?,"updatedAt":r.get::<_,String>(5)?,"thinkingLevels":crate::chat::levels(&model)}),
    )
}
pub fn sessions(root: &Path) -> Result<Value> {
    let c = db(root)?;
    let mut q=c.prepare("SELECT id,title,model,thinking,created,updated FROM web_sessions ORDER BY updated DESC,rowid DESC")?;
    let rows = q
        .query_map([], session_row)?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(json!(rows))
}
pub fn session(c: &Connection, id: &str) -> Result<Value> {
    c.query_row(
        "SELECT id,title,model,thinking,created,updated FROM web_sessions WHERE id=?",
        [id],
        session_row,
    )
    .optional()?
    .ok_or_else(not_found)
}
