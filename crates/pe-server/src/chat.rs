use crate::{bad, conflict, materials, store, App, LiveMap};
use anyhow::Result;
use pe_agent::{AgentConfig, CancellationToken, ResearchAgent, StreamEvent, TurnRequest};
use pe_core::{ProjectId, SessionId, TurnId};
use pe_store::Store;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub struct Live {
    id: String,
    cancel: CancellationToken,
    draft: String,
    utf16_offset: usize,
    tools: Vec<Value>,
    verifying: bool,
}
fn notify_session(a: &App, p: &str, s: &str, value: &Value) {
    let mut e = value.clone();
    e["type"] = json!("session.updated");
    e["sessionId"] = json!(s);
    a.emit(p, None, e.clone());
    a.emit(p, Some(s), e);
}
pub fn create(a: &App, p: &str, root: &Path, v: &Value) -> Result<Value> {
    let _lock = a.writes.lock().unwrap();
    a.project(p)?;
    let c = store::db(root)?;
    let id = pe_agent::turn_id();
    let title = v
        .get("title")
        .map(|x| x.as_str().ok_or_else(|| bad("标题须为文本")))
        .transpose()?
        .unwrap_or("新会话");
    let at = store::now(&c)?;
    c.execute(
        "INSERT INTO web_sessions VALUES(?,?,?,?,?,?)",
        params![id, title, a.config.model, "off", at, at],
    )?;
    let row = store::session(&c, &id)?;
    notify_session(a, p, &id, &row);
    Ok(row)
}
fn thinking(v: &Value) -> Result<&str> {
    match v.as_str() {
        Some("off" | "normal") => Ok("off"),
        Some("low") => Ok("low"),
        Some("high" | "deep") => Ok("high"),
        _ => Err(bad("思考档位无效")),
    }
}
pub fn model(a: &App, p: &str, id: &str, root: &Path, v: &Value) -> Result<Value> {
    let _lock = a.writes.lock().unwrap();
    let c = store::db(root)?;
    let old = store::session(&c, id)?;
    if a.live.lock().unwrap().contains_key(&(p.into(), id.into())) {
        return Err(conflict("会话正在执行"));
    }
    let m = v.get("model").unwrap_or(&old["model"]);
    if m != &a.config.model {
        return Err(bad("未知模型"));
    }
    let level = thinking(
        v.get("thinkingLevel")
            .or(v.get("thinkingMode"))
            .unwrap_or(&old["thinkingLevel"]),
    )?;
    c.execute(
        "UPDATE web_sessions SET model=?,thinking=?,updated=? WHERE id=?",
        params![a.config.model, level, store::now(&c)?, id],
    )?;
    let row = store::session(&c, id)?;
    notify_session(a, p, id, &row);
    Ok(row)
}
fn history(root: &Path, p: &str, s: &str) -> Result<HashMap<String, Value>> {
    Ok(Store::reader(root.join("research.sqlite"))?
        .session_deliveries(&ProjectId(p.into()), &SessionId(s.into()))?
        .into_iter()
        .filter_map(|v| Some((v["id"].as_str()?.to_owned(), v)))
        .collect())
}
fn citations(out: &Value) -> Vec<Value> {
    let mut items = vec![];
    for anchor in out["verification"]["content_anchors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Some(url) = anchor.strip_prefix("url:") {
            if url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https")) {
                items.push(json!({"kind":"url","url":url}));
            }
            continue;
        }
        let Some((kind, rest)) = anchor.split_once(':') else {
            continue;
        };
        if !matches!(kind, "page" | "cell") {
            continue;
        }
        let Some((file, loc)) = rest.rsplit_once('#') else {
            continue;
        };
        let version = out["citation_versions"][file]
            .as_u64()
            .or_else(|| {
                out["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|r| &r["result"])
                    .find(|r| r["file"] == file)
                    .and_then(|r| r["version"].as_u64())
            })
            .or_else(|| {
                out["verification"]["verified_facts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|f| f["file"] == file)
                    .and_then(|f| f["version"].as_u64())
            });
        let mut item =
            json!({"kind":kind,"materialId":file,"filename":file,"locator":loc,"version":version});
        if kind == "page" {
            item["page"] = json!(loc.parse::<u32>().ok());
            item["locator"] = json!(format!("p.{loc}"));
        }
        items.push(item);
    }
    items
}
pub(crate) fn delivery(row: &mut Value, out: &Value) {
    let status = out["status"].as_str().unwrap_or("failed");
    let last = out["audit"].as_array().and_then(|x| x.last());
    let verification = match status {
        "pending" => "async_pending",
        "completed" => "reviewed",
        _ if last.is_some_and(|v| v["status"] == "Unavailable") => "unavailable",
        _ => "needs_review",
    };
    let issues: Vec<_> = if verification == "needs_review" || verification == "unavailable" {
        if let Some(issues) = out["review_issues"]
            .as_array()
            .or_else(|| last.and_then(|v| v["issues"].as_array()))
        {
            issues
                .iter()
                .map(|reason| json!({"reason":reason}))
                .collect()
        } else {
            out["reason"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(|reason| json!({"reason":reason}))
                .into_iter()
                .collect()
        }
    } else {
        vec![]
    };
    let mut timing = out["timing"].clone();
    let calls: u64 = [
        "primary_calls",
        "audit_calls",
        "repair_calls",
        "compression_calls",
        "intent_calls",
        "reconcile_calls",
    ]
    .iter()
    .filter_map(|k| timing[*k].as_u64())
    .sum();
    timing["llmCalls"] = json!(calls);
    timing["ttftMs"] = timing["first_token_ms"].clone();
    timing["totalMs"] = timing["total_ms"].clone();
    timing["pendingDeliveryMs"] = out["pending_delivery_ms"].clone();
    let l0 = &out["verification"];
    for (k, v) in [
        ("text", out["text"].clone()),
        ("model", out["model"].clone()),
        ("reason", out["reason"].clone()),
        ("report", out["report"].clone()),
        (
            "status",
            json!(match status {
                "pending" | "completed" => "completed",
                "reviewed_with_issues" => "partial",
                s => s,
            }),
        ),
        ("verificationStatus", json!(verification)),
        ("verificationIssues", json!(issues)),
        ("timing", timing),
        ("citations", json!(citations(out))),
        ("evidenceReads",json!(out["sources"].as_array().into_iter().flatten()
          .filter(|r|r["ok"]==true&&r["partial"]!=true&&matches!(r["name"].as_str(),Some("text_read"|"pdf_read"|"workbook_query"|"web_fetch"|"deepseek_fetch")))
          .map(|r|json!({"tool":r["name"],"file":r["args"]["file"],"version":r["result"]["version"],"url":r["args"]["url"]})).collect::<Vec<_>>())) ,
        (
            "l0",
            json!({"blocking":l0["blocking_issues"],"warnings":l0["warnings"],"overLimitBy":l0["over_limit_by"],"rules":l0["domain_rules"]}),
        ),
        (
            "audit",
            json!(out["audit"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| &v["status"])
                .collect::<Vec<_>>()),
        ),
    ] {
        row[k] = v;
    }
}
fn assistant(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let status: String = r.get(4)?;
    let tools: String = r.get(6)?;
    Ok(
        json!({"turnId":r.get::<_,String>(0)?,"turnStartedAt":r.get::<_,String>(2)?,"finishedAt":r.get::<_,Option<String>>(3)?,"role":"assistant","status":if status=="running"{"pending"}else{&status},"text":"","reason":r.get::<_,String>(5)?,"citations":[],"tools":serde_json::from_str::<Value>(&tools).map_err(|e|rusqlite::Error::FromSqlConversionFailure(6,rusqlite::types::Type::Text,Box::new(e)))?,"timing":null,"report":null,"verificationStatus":null,"verificationIssues":[],"previewRevised":r.get::<_,bool>(7)?}),
    )
}
const META: &str = "SELECT id,question,started,finished,status,reason,tools,revised FROM web_turns";
pub fn snapshot_locked(a: &App, p: &str, s: &str, live: &LiveMap) -> Result<Value> {
    let root = a.project(p)?;
    let c = store::db(&root)?;
    let mut body = store::session(&c, s)?;
    let active = live.get(&(p.into(), s.into()));
    let hist = history(&root, p, s)?;
    let mut stmt = c.prepare(&format!("{META} WHERE session=? ORDER BY rowid"))?;
    let mut rows = stmt.query([s])?;
    let mut messages = vec![];
    while let Some(r) = rows.next()? {
        let mut row = assistant(r)?;
        let id = r.get::<_, String>(0)?;
        messages.push(json!({"role":"user","text":r.get::<_,String>(1)?,"turnId":id,"turnStartedAt":row["turnStartedAt"]}));
        if let Some(out) = hist.get(&id) {
            delivery(&mut row, out);
        }
        if let Some(l) = active.filter(|l| l.id == id && row["status"] == "pending") {
            row["draftText"] = json!(l.draft);
            row["tools"] = json!(l.tools);
            row["verifying"] = json!(l.verifying);
        }
        messages.push(row);
    }
    body["sessionId"] = json!(s);
    body["streaming"] = json!(active.is_some());
    body["activeTurnId"] = json!(active.map(|l| &l.id));
    body["messages"] = json!(messages);
    Ok(body)
}
pub fn snapshot(a: &App, p: &str, s: &str) -> Result<Value> {
    snapshot_locked(a, p, s, &a.live.lock().unwrap())
}
pub fn abort(a: &App, p: &str, s: &str, root: &Path) -> Result<Value> {
    store::session(&store::db(root)?, s)?;
    let all = a.live.lock().unwrap();
    if let Some(l) = all.get(&(p.into(), s.into())) {
        l.cancel.cancel();
        return Ok(json!({"cancelled":true,"turnId":l.id}));
    }
    Ok(json!({"cancelled":false}))
}
#[derive(Clone)]
struct Run {
    app: App,
    root: PathBuf,
    project: String,
    session: String,
    id: String,
}
impl Run {
    fn key(&self) -> (String, String) {
        (self.project.clone(), self.session.clone())
    }
    fn send(&self, mut e: Value) {
        e["turnId"] = json!(self.id);
        e["sessionId"] = json!(self.session);
        self.app.emit(&self.project, Some(&self.session), e);
    }
    fn record(&self, c: &Connection) -> Result<Value> {
        let mut row = c.query_row(&format!("{META} WHERE id=?"), [&self.id], assistant)?;
        if let Some(out) = Store::reader(self.root.join("research.sqlite"))?.turn_delivery(
            &ProjectId(self.project.clone()),
            &SessionId(self.session.clone()),
            &TurnId(self.id.clone()),
        )? {
            delivery(&mut row, &out);
        }
        Ok(row)
    }
    fn event(&self, event: StreamEvent) -> Result<()> {
        let mut all = self.app.live.lock().unwrap();
        let key = self.key();
        if let StreamEvent::AuditUpdated {
            text,
            revised,
            issues,
            ..
        } = event
        {
            let mut db = store::db(&self.root)?;
            let c = db.transaction()?;
            c.execute(
                "UPDATE web_turns SET revised=?,finished=? WHERE id=?",
                params![revised, store::now(&c)?, self.id],
            )?;
            let record = self.record(&c)?;
            crate::trace::delivery(&c, &self.session, &self.id, "audit", &record)?;
            c.commit()?;
            self.app
                .emit(&self.project, None, json!({"type":"trace.updated"}));
            self.send(json!({"type":"turn.audit_updated","status":record["verificationStatus"],"text":text,"revised":revised,"issues":issues.into_iter().map(|reason|json!({"reason":reason})).collect::<Vec<_>>(),"record":record}));
            return Ok(());
        }
        let Some(l) = all.get_mut(&key).filter(|l| l.id == self.id) else {
            return Ok(());
        };
        match event {
            StreamEvent::TextDelta {
                phase: "primary",
                text,
            } if !text.is_empty() => {
                let offset = l.utf16_offset;
                l.utf16_offset += text.encode_utf16().count();
                l.draft.push_str(&text);
                self.send(json!({"type":"assistant.draft_delta","offset":offset,"delta":text}));
            }
            StreamEvent::ToolStart { id, name } => {
                if !l.draft.is_empty() {
                    l.draft.clear();
                    l.utf16_offset = 0;
                    self.send(json!({"type":"assistant.draft_reset"}));
                }
                let tool =
                    json!({"id":id,"name":name,"status":"running","detail":name,"output":""});
                l.tools.push(tool.clone());
                let mut e = tool;
                e["type"] = json!("tool.started");
                self.send(e);
            }
            StreamEvent::ToolEnd { id, name, ok } => {
                let status = if ok { "ok" } else { "error" };
                if let Some(t) = l.tools.iter_mut().rev().find(|t| t["id"] == id) {
                    t["status"] = json!(status);
                }
                self.send(json!({"type":"tool.completed","id":id,"name":name,"status":status,"detail":name}));
            }
            StreamEvent::AuditStarted => {
                l.verifying = true;
                self.send(json!({"type":"turn.verifying"}));
            }
            StreamEvent::TurnDelivered { .. } => {
                let mut db = store::db(&self.root)?;
                let c = db.transaction()?;
                let at = store::now(&c)?;
                c.execute(
                    "UPDATE web_turns SET status='delivered',finished=?,tools=? WHERE id=?",
                    params![at, json!(l.tools).to_string(), self.id],
                )?;
                let record = self.record(&c)?;
                crate::trace::delivery(&c, &self.session, &self.id, "delivery", &record)?;
                if record["verificationStatus"] != "async_pending" {
                    crate::trace::delivery(&c, &self.session, &self.id, "audit", &record)?;
                }
                c.commit()?;
                self.app
                    .emit(&self.project, None, json!({"type":"trace.updated"}));
                all.remove(&key);
                if record["status"] == "failed" {
                    self.send(json!({"type":"run.error","message":record["reason"]}));
                }
                self.send(json!({"type":"turn.delivered","verificationStatus":record["verificationStatus"],"record":record}));
                if let Some(path) = record["report"]["path"].as_str() {
                    if let Some(material) = materials::list(&self.root, &self.project)?
                        .as_array()
                        .and_then(|rows| rows.iter().find(|r| r["relPath"] == path))
                        .cloned()
                    {
                        self.app.emit(
                            &self.project,
                            None,
                            json!({"type":"material.updated","material":material}),
                        );
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn fail(&self, cancelled: bool, reason: &str) -> Result<()> {
        let mut all = self.app.live.lock().unwrap();
        let key = self.key();
        let c = store::db(&self.root)?;
        if let Some(l) = all.get(&key).filter(|l| l.id == self.id) {
            let status = if cancelled { "cancelled" } else { "failed" };
            let why = if cancelled { "已停止生成" } else { reason };
            let mut tools = l.tools.clone();
            for tool in &mut tools {
                if tool["status"] == "running" {
                    tool["status"] = json!("error");
                }
            }
            c.execute(
                "UPDATE web_turns SET status=?,reason=?,finished=?,tools=? WHERE id=?",
                params![
                    status,
                    why,
                    store::now(&c)?,
                    json!(tools).to_string(),
                    self.id
                ],
            )?;
            all.remove(&key);
            let record = self.record(&c)?;
            if !cancelled {
                self.send(json!({"type":"run.error","message":why}));
            }
            self.send(json!({"type":"turn.delivered","record":record}));
        } else {
            self.send(json!({"type":"run.error","message":reason}));
        }
        Ok(())
    }
}
pub fn submit(a: &App, p: &str, s: &str, root: &Path, v: Value) -> Result<Value> {
    submit_inner(a, p, s, root, v, None)
}
pub(crate) async fn job_turn(a: &App, p: &str, s: &str, root: &Path, v: Value) -> Result<Value> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    submit_inner(a, p, s, root, v, Some(tx))?;
    rx.await?
}
fn submit_inner(
    a: &App,
    p: &str,
    s: &str,
    root: &Path,
    v: Value,
    finished: Option<tokio::sync::oneshot::Sender<Result<Value>>>,
) -> Result<Value> {
    let _write = a.writes.lock().unwrap();
    a.project(p)?;
    let mut c = store::db(root)?;
    let session = store::session(&c, s)?;
    let files = match v.get("attachments") {
        None => vec![],
        Some(x) => x
            .as_array()
            .ok_or_else(|| bad("附件须为列表"))?
            .iter()
            .map(|x| materials::bound(root, p, x.as_str().ok_or_else(|| bad("附件路径须为文本"))?))
            .collect::<Result<Vec<_>>>()?,
    };
    let mut question = v
        .get("text")
        .map(|v| v.as_str().ok_or_else(|| bad("问题须为文本")))
        .transpose()?
        .unwrap_or("")
        .trim();
    if question.is_empty() {
        if files.is_empty() {
            return Err(bad("请提供问题或附件"));
        }
        question = "看一下这几个文件。";
    }
    let level = thinking(v.get("thinkingMode").unwrap_or(&session["thinkingLevel"]))?.parse()?;
    let mut all = a.live.lock().unwrap();
    let key = (p.into(), s.into());
    if all.contains_key(&key) {
        return Err(conflict("会话已有轮次正在执行"));
    }
    let id = pe_agent::turn_id();
    let at = store::now(&c)?;
    let tx = c.transaction()?;
    let first: bool = tx.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM web_turns WHERE session=?)",
        [s],
        |r| r.get(0),
    )?;
    let title = if first && session["title"] == "新会话" {
        question.chars().take(32).collect::<String>()
    } else {
        session["title"].as_str().unwrap_or("").into()
    };
    tx.execute(
        "INSERT INTO web_turns(id,session,question,started,status) VALUES(?,?,?,?,'running')",
        params![id, s, question, at],
    )?;
    tx.execute(
        "UPDATE web_sessions SET title=?,updated=? WHERE id=?",
        params![title, at, s],
    )?;
    tx.commit()?;
    let cancel = a.stop.child_token();
    all.insert(
        key,
        Live {
            id: id.clone(),
            cancel: cancel.clone(),
            draft: String::new(),
            utf16_offset: 0,
            tools: vec![],
            verifying: false,
        },
    );
    *a.jobs.lock().unwrap().entry(p.into()).or_default() += 1;
    let run = Run {
        app: a.clone(),
        root: root.into(),
        project: p.into(),
        session: s.into(),
        id: id.clone(),
    };
    run.send(json!({"type":"turn.started","question":question,"startedAt":at}));
    notify_session(a, p, s, &store::session(&c, s)?);
    drop(all);
    let mut config = AgentConfig::new(root, p, s);
    config.endpoint = a.config.endpoint.clone();
    config.model = a.config.model.clone();
    config.api_key = a.config.api_key.clone();
    config.enable_web = a.config.enable_web;
    config.async_chat_audit = finished.is_none() && a.config.async_chat_audit;
    config.primary_thinking = level;
    let mut request = TurnRequest::new(&id, question);
    request.files = files;
    a.workers.spawn(async move {
        let sink = run.clone();
        let stream_error = Arc::new(std::sync::Mutex::new(None));
        let reporter = stream_error.clone();
        let result = async {
            let mut agent = ResearchAgent::open(config)?;
            agent
                .turn(
                    request,
                    cancel.clone(),
                    Arc::new(move |e| {
                        if let Err(err) = sink.event(e) {
                            reporter.lock().unwrap().get_or_insert(err);
                        }
                    }),
                )
                .await?;
            agent.finish_background().await?;
            stream_error.lock().unwrap().take().map_or(Ok(()), Err)
        }
        .await;
        if let Err(ref err) = result {
            if let Err(e) = run.fail(cancel.is_cancelled(), &err.to_string()) {
                eprintln!("轮次终态写入失败: {e}");
            }
        }
        if let Some(tx) = finished {
            let _ = tx.send(result.and_then(|()| run.record(&store::db(&run.root)?)));
        }
        let mut jobs = run.app.jobs.lock().unwrap();
        if let Some(n) = jobs.get_mut(&run.project) {
            *n -= 1;
            if *n == 0 {
                jobs.remove(&run.project);
            }
        }
    });
    Ok(json!({"accepted":true,"sessionId":s,"turnId":id,"title":title}))
}
