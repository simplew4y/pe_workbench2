use crate::{bad, conflict, materials, store, App, LiveMap};
use anyhow::{Context, Result};
use pe_agent::{
    AgentConfig, CancellationToken, LocalQwen4, ResearchAgent, StreamEvent, TurnRequest,
};
use pe_core::{ProjectId, SessionId, TurnId};
use pe_store::Store;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) const DEFAULT_THINKING_LEVEL: &str = "high";

pub(super) fn levels(model: &str) -> &'static [&'static str] {
    if model == LocalQwen4::MODEL {
        &["off", "high"]
    } else {
        &["off", "low", "high"]
    }
}

// The client chooses an ID only. Endpoints and credentials belong to the server.
fn selected<'a>(a: &'a App, model: &str) -> Result<Option<&'a LocalQwen4>> {
    if model == a.config.model {
        Ok(None)
    } else if model == LocalQwen4::MODEL {
        a.config
            .qwen4
            .as_ref()
            .map(Some)
            .ok_or_else(|| bad("Qwen4 未启用，请切换会话模型"))
    } else {
        Err(bad("未知模型，请重新选择"))
    }
}

fn settings<'a>(a: &'a App, v: &'a Value, old: &'a Value) -> Result<(&'a str, &'a str)> {
    let model = v
        .get("model")
        .or_else(|| old.get("model"))
        .map(|id| id.as_str().ok_or_else(|| bad("模型 ID 须为文本")))
        .transpose()?
        .unwrap_or_else(|| a.config.default_model());
    selected(a, model)?;
    let explicit = v.get("thinkingLevel").or_else(|| v.get("thinkingMode"));
    let level = explicit
        .or_else(|| old.get("thinkingLevel"))
        .map(thinking)
        .transpose()?
        .unwrap_or(DEFAULT_THINKING_LEVEL);
    if levels(model).contains(&level) {
        Ok((model, level))
    } else if explicit.is_none() {
        Ok((model, DEFAULT_THINKING_LEVEL))
    } else {
        Err(bad("当前模型不支持此思考档位"))
    }
}

pub struct Live {
    id: String,
    cancel: CancellationToken,
    tools: Vec<Value>,
    verifying: bool,
    retrying: Option<u8>,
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
    let title = v
        .get("title")
        .map(|x| x.as_str().ok_or_else(|| bad("标题须为文本")))
        .transpose()?
        .unwrap_or("新会话");
    let id = insert_session(&c, a, title, v)?;
    let row = store::session(&c, &id)?;
    notify_session(a, p, &id, &row);
    Ok(row)
}

