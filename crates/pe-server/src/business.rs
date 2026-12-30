use crate::{approvals, bad, not_found, plans, store, trace, transport, watch, App};
use anyhow::{Context, Result};
use hyper::{Method, StatusCode};
use rusqlite::{params, Connection, Params};
use serde_json::{json, Value};
use std::{collections::BTreeMap, future::Future, path::Path, time::Duration};

pub type Query = BTreeMap<String, String>;
pub type Response = (StatusCode, Value);
pub fn ok(v: Value) -> Result<Response> {
    Ok((StatusCode::OK, v))
}
pub fn required<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| bad(&format!("需要 {key}")))
}
pub fn limit(q: &Query, default: u32, max: u32) -> Result<u32> {
    q.get("limit")
        .map(|s| {
            s.parse::<u32>()
                .map(|n| n.min(max))
                .map_err(|_| bad("limit 无效"))
        })
        .unwrap_or(Ok(default))
}
pub fn rows(c: &Connection, sql: &str, args: impl Params) -> Result<Vec<Value>> {
    let mut stmt = c.prepare(sql)?;
    let raw = stmt.query_map(args, |r| r.get::<_, String>(0))?;
    raw.map(|s| Ok(serde_json::from_str(&s?)?)).collect()
}
pub fn one(c: &Connection, sql: &str, args: impl Params) -> Result<Value> {
    rows(c, sql, args)?.pop().ok_or_else(not_found)
}
pub fn ids(root: &Path, p: &str, v: &Value) -> Result<Vec<String>> {
    if v.is_null() {
        return Ok(vec![]);
    }
    let mut ids = vec![];
    for item in v.as_array().ok_or_else(|| bad("材料列表无效"))? {
        let id =
            crate::materials::bound(root, p, item.as_str().ok_or_else(|| bad("材料标识无效"))?)?;
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}
pub fn session(c: &Connection, a: &App, title: &str, existing: &Value) -> Result<String> {
    if let Some(id) = existing.as_str() {
        store::session(c, id)?;
        return Ok(id.into());
    }
    let id = pe_agent::turn_id();
    let at = store::now(c)?;
    c.execute(
        "INSERT INTO web_sessions VALUES(?,?,?,?,?,?)",
        params![id, title, a.config.default_model(), "off", at, at],
    )?;
    Ok(id)
}
pub fn clock(value: &str) -> Result<chrono::NaiveTime> {
    chrono::NaiveTime::parse_from_str(value, "%H:%M").map_err(|_| bad("时间格式应为 HH:MM"))
}
pub fn next(ms: i64, daily: Option<&str>) -> Result<String> {
    use chrono::{DateTime, SecondsFormat, TimeDelta, Utc};
    let now = DateTime::<Utc>::from(std::time::SystemTime::now());
    let at = if let Some(time) = daily {
        let shanghai = now + TimeDelta::hours(8);
        let local = shanghai.date_naive().and_time(clock(time)?);
        let today = local.and_utc() - TimeDelta::hours(8);
        if today <= now {
            today + TimeDelta::days(1)
        } else {
            today
        }
    } else {
        now + TimeDelta::try_milliseconds(ms).context("调度间隔超限")?
    };
    Ok(at.to_rfc3339_opts(SecondsFormat::Millis, true))
}
pub(crate) const NOTICES:&str="SELECT json_object('id',id,'title',title,'body',body,'kind',kind,'level',level,'trackingId',tracking_id,'planId',plan_id,'read',json(iif(read,'true','false')),'createdAt',created_at,'readAt',read_at,'meta',json(meta_json),'metaJson',meta_json,'runId',json_extract(meta_json,'$.runId'),'severity',level,'actions',coalesce(json_extract(meta_json,'$.actions'),json('[]'))) FROM notifications";
pub fn notice(
    c: &Connection,
    title: &str,
    body: &str,
    kind: &str,
    level: &str,
    meta: Value,
) -> Result<Value> {
    let id = pe_agent::turn_id();
    c.execute("INSERT INTO notifications(id,title,body,kind,level,tracking_id,plan_id,created_at,meta_json) VALUES(?,?,?,?,?,?,?,?,?)",params![id,title,body,kind,level,meta["trackingId"].as_str(),meta["planId"].as_str(),store::now(c)?,meta.to_string()])?;
    one(c, &format!("{NOTICES} WHERE id=?"), [id])
}
pub fn emit(a: &App, p: &str, event: &str, key: &str, item: &Value) {
    a.emit(p, None, json!({"type":event,(key):item}));
}
pub fn spawn(a: &App, p: &str, future: impl Future<Output = Result<()>> + Send + 'static) {
    let app = a.clone();
    let project = p.to_owned();
    *a.jobs.lock().unwrap().entry(project.clone()).or_default() += 1;
    a.workers.spawn(async move {
        if let Err(e) = future.await {
            eprintln!("项目后台任务失败: {e:#}");
        }
        let mut jobs = app.jobs.lock().unwrap();
        if let Some(n) = jobs.get_mut(&project) {
            *n -= 1;
            if *n == 0 {
                jobs.remove(&project);
            }
        }
    });
}
pub fn route(
    a: &App,
    p: &str,
    root: &Path,
    path: &[&str],
    m: &Method,
    q: &Query,
    v: &Value,
) -> Result<transport::Reply> {
    let _guard = if m != Method::GET || path.first() == Some(&"trackings") {
        Some(a.writes.lock().unwrap())
    } else {
        None
    };
    if _guard.is_some() {
        a.project(p)?;
    }
    let mut c = store::db(root)?;
    if m != Method::GET
        && matches!(
            path.first(),
            Some(&"trackings" | &"monitors" | &"runs" | &"approvals")
        )
    {
        crate::tracking_files::sync(&c, root)?;
    }
    let (status, body) = match path {
        ["trackings" | "monitors" | "runs", ..] => {
            crate::tracking::route(a, p, &mut c, path, m, v)?
        }
        ["plans", tail @ ..] => plans::route(a, p, &mut c, tail, m, v)?,
        ["watch", tail @ ..] => watch::route(a, p, &mut c, tail, m, q, v)?,
        ["approvals", tail @ ..] => approvals::route(a, p, &mut c, tail, m, q, v)?,
        ["trace", tail @ ..] => trace::route(a, p, &mut c, tail, m, v)?,
        ["notifications"] if m == Method::GET => {
            let list=rows(&c,&format!("{NOTICES} WHERE (?1=0 OR read=0) AND (?2 IS NULL OR tracking_id=?2) ORDER BY rowid DESC LIMIT ?3"),params![q.get("unreadOnly").or(q.get("unread")).is_some_and(|s|s=="1"||s=="true"),q.get("trackingId").or(q.get("tracking")),limit(q,100,1000)?])?;
            (StatusCode::OK, json!(list))
        }
        ["notifications", id, "read"] if m == Method::POST => {
            let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            if tx.execute(
                "UPDATE notifications SET read=1,read_at=coalesce(read_at,?) WHERE id=?",
                params![store::now(&tx)?, id],
            )? == 0
            {
                return Err(not_found());
            }
            let n = one(&tx, &format!("{NOTICES} WHERE id=?"), [id])?;
            tx.commit()?;
            emit(a, p, "notification.updated", "notification", &n);
            (StatusCode::OK, json!({"ok":true,"notification":n}))
        }
        _ => return Err(not_found()),
    };
    Ok(transport::json_response(status, body))
}
pub fn recover(root: &Path) -> Result<()> {
    let mut c = store::db(root)?;
    let tx = c.transaction()?;
    let at = store::now(&tx)?;
    let interrupted = json!({"ok":false,"status":"failed","at":at,"message":"服务重启时任务中断"});
    tx.execute(
        "INSERT OR IGNORE INTO plan_runs SELECT run_id,id,?,? FROM plans WHERE run_id IS NOT NULL",
        params![at, interrupted.to_string()],
    )?;
    tx.execute("UPDATE plans SET status='failed',last_result=?,last_run_at=?,run_id=NULL WHERE run_id IS NOT NULL",params![interrupted.to_string(),at])?;
    tx.execute("INSERT INTO watch_logs(watch_id,run_id,kind,payload,at) SELECT id,run_id,'run_end',?,? FROM watches WHERE run_id IS NOT NULL",params![interrupted.to_string(),at])?;
    tx.execute(
        "UPDATE watches SET status='idle',run_id=NULL WHERE run_id IS NOT NULL",
        [],
    )?;
    tx.execute("UPDATE material_asr SET status='failed',error='服务重启时转写中断',updated_at=? WHERE status IN ('queued','running')",[at])?;
    crate::tracking::recover(&tx)?;
    trace::recover(&tx)?;
    tx.commit()?;
    crate::tracking_files::sync(&c, root)?;
    Ok(())
}
fn tick(a: &App) -> Result<()> {
    for project in store::projects(a)?.as_array().context("项目列表无效")? {
        if a.stop.is_cancelled() {
            break;
        }
        let p = required(project, "id")?;
        let _guard = a.writes.lock().unwrap();
        let root = a.project(p)?;
        let mut c = store::db(&root)?;
        crate::tracking_files::sync(&c, &root)?;
        crate::tracking::tick(a, p, &mut c)?;
        if let Err(err) = crate::desk_market::tick(a, p, &mut c) {
            eprintln!("行情跟踪失败 {err:#}");
        }
        for (table, due) in [
            ("plans", "next_run_at<=?1"),
            ("watches", "(next_scan_at<=?1 OR next_deep_at<=?1)"),
        ] {
            let ids=rows(&c,&format!("SELECT json_quote(id) FROM {table} WHERE enabled=1 AND run_id IS NULL AND {due}"),[store::now(&c)?])?;
            for id in ids {
                let id = id.as_str().context("任务标识无效")?;
                let result = if table == "plans" {
                    plans::start(a, p, &mut c, id, true)
                } else {
                    watch::start(a, p, &mut c, id, watch::Trigger::Scheduled)
                };
                if let Err(e) = result {
                    eprintln!("定时任务 {id}: {e}");
                }
            }
        }
    }
    Ok(())
}
pub async fn scheduler(a: App) {
    let mut ticker = tokio::time::interval(Duration::from_millis(a.config.scheduler_interval_ms));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {biased;
            _=a.stop.cancelled()=>break,
            _=ticker.tick()=>if let Err(e)=tick(&a){eprintln!("定时调度: {e:#}");}
        }
    }
}
