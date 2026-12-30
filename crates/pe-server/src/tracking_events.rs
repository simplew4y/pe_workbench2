use crate::{
    bad, business as b, not_found, store,
    tracking::{base, s},
    App,
};
use anyhow::Result;
use hyper::{Method, StatusCode};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
pub fn safe_url(raw: &str) -> Option<String> {
    url::Url::parse(raw)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
        .map(|u| u.to_string())
}
pub fn list(c: &Connection, id: &str) -> Result<Vec<Value>> {
    b::rows(
        c,
        "SELECT payload FROM source_events WHERE tracking_id=? ORDER BY rowid DESC LIMIT 100",
        [id],
    )
}
fn insert(
    c: &Connection,
    id: &str,
    key: &str,
    body: &Value,
    adapter: &str,
) -> Result<Option<Value>> {
    let eid = pe_agent::turn_id();
    let at = store::now(c)?;
    let url = safe_url(s(body, "url"));
    let e = json!({
        "id": eid,
        "trackingId": id,
        "adapter": adapter,
        "title": b::required(body,"title")?,
        "url": url,
        "domain": url.as_deref().and_then(|u|url::Url::parse(u).ok()).and_then(|u|u.host_str().map(str::to_owned)),
        "publishedAt": body["publishedAt"],
        "createdAt": at,
        "sourceTier": body["sourceTier"].as_u64(),
        "sourceLabel": if adapter=="manual" {"人工录入"} else {"本地材料版本"},
        "triageStatus": "pending",
        "payload": {"snippet":s(body,"snippet"),"content":s(body,"content"),"materialId":body["materialId"],"version":body["version"],"sha256":body["sha256"]}
    });
    let n = c.execute(
        "INSERT INTO source_events VALUES(?,?,?,?) ON CONFLICT(tracking_id,source_key) DO NOTHING",
        params![eid, id, key, e.to_string()],
    )?;
    Ok((n != 0).then_some(e))
}
pub fn refresh(a: &App, p: &str, c: &mut Connection, id: &str) -> Result<Value> {
    let t = base(c, id)?;
    let tx = c.transaction()?;
    let rows=b::rows(&tx,"SELECT json_object('materialId',m.id,'version',v.version,'sha256',v.blob_sha256,'title',m.name) FROM materials m JOIN material_versions v ON v.material_id=m.id JOIN web_materials w ON w.id=m.id AND w.visible WHERE m.project_id=? AND m.kind!='tracking' AND m.id!=? ORDER BY v.rowid",params![p,t["targetId"].as_str()])?;
    let mut added = vec![];
    for row in rows {
        let key = format!("material/{}/{}", s(&row, "materialId"), row["version"]);
        if let Some(e) = insert(&tx, id, &key, &row, "local_material")? {
            added.push(e);
        }
    }
    let at = store::now(&tx)?;
    tx.execute(
        "UPDATE trackings SET next_poll_at=?,config=json_set(config,'$.lastPolledAt',?) WHERE id=?",
        params![b::next(1_800_000, None)?, at, id],
    )?;
    if !added.is_empty() {
        queue_events(&tx, id, &at)?;
    }
    tx.commit()?;
    for e in &added {
        b::emit(a, p, "event.created", "event", e);
    }
    Ok(
        json!({"trackingId":id,"results":[{"id":"local_material","events":added.len(),"added":added.len(),"at":at}],"events":list(c,id)?}),
    )
}
fn queue_events(c: &Connection, id: &str, at: &str) -> Result<()> {
    c.execute("UPDATE monitor_items SET next_at=? WHERE tracking_id=? AND json_extract(item,'$.frequency')='event' AND json_extract(item,'$.enabled') AND json_extract(item,'$.status')!='retired'",params![at,id])?;
    Ok(())
}
pub fn route(
    a: &App,
    p: &str,
    c: &mut Connection,
    id: &str,
    tail: &[&str],
    m: &Method,
    v: &Value,
) -> Result<b::Response> {
    base(c, id)?;
    match tail {
        [] if m == Method::GET => {
            let binding=b::one(c,"SELECT json_object('id','local_material','adapter','local_material','enabled',json(iif(enabled,'true','false')),'intervalMinutes',30,'lastPolledAt',json_extract(config,'$.lastPolledAt'),'nextPollAt',iif(enabled,next_poll_at,NULL)) FROM trackings WHERE id=?",[id])?;
            b::ok(json!({"trackingId":id,"events":list(c,id)?,"bindings":[binding]}))
        }
        [] if m == Method::POST => {
            if s(v, "title").trim().is_empty() {
                return Err(bad("title 不能为空"));
            }
            let tx = c.transaction()?;
            let e = insert(&tx, id, &pe_agent::turn_id(), v, "manual")?.unwrap();
            queue_events(&tx, id, &store::now(&tx)?)?;
            tx.commit()?;
            b::emit(a, p, "event.created", "event", &e);
            Ok((StatusCode::CREATED, e))
        }
        ["refresh"] if m == Method::POST => b::ok(refresh(a, p, c, id)?),
        _ => Err(not_found()),
    }
}