// A plan creates its own session inside the plan transaction. Share the
// interactive defaults and validation without opening a second connection.
pub(super) fn insert_session(c: &Connection, a: &App, title: &str, v: &Value) -> Result<String> {
    let id = pe_agent::turn_id();
    let at = store::now(c)?;
    let (model, level) = settings(a, v, &Value::Null)?;
    c.execute(
        "INSERT INTO web_sessions VALUES(?,?,?,?,?,?)",
        params![id, title, model, level, at, at],
    )?;
    Ok(id)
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
    let (model, level) = settings(a, v, &old)?;
    c.execute(
        "UPDATE web_sessions SET model=?,thinking=?,updated=? WHERE id=?",
        params![model, level, store::now(&c)?, id],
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
    let sources = out["sources"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let copies: std::collections::BTreeSet<_> = sources
        .iter()
        .filter_map(|record| pe_agent::verified_filing_url(record, sources))
        .collect();
    // content_anchors also covers originals read in a previous turn. For
    // explicit local-copy claims, require the matching download and file.
    let trusted = |url: &str| {
        copies.contains(url)
            || !sources.iter().any(|r| {
                let result = &r["result"];
                result["url"] == url && result["official_filing"]["sameBytes"].is_boolean()
            })
    };
    let mut items = vec![];
    for anchor in out["verification"]["content_anchors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if let Some((url, page)) = anchor
            .strip_prefix("web-page:")
            .and_then(|v| v.rsplit_once('#'))
        {
            if let (Ok(mut target), Ok(n)) = (url::Url::parse(url), page.parse::<u32>()) {
                if trusted(url) && matches!(target.scheme(), "https" | "http") {
                    target.set_fragment(Some(&format!("page={n}")));
                    items
                        .push(json!({"kind":"url","url":target.as_str(),"page":n,"sourceUrl":url}));
                }
            }
            continue;
        }
        if let Some(url) = anchor.strip_prefix("url:") {
            if trusted(url)
                && url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
            {
                items.push(json!({"kind":"url","url":url}));
            }
            continue;
        }
        let Some((kind, rest)) = anchor.split_once(':') else {
            continue;
        };
        if !matches!(kind, "page" | "cell" | "line") {
            continue;
        }
        let Some((file, loc)) = rest.rsplit_once('#') else {
            continue;
        };
        // The verifier builds page, line and cell anchors only from reads
        // matching the file hash. Keep the exact cited version on follow-ups.
        let version = out["citation_versions"][file]
            .as_u64()
            .or_else(|| {
                out["sources"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| read_content(r))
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
        let Some(version) = version.filter(|v| *v > 0) else {
            continue;
        };
        let mut item =
            json!({"kind":kind,"materialId":file,"filename":file,"locator":loc,"version":version});
        if kind == "line" {
            item["kind"] = json!("text");
        } else if kind == "page" {
            item["page"] = json!(loc.parse::<u32>().ok());
            item["locator"] = json!(format!("p.{loc}"));
        }
        items.push(item);
    }
    for url in copies {
        if !items
            .iter()
            .any(|v| v["url"] == url || v["sourceUrl"] == url)
        {
            items.push(json!({"kind":"url","url":url}));
        }
    }
    let paged: std::collections::HashSet<_> = items
        .iter()
        .filter_map(|c| c["sourceUrl"].as_str().map(str::to_owned))
        .collect();
    items.retain(|c| c["url"].as_str().is_none_or(|u| !paged.contains(u)));
    items
}
// An overview, empty search or failed formula is not evidence for a watch verdict.
fn read_content(record: &Value) -> bool {
    if record["ok"] != true || record["partial"] == true {
        return false;
    }
    record["name"]
        .as_str()
        .is_some_and(|name| pe_agent::has_source_content(name, &record["result"]))
}
// Keep the document trail separate from the citations actually made in the
// answer. Only show a short plain-text excerpt of a successfully read record.
fn reading_notes(out: &Value) -> Vec<Value> {
    let mut seen = std::collections::HashSet::new();
    out["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| read_content(r))
        .filter_map(|r| {
            let doc = &r["result"];
            let file = doc["file"].as_str().unwrap_or_default();
            let mut note = json!({"filename":file,"materialId":file,"version":doc["version"]});
            let (kind, locator, excerpt) = match r["name"].as_str()? {
                "pdf_read" => {
                    let p = doc["page"].as_u64()?;
                    note["page"] = json!(p);
                    (
                        "page",
                        format!("p.{p}"),
                        doc["text"]
                            .as_str()
                            .map(str::to_owned)
                            .unwrap_or_else(|| doc["tables"].to_string()),
                    )
                }
                "workbook_trace" | "workbook_query" => {
                    let cells = doc["cells"]
                        .as_array()?
                        .iter()
                        .filter(|c| {
                            c["reliable"] != false
                                && c["value"].as_str().is_some_and(|s| !s.trim().is_empty())
                        })
                        .collect::<Vec<_>>();
                    let cell = cells
                        .iter()
                        .find(|c| {
                            c["value"]
                                .as_str()
                                .is_some_and(|s| s.parse::<f64>().is_ok())
                        })
                        .or(cells.first())?;
                    let loc = cell["cell"].as_str()?.to_owned();
                    let snippet = cells
                        .iter()
                        .take(5)
                        .map(|c| {
                            format!(
                                "{} {}",
                                c["cell"].as_str().unwrap_or(""),
                                c["display"].as_str().unwrap_or_default()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(" · ");
                    ("cell", loc, snippet)
                }
                "text_read" => {
                    let lines = doc["lines"].as_array()?;
                    let snippet = lines
                        .iter()
                        .take(6)
                        .filter_map(|l| l["text"].as_str())
                        .collect::<Vec<_>>()
                        .join(" ");
                    (
                        "text",
                        format!("L{}–{}", lines.first()?["line"], lines.last()?["line"]),
                        snippet,
                    )
                }
                "web_fetch" | "deepseek_fetch" => {
                    let link = doc["url"].as_str()?;
                    let url = url::Url::parse(link).ok()?;
                    if !matches!(url.scheme(), "https" | "http") {
                        return None;
                    }
                    note["url"] = json!(link);
                    note["filename"] = json!(url.host_str()?);
                    let location = doc["page"]
                        .as_u64()
                        .map(|n| format!("p.{n}"))
                        .unwrap_or_default();
                    ("url", location, doc["text"].as_str()?.to_owned())
                }
                _ => return None,
            };
            if !seen.insert((file, locator.clone(), doc["url"].as_str())) {
                return None;
            }
            let normalized = excerpt
                .split_whitespace()
                .take(130)
                .collect::<Vec<_>>()
                .join(" ");
            note["kind"] = json!(kind);
            note["locator"] = json!(locator);
            note["excerpt"] = json!(normalized.chars().take(124).collect::<String>());
            Some(note)
        })
        .take(24)
        .collect()
}

fn scenario_records(out: &Value) -> Vec<Value> {
    let mut records = Vec::new();
    for r in out["sources"].as_array().into_iter().flatten().rev() {
        let result = &r["result"];
        if r["name"] == "scenario_calc"
            && r["ok"] == true
            && r["partial"] != true
            && result["inputs"]["kind"].is_string()
            && !records.contains(result)
        {
            records.push(result.clone());
        }
    }
    records
}

// Only a reviewed answer can carry research judgments, model scenarios or
// report actions. Independently read source locations remain inspectable.
pub(crate) fn delivery(row: &mut Value, out: &Value) {
    let status = out["status"].as_str().unwrap_or("failed");
    let last = out["audit"]
        .as_array()
        .and_then(|a| a.last())
        .and_then(|a| a["status"].as_str());
    let approved = pe_agent::released_answer(out).is_some();
    row["text"] = json!("");
    row["citations"] = json!([]);
    if status == "pending" {
        row["status"] = json!("pending");
        row["verifying"] = json!(true);
        return;
    }
    if out["report_requested"] == true && !out["report"]["path"].is_string() {
        row["reportMissing"] = json!(true);
    }
    let unavailable =
        last == Some("Unavailable") || out["revision_check"]["status"] == "unavailable";
    row["status"] = json!(if approved {
        "completed"
    } else if status == "failed" {
        "failed"
    } else {
        "partial"
    });
    row["verificationStatus"] = json!(if approved {
        "reviewed"
    } else if unavailable {
        "unavailable"
    } else {
        "needs_review"
    });
    if approved {
        row["verificationMethod"] = json!(if last.is_some() {
            "independent"
        } else {
            "structured"
        });
    }
    row["reason"] = if approved {
        json!("")
    } else if let Some(reason) = pe_agent::model_failure_message(out) {
        json!(reason)
    } else {
        json!(failure_message(out, unavailable))
    };
    let mut timing = out["timing"].clone();
    let calls: u64 = [
        "primary_calls",
        "audit_calls",
        "audit_format_calls",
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
    row["timing"] = timing;
    row["model"] = out["model"].clone();
    // Reading notes and original locations follow tool receipts. A model
    // inference, saved report or scenario still requires final approval.
    row["readingNotes"] = json!(reading_notes(out));
    let gaps = out["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|r| {
            r["name"] == "pdf_read" && r["ok"] == true && r["result"]["text_unavailable"] == true
        })
        .filter_map(|r| {
            Some(format!(
                "《{}》第{}页",
                r["result"]["file"].as_str()?,
                r["result"]["page"].as_u64()?
            ))
        })
        .collect::<std::collections::BTreeSet<_>>();
    if !gaps.is_empty() {
        row["readingGaps"] = json!(gaps);
    }
    let listed = out["verification"]["content_anchors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| a.as_str()?.strip_prefix("printed-link:"))
        .collect::<Vec<_>>();
    if !listed.is_empty() {
        row["listedLinks"] = json!(listed);
    }
    if !approved {
        if let Some((body, notice)) = pe_agent::workbench_answer(out) {
            if out["retained_workbook_sha256"].is_string()
                && out["retained_workbook_sha256"] == out["verification"]["draft_sha256"]
            {
                row["verificationMethod"] = json!("workbook_pending_review");
            } else if out["withheld_workbook"].is_object() {
                if out["text"] != body {
                    row["verificationMethod"] = json!("workbook_evidence");
                } else if out["withheld_workbook"]["confirmed_sha256"].is_string() {
                    row["verificationMethod"] = json!("workbook_excerpt");
                }
            }
            if out["report_requested"] == true && out["report"]["draft"] == true {
                row["report"] = out["report"].clone();
            }
            row["text"] = json!(body);
            row["citations"] = json!(citations(out));
            row["reason"] = json!(notice.title);
            if let Some((status, method)) = notice.checked_edit {
                row["status"] = json!(status);
                row["verificationStatus"] = json!(status);
                row["verificationMethod"] = json!(method);
            } else {
                row["reviewNotice"] = json!(notice);
            }
        }
        return;
    }
    // Never expose model suggestions or rejected drafts. The index only
    // carries full sentences selected from this published answer.
    let views = pe_agent::released_views(out);
    if !views.is_empty() {
        row["researchViews"] = json!(views);
        row["researchSources"] = json!(pe_agent::source_versions(out));
    }
    for (k, v) in [
        ("text", out["text"].clone()),
        ("report", out["report"].clone()),
        ("citations", json!(citations(out))),
        ("unreadFilings",json!(out["sources"].as_array().into_iter().flatten()
            .flat_map(pe_agent::unread_filings).collect::<Vec<_>>())) ,
        ("scenarios",json!(scenario_records(out))),
        ("evidenceReads",json!(out["sources"].as_array().into_iter().flatten()
          .filter(|r|read_content(r))
          .map(|r|json!({"tool":r["name"],"file":r["args"]["file"],"version":r["result"]["version"],"url":r["args"]["url"]})).collect::<Vec<_>>())) ,
    ] {
        row[k] = v;
    }
}
fn failure_message(out: &Value, unavailable: bool) -> &'static str {
    if unavailable
        || out["reason"]
            .as_str()
            .is_some_and(|r| r.contains("模型回复不完整"))
    {
        return "本次分析中断，请稍后重试。";
    }
    let has_read = out["sources"]
        .as_array()
        .into_iter()
        .flatten()
        .any(read_content)
        || out["context_sources"]
            .as_array()
            .is_some_and(|s| !s.is_empty());
    match out["verification"]["blocking_issues"][0]["code"].as_str() {
        Some("UnreadLine") if has_read => "已读到文本，但引用行号与原件不符，本次未生成可靠结论。",
        Some("UnreadPage") if has_read => {
            "已读到资料，但引用的页码与文件未能一一对应，本次未生成可靠结论。"
        }
        Some("EvidenceMismatch") if has_read => {
            "已读到原文，但分析与原文不一致，本次未生成可靠结论。"
        }
        Some(
            "UnreadPage"
            | "UnreadLine"
            | "UnknownCell"
            | "UnverifiedUrl"
            | "MissingPrimarySource"
            | "EvidenceMismatch",
        ) => "关键结论缺少可核对的原文，请指定文件和页码，或补充原始资料。",
        Some("StaleVersion") => "资料已更新，请用最新文件重新分析。",
        Some(
            "ArithmeticMismatch"
            | "AccountingError"
            | "MagnitudeMismatch"
            | "ColumnMismatch"
            | "InventedPremiseOrUnit",
        ) => "本次分析的关键数值或计算口径未能核对一致，暂不能给出可靠结论。",
        _ if out["status"] == "failed" => "本次分析未完成，请稍后重试。",
        _ if has_read => "已读到资料，但未能核实关键判断，本次未生成可靠结论。",
        _ => "本次未能核实关键判断，暂不能给出可靠结论。",
    }
}
fn assistant(r: &rusqlite::Row) -> rusqlite::Result<Value> {
    let status: String = r.get(4)?;
    let tools: String = r.get(6)?;
    Ok(
        json!({"turnId":r.get::<_,String>(0)?,"turnStartedAt":r.get::<_,String>(2)?,"finishedAt":r.get::<_,Option<String>>(3)?,"role":"assistant","status":if status=="running"{"pending"}else{&status},"text":"","reason":r.get::<_,String>(5)?,"citations":[],"tools":serde_json::from_str::<Value>(&tools).map_err(|e|rusqlite::Error::FromSqlConversionFailure(6,rusqlite::types::Type::Text,Box::new(e)))?,"timing":null,"report":null,"verificationStatus":null}),
    )
}
const META: &str = "SELECT id,question,started,finished,status,reason,tools FROM web_turns";
fn export_receipt(c: &Connection, id: &str, row: &mut Value) -> Result<()> {
    // Only applied receipts can expose a path. An approved request with no
    // execution is useful state too, once the turn is no longer running.
    let grant: Option<String> = c
        .query_row(
            "SELECT a.execution_json FROM approvals a
         JOIN web_turns t ON t.id=a.turn_id AND t.session=a.thread_id
         WHERE a.turn_id=? AND a.kind='workbook_copy' AND a.status='approved'
         ORDER BY json_extract(a.execution_json,'$.applied') DESC LIMIT 1",
            [id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(text) = grant {
        let receipt: Value = serde_json::from_str(&text)?;
        if receipt["applied"] == true {
            row["workbookCopy"] = receipt;
        } else if row["status"] != "pending" {
            row["workbookCopyMissing"] = json!(true);
        }
    }
    Ok(())
}
fn session_files(c: &Connection, session: &str) -> Result<Vec<Value>> {
    let raw: Option<String> = c
        .query_row(
            "SELECT attachments FROM web_session_files WHERE session=?",
            [session],
            |row| row.get(0),
        )
        .optional()?;
    Ok(raw
        .map(|v| serde_json::from_str(&v))
        .transpose()?
        .unwrap_or_default())
}
pub fn snapshot_locked(a: &App, p: &str, s: &str, live: &LiveMap) -> Result<Value> {
    let root = a.project(p)?;
    let c = store::db(&root)?;
    let mut body = store::session(&c, s)?;
    let active = live.get(&(p.into(), s.into()));
    let hist = history(&root, p, s)?;
    let mut stmt = c.prepare(&format!("{META} WHERE session=? ORDER BY rowid"))?;
    let mut rows = stmt.query([s])?;
    let mut messages = vec![];
    let mut files =
        c.prepare_cached("SELECT attachments,inherited FROM web_turn_files WHERE turn_id=?")?;
    while let Some(r) = rows.next()? {
        let mut row = assistant(r)?;
        let id = r.get::<_, String>(0)?;
        let mut question = json!({"role":"user","text":r.get::<_,String>(1)?,"turnId":id,"turnStartedAt":row["turnStartedAt"]});
        let binding: Option<(String, bool)> = files
            .query_row([&id], |item| Ok((item.get(0)?, item.get(1)?)))
            .optional()?;
        if let Some((raw, inherited)) = binding {
            question["attachments"] = serde_json::from_str(&raw)?;
            question["attachmentSource"] = json!(if inherited { "inherited" } else { "explicit" });
        } else if let Some(out) = hist.get(&id) {
            // Older turns have no submission receipt. Show historical reads
            // separately, never guess user selections from the current session.
            let reads: Vec<_> = pe_agent::source_versions(out)
                .into_iter()
                .map(|(name, version)| json!({"id":name, "name":name, "version":version}))
                .collect();
            question["attachments"] = json!(reads);
            question["attachmentSource"] = json!("history");
        }
        messages.push(question);
        if let Some(l) = active.filter(|l| l.id == id) {
            row["tools"] = json!(l.tools);
            row["verifying"] = json!(l.verifying);
            row["retrying"] = json!(l.retrying);
        } else if let Some(out) = hist.get(&id) {
            delivery(&mut row, out);
        }
        export_receipt(&c, &id, &mut row)?;
        messages.push(row);
    }
    body["sessionId"] = json!(s);
    body["sessionAttachments"] = json!(session_files(&c, s)?);
    body["streaming"] = json!(active.is_some());
    body["activeTurnId"] = json!(active.map(|l| &l.id));
    body["messages"] = json!(messages);
    Ok(body)
}
pub fn snapshot(a: &App, p: &str, s: &str) -> Result<Value> {
    snapshot_locked(a, p, s, &a.live.lock().unwrap())
}
pub fn abort(a: &App, p: &str, s: &str, root: &Path) -> Result<Value> {
    abort_turn(a, p, s, root, None)
}
pub fn abort_turn(a: &App, p: &str, s: &str, root: &Path, expected: Option<&str>) -> Result<Value> {
    store::session(&store::db(root)?, s)?;
    let all = a.live.lock().unwrap();
    if let Some(l) = all.get(&(p.into(), s.into())) {
        if expected.is_some_and(|id| id != l.id) {
            return Err(conflict("这一轮已经结束"));
        }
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
        export_receipt(c, &self.id, &mut row)?;
        Ok(row)
    }
    fn event(&self, event: StreamEvent) -> Result<()> {
        if !matches!(
            event,
            StreamEvent::ToolStart { .. }
                | StreamEvent::ToolEnd { .. }
                | StreamEvent::ModelRetry { .. }
                | StreamEvent::AuditStarted
                | StreamEvent::TurnDelivered { .. }
        ) {
            return Ok(());
        }
        let mut all = self.app.live.lock().unwrap();
        let key = self.key();
        let Some(l) = all.get_mut(&key).filter(|l| l.id == self.id) else {
            return Ok(());
        };
        match event {
            StreamEvent::ModelRetry { attempt } => {
                l.retrying = attempt;
                self.send(json!({"type":"turn.retrying","attempt":attempt}));
            }
            StreamEvent::ToolStart { id, name } => {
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
                crate::trace::delivery(&c, &self.session, &self.id, &record)?;
                c.commit()?;
                self.app
                    .emit(&self.project, None, json!({"type":"trace.updated"}));
                all.remove(&key);
                self.send(json!({"type":"turn.delivered","verificationStatus":record["verificationStatus"],"record":record}));
                if let Some(path) = record["report"]["path"]
                    .as_str()
                    .or_else(|| record["workbookCopy"]["path"].as_str())
                {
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
    fn fail(&self, cancelled: bool) -> Result<()> {
        let mut all = self.app.live.lock().unwrap();
        let key = self.key();
        let c = store::db(&self.root)?;
        if let Some(l) = all.get(&key).filter(|l| l.id == self.id) {
            let status = if cancelled { "cancelled" } else { "failed" };
            let why = if cancelled {
                "已停止生成"
            } else {
                "本次分析未完成，请检查模型连接或资料后重试。"
            };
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
            self.send(json!({"type":"turn.delivered","record":record}));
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
    let model = session["model"].as_str().context("会话缺少模型 ID")?;
    let local = selected(a, model)?;
    let manual = finished.is_none();
    // A disconnect after acceptance must not submit the same model request twice.
    let client_request = if let Some(raw) = v.get("requestId").filter(|_| manual) {
        let key = raw
            .as_str()
            .filter(|k| !k.is_empty() && k.len() <= 100)
            .ok_or_else(|| bad("请求标识无效"))?;
        let digest = pe_store::hash_stream(serde_json::to_vec(&v)?.as_slice(), std::io::sink())?.0;
        let old: Option<(String,String,String)> = c.query_row(
            "SELECT t.session,t.id,r.fingerprint FROM desk_requests r JOIN web_turns t ON t.id=r.turn_id WHERE r.request_key=?",
            [key], |r| Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?;
        if let Some((session, id, prior)) = old {
            if digest != prior || session != s {
                return Err(conflict("请求已提交，请刷新查看原轮次"));
            }
            return Ok(json!({"accepted":true,"sessionId":session,"turnId":id,"replayed":true}));
        }
        Some((key, digest))
    } else {
        None
    };
    let inherited;
    let requested = match v.get("attachments") {
        Some(items) => items
            .as_array()
            .ok_or_else(|| bad("附件须为列表"))?
            .as_slice(),
        None => &[],
    };
    let inherit = manual && requested.is_empty() && v["inheritAttachments"] != false;
    let paths: Vec<_> = if inherit {
        inherited = session_files(&c, s)?;
        inherited.iter().map(|item| &item["relPath"]).collect()
    } else {
        requested.iter().collect()
    };
    let mut attachments = Vec::new();
    let mut files = Vec::new();
    let digests = v
        .get("attachmentDigests")
        .map(|value| {
            value
                .as_array()
                .filter(|items| items.len() == paths.len())
                .ok_or_else(|| bad("附件与指纹需要逐个对应"))
        })
        .transpose()?;
    let mut expected_hashes = std::collections::BTreeMap::new();
    for (index, path) in paths.into_iter().enumerate() {
        let mut item = materials::chat_attachment(
            root,
            p,
            path.as_str().ok_or_else(|| bad("附件路径须为文本"))?,
        )?;
        let name = item["id"].as_str().context("附件无标识")?.to_owned();
        if let Some(digests) = digests {
            let expected = digests[index]
                .as_str()
                .filter(|digest| {
                    digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit())
                })
                .ok_or_else(|| bad("附件指纹无效"))?;
            let stored: String = c.query_row(
                "SELECT blob_sha256 FROM material_versions WHERE project_id=? AND material_id=? AND version=?",
                params![p, name, item["version"].as_u64().context("缺少附件版本")?],
                |row| row.get(0),
            )?;
            if !stored.eq_ignore_ascii_case(expected) {
                return Err(conflict("附件已换版，请重新选择原件"));
            }
            item["sha256"] = json!(stored);
            expected_hashes.insert(name.clone(), stored);
        }
        if !files.contains(&name) {
            files.push(name);
            attachments.push(item);
        }
    }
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
    let thinking_level = thinking(v.get("thinkingMode").unwrap_or(&session["thinkingLevel"]))?;
    if !levels(model).contains(&thinking_level) {
        return Err(bad("当前模型不支持此思考档位"));
    }
    let level = thinking_level.parse()?;
    let mut config = AgentConfig::new(root, p, s);
    config.expected_attachment_hashes = expected_hashes;
    if let Some(qwen) = local {
        qwen.configure(&mut config)?;
        config.audit_thinking = level;
        config.report_repair_thinking = level;
        if qwen.is_autodl() {
            config.repair_thinking = level;
        }
    } else {
        config.endpoint = a.config.endpoint.clone();
        config.model = a.config.model.clone();
        config.api_style = a.config.api_style;
        config.api_key = a.config.api_key.clone();
    }
    let mut all = a.live.lock().unwrap();
    let key = (p.into(), s.into());
    if all.contains_key(&key) {
        return Err(conflict("会话已有轮次正在执行"));
    }
    let id = pe_agent::turn_id();
    let at = store::now(&c)?;
    // Another session may commit its delivery between this read and the insert.
    // Reserve the writer first so SQLite can wait instead of upgrading a stale snapshot.
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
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
    // A session default changes on the next send. Preserve the material versions
    // actually accepted for this question, including an explicitly empty list.
    if let Some(grant) = v.get("workbookApprovalId") {
        if !manual || v["readOnly"] == true {
            return Err(bad("只读或后台会话不能使用工作簿副本审批"));
        }
        let approval = grant.as_str().ok_or_else(|| bad("审批编号无效"))?;
        config.workbook_copy = Some(crate::workbook_copy::bind(
            &tx,
            root,
            s,
            &id,
            approval,
            &attachments,
        )?);
    }
    let inherited_files = inherit && !attachments.is_empty();
    tx.execute(
        "INSERT INTO web_turn_files(turn_id,attachments,inherited) VALUES(?,?,?)",
        params![id, serde_json::to_string(&attachments)?, inherited_files],
    )?;
    if let Some((key, digest)) = client_request {
        tx.execute(
            "INSERT INTO desk_requests(request_key,turn_id,fingerprint) VALUES(?,?,?)",
            params![key, id, digest],
        )?;
    }
    if manual {
        tx.execute("INSERT INTO web_session_files(session,attachments) VALUES(?,?) ON CONFLICT(session) DO UPDATE SET attachments=excluded.attachments",params![s,serde_json::to_string(&attachments)?])?;
    }
    tx.commit()?;
    let cancel = a.stop.child_token();
    all.insert(
        key,
        Live {
            id: id.clone(),
            cancel: cancel.clone(),
            tools: vec![],
            verifying: false,
            retrying: None,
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
    run.send(json!({"type":"turn.started","question":question,"startedAt":at,"sessionAttachments":attachments,"inheritedAttachments":inherited_files}));
    notify_session(a, p, s, &store::session(&c, s)?);
    drop(all);
    config.enable_web = a.config.enable_web;
    config.public_dns_fallback = a.config.public_dns_fallback;
    // The worker below already runs in the background. It owns the session
    // through all repairs and review, with a single committed delivery.
    // Only a closed, grounded manual lookup may finish locally.
    config.require_chat_review = !manual;
    config.full_chat_review = a.config.full_chat_review;
    // Scheduled jobs cannot consume a targeted check as a publication grant.
    config.check_chat_revisions &= manual;
    config.recheck_workbooks = manual;
    config.allow_report_drafts = manual && v["readOnly"] != true;
    config.primary_thinking = level;
    config.tool_thinking = level;
    let mut request = TurnRequest::new(&id, question);
    request.files = files;
    request.explicit_scope = true;
    request.read_only = !manual && v["readOnly"] == true;
    request.online = v["online"].as_bool();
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
            stream_error.lock().unwrap().take().map_or(Ok(()), Err)
        }
        .await;
        if result.is_err() {
            if let Err(e) = run.fail(cancel.is_cancelled()) {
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
    Ok(
        json!({"accepted":true,"sessionId":s,"turnId":id,"title":title,"sessionAttachments":attachments,"inheritedAttachments":inherited_files}),
    )
}

#[cfg(test)]
mod evidence_tests {
    use super::*;

    #[test]
    fn failure_distinguishes_ambiguous_pages_from_no_read() {
        let mut out = json!({"verification":{"blocking_issues":[{"code":"UnreadPage"}]}});
        assert!(failure_message(&out, false).contains("缺少"));
        out["context_sources"] = json!([{"file":"示例.pdf","page":2}]);
        assert!(failure_message(&out, false).contains("未能一一对应"));
        out["verification"]["blocking_issues"] = json!([]);
        assert!(failure_message(&out, false).contains("已读到资料"));
        assert!(failure_message(&out, true).contains("中断"));
    }

    #[test]
    fn only_nonempty_source_reads_support_monitoring() {
        let read = |name: &str, result: Value| {
            read_content(&json!({"name":name,"ok":true,"result":result}))
        };
        assert!(!read("pdf_read", json!({"pages":55, "outline":["收入"]})));
        assert!(!read("pdf_read", json!({"hits":[]})));
        assert!(!read("text_read", json!({"lines":[{"text":"  "}]})));
        assert!(!read("workbook_query", json!({"sheets":[{"rows":30}]})));
        assert!(!read(
            "workbook_query",
            json!({"cells":[{"value":"456","reliable":false}]})
        ));
        assert!(read("pdf_read", json!({"tables":[[["收入","100"]]]})));
        assert!(!read("pdf_read", json!({"hits":[{"excerpt":"利润下降"}]})));
        assert!(read("workbook_query", json!({"cells":[{"value":"0"}]})));
        assert!(read("text_read", json!({"lines":[{"text":"经营稳定"}]})));
        assert!(read("web_fetch", json!({"text":"已发布年报"})));
        assert!(!read_content(
            &json!({"name":"web_fetch","ok":true,"partial":true,"result":{"text":"摘录"}})
        ));
    }

    #[test]
    fn a_textless_page_is_identified_separately_from_read_excerpts() {
        let body = "以下仅依据可读取的附表。";
        let out = json!({"status":"completed","text":body,"audit":[{"status":"Approved"}],
            "verification":{"blocking_issues":[],"draft_sha256":pe_verify::publish::hash(body.as_bytes())},
            "sources":[{"name":"pdf_read","ok":true,"result":{"file":"扫描.pdf","text_unavailable":true,"page":4,"text":""}},
                {"name":"pdf_read","ok":true,"result":{"file":"扫描.pdf","page":5,"text":"本期附表"}}]});
        let mut row = json!({});
        delivery(&mut row, &out);
        assert_eq!(row["text"], body);
        assert_eq!(row["readingGaps"], json!(["《扫描.pdf》第4页"]));
        assert_eq!(row["readingNotes"].as_array().unwrap().len(), 1);
        assert_eq!(row["readingNotes"][0]["page"], 5);
    }
    #[test]
    fn incomplete_or_obsolete_approval_never_releases_a_body() {
        let body = "不应显示的旧数字";
        let out = json!({"status":"completed","text":body,"audit":[{"status":"Approved"}],
            "reason":"含有不应显示的旧数字","verification":{"blocking_issues":[],
            "draft_sha256":pe_verify::publish::hash(body.as_bytes())}});
        for (k, v) in [
            ("status", json!("pending")),
            ("status", json!("reviewed_with_issues")),
            ("text", json!("不应显示的旧数字已被改写")),
            ("audit", json!([])),
            (
                "audit",
                json!([{"status":"Approved"},{"status":"Rejected"}]),
            ),
            ("verification", json!({"blocking_issues":[{"claim":body}]})),
        ] {
            let mut changed = out.clone();
            changed[k] = v;
            let mut row = json!({});
            delivery(&mut row, &changed);
            assert_eq!(row["text"], "");
            assert!(!row.to_string().contains(body), "{row}");
        }
    }

    #[test]
    fn rejected_workbook_receipts_hide_old_claims_and_reviewer_quotes_without_rewriting_history() {
        let body = "原稿错把指标归给甲公司。";
        let sha = pe_verify::publish::hash(body.as_bytes());
        let out = json!({"status":"partial","report_requested":false,"text":body,
            "audit":[{"status":"Rejected","issues":["甲公司归属有误"]}],"reviewed_sha256":sha,
            "sources":[{"ok":true,"name":"workbook_query"}],
            "verification":{"blocking_issues":[{"code":"UnknownCell","claim":"IS!C7:C10"}],"draft_sha256":sha}});
        let mut row = json!({});
        delivery(&mut row, &out);
        assert_eq!(row["status"], "partial");
        assert_eq!(row["reviewNotice"]["title"], "工作簿分析待核实");
        assert!(!row.to_string().contains("甲公司"));
        assert_eq!(out["text"], body);
        assert!(pe_agent::released_answer(&out).is_none());
    }

    #[test]
    fn qualified_text_must_be_an_intact_answer_with_no_private_diagnostics() {
        let body = "期末余额有待函证。";
        let out = json!({"status":"partial","text":body,
            "audit":[{"status":"Rejected","issues":["旧意见"]},{"status":"Unavailable"}],
            "reason":"finish_reason=length，响应前200字符：不能公开的内部记录",
            "verification":{"blocking_issues":[],"draft_sha256":pe_verify::publish::hash(body.as_bytes())}});
        let mut row = json!({});
        delivery(&mut row, &out);
        assert_eq!(row["text"], body);
        assert_eq!(row["verificationStatus"], "unavailable");
        assert!(!row.to_string().contains("旧意见"));
        assert!(!row.to_string().contains("内部记录"));
        assert!(pe_agent::released_answer(&out).is_none());
        for (key, value) in [
            ("status", json!("pending")),
            ("status", json!("failed")),
            ("text", json!("被修改的文字")),
            ("verification", json!({"blocking_issues":[] })),
            (
                "verification",
                json!({"draft_sha256":out["verification"]["draft_sha256"],"blocking_issues":[{"code":"InternalMetaLeak"}]}),
            ),
        ] {
            let mut bad = out.clone();
            bad[key] = value;
            let mut row = json!({});
            delivery(&mut row, &bad);
            assert_eq!(row["text"], "");
            assert!(!row.to_string().contains(body));
            assert!(row["reviewNotice"].is_null());
        }
    }

    #[test]
    fn sources_survive_qualified_chat_but_changed_or_partial_copies_do_not() {
        let url = "https://static.cninfo.com.cn/filing.PDF";
        let sha = "b".repeat(64);
        let body = "需进一步核对风险敞口。";
        let mut out = json!({"status":"partial","text":body,"report_requested":false,
        "audit":[{"status":"Unavailable"}],
        "verification":{"blocking_issues":[],"warnings":[{"code":"UnsupportedValue","claim":"内部编号"}],
            "content_anchors":[format!("url:{url}"),"page:资料.pdf#3","cell:数据.xlsx#表!A1"],
            "draft_sha256":pe_verify::publish::hash(body.as_bytes())},
        "citation_versions":{"资料.pdf":1,"数据.xlsx":2},
        "sources":[
            {"name":"web_fetch","ok":true,"args":{"url":url},"result":{"kind":"web_document",
                "url":url,"text":"年报","document_sha256":sha,
                "official_filing":{"local":"资料.pdf","sameBytes":true,"localSha256":sha}}},
            {"name":"pdf_read","ok":true,"args":{"mode":"page","page":3,"file":"资料.pdf"},
                "result":{"file":"资料.pdf","page":3,"version":1,"sha256":sha,"text":"本期数据"}}
        ]});
        for approved in [false, true] {
            if approved {
                out["status"] = json!("completed");
                out["audit"][0]["status"] = json!("Approved");
            }
            let mut row = json!({});
            delivery(&mut row, &out);
            assert_eq!(row["text"], body);
            assert!(!row.to_string().contains("内部编号"));
            let refs = row["citations"].as_array().unwrap();
            assert_eq!(refs.len(), 3);
            assert!(refs.iter().any(|r| r["url"] == url));
            assert!(refs.iter().any(|r| r["page"] == 3 && r["version"] == 1));
            assert!(refs
                .iter()
                .any(|r| r["locator"] == "表!A1" && r["version"] == 2));
            for (path, value) in [
                (
                    "/sources/0/result/official_filing/localSha256",
                    json!("other"),
                ),
                ("/sources/1/result/sha256", json!("other")),
                ("/sources/0/partial", json!(true)),
                ("/sources/1/result/partial", json!(true)),
                ("/sources/1/args/file", json!("另一家.pdf")),
            ] {
                let mut invalid = out.clone();
                let (container, key) = path.rsplit_once('/').unwrap();
                invalid.pointer_mut(container).unwrap()[key] = value;
                assert!(!citations(&invalid).iter().any(|v| v["url"] == url));
            }
        }
    }

    #[test]
    fn legacy_edits_need_proof_and_never_grant_report_approval() {
        let body = "新判断仍可能受季节因素影响。";
        let original = json!({"text":body,"status":"partial","report_requested":false,
            "reviewed_sha256":pe_verify::publish::hash("早期判断".as_bytes()),
            "audit":[{"status":"Rejected","issues":["早期判断有疑点"]}],
            "timing":{"audit_rounds":1,"revision_rounds":1,"repair_calls":1,"compression_calls":0},
            "verification":{"draft_sha256":pe_verify::publish::hash(body.as_bytes()),
             "blocking_issues":[],"warnings":[{"code":"UnsupportedValue","claim":"42989107"}]}});
        let mut row = json!({});
        delivery(&mut row, &original);
        assert_eq!(row["status"], "locally_rechecked");
        assert!(row["reviewNotice"].is_null());
        assert!(!row.to_string().contains("42989107"));
        assert!(pe_agent::released_answer(&original).is_none());
        for (path, value) in [
            ("/report_requested", json!(true)),
            ("/timing/revision_rounds", json!(0)),
            ("/audit/0/status", json!("Unavailable")),
            (
                "/verification/blocking_issues",
                json!([{"code":"ArithmeticMismatch","claim":"12+1=15","correction":"请核对加法"}]),
            ),
        ] {
            let mut altered = original.clone();
            *altered.pointer_mut(path).unwrap() = value;
            let mut row = json!({});
            delivery(&mut row, &altered);
            assert_eq!(row["status"], "partial", "{row}");
            assert_eq!(row["text"], body);
            assert!(row["reviewNotice"].is_object());
            assert!(!row.to_string().contains("UnsupportedValue"));
            assert!(pe_agent::released_answer(&altered).is_none());
        }
    }

    #[test]
    fn unavailable_official_urls_stay_out_of_evidence_and_citations() {
        let candidate = "https://static.cninfo.com.cn/annual.PDF";
        let mut out = json!({
            "text":"未取得线上原件。","status":"completed","audit":[{"status":"Approved"}],
            "verification":{"blocking_issues":[],"draft_sha256":pe_verify::publish::hash("未取得线上原件。".as_bytes())},
            "sources":[{"name":"deepseek_fetch","ok":false,"result":{
                "error":"HTTP 404","unread_filing":{"issuer":"飞燕工业","year":"2022",
                    "urls":[candidate,"https://example.org/unsafe.pdf"]}}}]
        });
        let mut row = json!({});
        delivery(&mut row, &out);
        assert_eq!(row["unreadFilings"].as_array().unwrap().len(), 1);
        assert_eq!(row["unreadFilings"][0]["url"], candidate);
        for key in ["citations", "readingNotes", "evidenceReads"] {
            assert_eq!(row[key], json!([]));
        }
        out["sources"][0]["ok"] = json!(true);
        delivery(&mut row, &out);
        assert_eq!(row["unreadFilings"], json!([]));
    }
}
