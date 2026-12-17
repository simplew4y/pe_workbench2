use crate::{
    bad,
    business::{self as b, Response},
    conflict, not_found, store, App,
};
use anyhow::Result;
use hyper::Method;
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
const ENTRIES:&str="SELECT json_object('id',id,'seq',seq,'kind',kind,'title',title,'summary',summary,'reason',reason,'sessionId',session_id,'runId',turn_id,'stage',stage,'files',json(files),'changes',json(changes),'at',at) FROM trace_entries WHERE archived=0";
const JUDGMENTS:&str="SELECT json_object('id',j.id,'entryId',entry_id,'verdict',verdict,'note',note,'state',status,'status',CASE status WHEN 'pending' THEN 'pending_confirmation' WHEN 'confirmed' THEN 'confirmed' ELSE 'cancelled' END,'at',j.at,'confirmedAt',confirmed_at) FROM trace_judgments j JOIN trace_entries e ON e.id=j.entry_id WHERE e.archived=0";
fn view(c: &Connection) -> Result<Value> {
    let mut entries = b::rows(c, &format!("{ENTRIES} ORDER BY seq"), [])?;
    let judgments = b::rows(c, &format!("{JUDGMENTS} ORDER BY j.rowid"), [])?;
    for e in &mut entries {
        if let Some(j) = judgments.iter().rev().find(|j| j["entryId"] == e["id"]) {
            e["judgment"] = j.clone();
        }
    }
    let focus = entries
        .last()
        .filter(|e| e["judgment"].is_null() || e["judgment"]["state"] == "cancelled");
    let pending = judgments
        .iter()
        .rev()
        .find(|j| j["state"] == "pending")
        .cloned()
        .map(|mut j| {
            j["entry"] = json!(entries.iter().find(|e| e["id"] == j["entryId"]));
            j
        });
    Ok(
        json!({"entries":entries,"judgments":judgments,"summary":{"total":entries.len(),"firstAt":entries.first().map(|e|&e["at"]),"lastAt":entries.last().map(|e|&e["at"])},"focus":focus,"pendingJudgment":pending,"current":null}),
    )
}
pub fn delivery(c: &Connection, s: &str, id: &str, r: &Value) -> Result<()> {
    let files = r["citations"].as_array().into_iter().flatten()
        .filter(|x|x["materialId"].is_string())
        .map(|x|json!({"materialId":x["materialId"],"name":x["filename"],"label":x["locator"],"version":x["version"]}))
        .collect::<Vec<_>>();
    // A trace summary has no inline notice. Keep disputed prose in chat.
    let (title, summary) = if r["status"] == "completed" {
        (
            "研究答复交付",
            r["text"]
                .as_str()
                .unwrap_or("")
                .chars()
                .take(350)
                .collect::<String>(),
        )
    } else if r["status"] == "revision_checked" {
        ("原审校意见已逐项复核", String::new())
    } else if r["status"] == "locally_rechecked" {
        ("研究答复已本地复核", String::new())
    } else if r["reviewNotice"].is_object() {
        ("研究答复需核对", String::new())
    } else {
        ("本次分析未完成", String::new())
    };
    // Keep stable IDs, user judgments and archive state when upgrading a
    // legacy summary. A reset also covers work already in flight.
    c.execute(
        "INSERT INTO trace_entries(id,kind,title,summary,reason,session_id,turn_id,stage,files,changes,at,archived)
         VALUES(?1,'delivery',?2,?3,?4,?5,?6,'delivery',?7,'[]',?8,
           EXISTS(SELECT 1 FROM web_turns w JOIN web_settings x ON x.key='trace_reset_rowid' WHERE w.id=?6 AND w.rowid<=x.value))
         ON CONFLICT(turn_id,stage) DO UPDATE SET title=excluded.title,summary=excluded.summary,
             reason=excluded.reason,files=excluded.files",
        params![pe_agent::turn_id(), title, summary, r["reason"].as_str().unwrap_or(""),
            s, id, json!(files).to_string(), store::now(c)?])?;
    Ok(())
}
pub fn recover(c: &Connection) -> Result<()> {
    // Project only the latest durable receipt. Old delivery summaries may
    // contain superseded text. Rebuild these derived rows once on upgrade.
    let upgrade = c.execute(
        "INSERT OR IGNORE INTO web_settings(key,value) VALUES('trace_final_only',1)",
        [],
    )? != 0;
    if upgrade {
        // Old automatically generated review cards are no longer shown.
        // Keep human annotations accessible and attached to their original ID.
        c.execute(
            "UPDATE trace_entries SET archived=1 WHERE stage='audit' AND NOT EXISTS
                (SELECT 1 FROM trace_judgments j WHERE j.entry_id=trace_entries.id)",
            [],
        )?;
        c.execute(
            "UPDATE trace_entries SET kind='record',title='历史研究标注',summary='',reason='',files='[]'
             WHERE stage='audit' AND archived=0", [])?;
    }
    let sql="SELECT json_object('s',w.session,'id',w.id,'out',json(e.payload_json))
        FROM web_turns w JOIN turn_events e ON e.turn_id=w.id
        WHERE e.kind='research.delivery' AND e.seq=(
            SELECT max(latest.seq) FROM turn_events latest
            WHERE latest.turn_id=w.id AND latest.kind='research.delivery')
          AND (?1 OR NOT EXISTS(SELECT 1 FROM trace_entries t WHERE t.turn_id=w.id AND t.stage='delivery'))
        ORDER BY w.rowid";
    // A long project can have large receipts containing PDF excerpts.
    // Process a single row at a time instead of materializing the project.
    let mut stmt = c.prepare(sql)?;
    let mut rows = stmt.query([upgrade])?;
    while let Some(row) = rows.next()? {
        let item: Value = serde_json::from_str(&row.get::<_, String>(0)?)?;
        let mut record = json!({});
        crate::chat::delivery(&mut record, &item["out"]);
        if record["status"] != "pending" {
            delivery(
                c,
                b::required(&item, "s")?,
                b::required(&item, "id")?,
                &record,
            )?;
        }
    }
    Ok(())
}
pub fn route(
    a: &App,
    p: &str,
    c: &mut Connection,
    path: &[&str],
    m: &Method,
    v: &Value,
) -> Result<Response> {
    if path == ["current"] && m == Method::GET {
        return b::ok(view(c)?);
    }
    if m != Method::POST {
        return Err(not_found());
    }
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut extra = json!({});
    match path {
        ["current", "reset"] => {
            tx.execute("UPDATE trace_entries SET archived=1 WHERE archived=0", [])?;
            tx.execute("INSERT OR REPLACE INTO web_settings(key,value) SELECT 'trace_reset_rowid',coalesce(max(rowid),0) FROM web_turns", [])?;
        }
        ["record"] => {
            if let Some(s) = v["sessionId"].as_str() {
                store::session(&tx, s)?;
            }
            let title = v["title"].as_str().unwrap_or("研究记录");
            let summary = v["summary"].as_str().or(v["text"].as_str()).unwrap_or("");
            if title == "研究记录" && summary.trim().is_empty() {
                return Err(bad("请提供记录标题或内容"));
            }
            let files = v["files"]
                .as_array()
                .or(v["changedFiles"].as_array())
                .into_iter()
                .flatten()
                .map(|f| {
                    if let Some(s) = f.as_str() {
                        json!({"name":s,"path":s})
                    } else {
                        f.clone()
                    }
                })
                .collect::<Vec<_>>();
            let id = pe_agent::turn_id();
            tx.execute("INSERT INTO trace_entries(id,kind,title,summary,reason,session_id,turn_id,files,changes,at) VALUES(?,?,?,?,?,?,?,?,?,?)",params![id,v["kind"].as_str().unwrap_or("record"),title,summary,v["reason"].as_str().unwrap_or(""),v["sessionId"].as_str(),v["runId"].as_str(),json!(files).to_string(),json!(v["changes"].as_array().cloned().unwrap_or_default()).to_string(),store::now(&tx)?])?;
            extra["entry"] = b::one(&tx, &format!("{ENTRIES} AND id=?"), [id])?;
        }
        ["entries", id, "judge"] => {
            let verdict = b::required(v, "verdict")?;
            if !matches!(verdict, "high" | "fair" | "low") {
                return Err(bad("无效的人工判断"));
            }
            b::one(&tx, &format!("{ENTRIES} AND id=?"), [id])?;
            if tx.query_row("SELECT EXISTS(SELECT 1 FROM trace_judgments WHERE entry_id=? AND status!='cancelled')",[id],|r|r.get::<_,bool>(0))?{return Err(conflict("这条记录已有裁决"));}
            let j = pe_agent::turn_id();
            tx.execute("INSERT INTO trace_judgments(id,entry_id,verdict,note,status,at) VALUES(?,?,?,?,'pending',?)",params![j,id,verdict,v["note"].as_str().unwrap_or(""),store::now(&tx)?])?;
            extra["judgment"] = b::one(&tx, &format!("{JUDGMENTS} AND j.id=?"), [j])?;
        }
        ["judgments", id, "confirm"] => {
            let prior = b::one(&tx, &format!("{JUDGMENTS} AND j.id=?"), [id])?;
            let action = b::required(v, "action")?;
            let status = match action {
                "adjust" | "confirm" => "confirmed",
                "cancel" | "cancel_adjust" | "keep" => "cancelled",
                _ => return Err(bad("无效的裁决操作")),
            };
            if tx.execute("UPDATE trace_judgments SET status=?,confirmed_at=? WHERE id=? AND status='pending'",params![status,store::now(&tx)?,id])?==0{return Err(conflict("裁决已处理"));}
            extra["judgment"] = b::one(&tx, &format!("{JUDGMENTS} AND j.id=?"), [id])?;
            if action == "adjust" {
                let e = b::one(
                    &tx,
                    &format!("{ENTRIES} AND id=?"),
                    [prior["entryId"].as_str()],
                )?;
                extra["adjustment"] = json!({"sessionId":e["sessionId"],"prompt":format!("请复核「{}」的结论和证据。人工判断为{}，补充意见：{}。",e["title"].as_str().unwrap_or(""),prior["verdict"],prior["note"].as_str().unwrap_or(""))});
            }
        }
        _ => return Err(not_found()),
    }
    let mut result = view(&tx)?;
    result
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    result["ok"] = json!(true);
    tx.commit()?;
    a.emit(p, None, json!({"type":"trace.updated"}));
    b::ok(result)
}
