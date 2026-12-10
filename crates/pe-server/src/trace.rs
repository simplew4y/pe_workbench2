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
pub fn delivery(c: &Connection, s: &str, id: &str, stage: &str, r: &Value) -> Result<()> {
    let audit = stage == "audit";
    let assessment = r["verificationStatus"].as_str().unwrap_or("unavailable");
    let files=r["citations"].as_array().into_iter().flatten().filter(|x|x["materialId"].is_string()).map(|x|json!({"materialId":x["materialId"],"name":x["filename"],"label":x["locator"],"version":x["version"]})).collect::<Vec<_>>();
    let summary = if audit {
        format!("审校状态 {assessment}")
    } else {
        r["text"].as_str().unwrap_or("").chars().take(350).collect()
    };
    c.execute("INSERT INTO trace_entries(id,kind,title,summary,reason,session_id,turn_id,stage,files,changes,at,archived) VALUES(?,?,?,?,?,?,?,?,?,'[]',?,coalesce((SELECT archived FROM trace_entries WHERE turn_id=? AND stage='delivery'),0)) ON CONFLICT(turn_id,stage) DO NOTHING",params![pe_agent::turn_id(),if audit{"audit"}else{"delivery"},if audit{"交付审校"}else{"研究答复交付"},summary,r["reason"].as_str().unwrap_or(""),s,id,stage,json!(files).to_string(),store::now(c)?,id])?;
    Ok(())
}
pub fn recover(c: &Connection) -> Result<()> {
    // The agent commits its receipt before the stream callback. Replay missing
    // public nodes after a crash; archived nodes still occupy their original keys.
    let sql="SELECT json_object('s',w.session,'id',w.id,'out',json(e.payload_json),'seq',e.seq) FROM web_turns w JOIN turn_events e ON e.turn_id=w.id WHERE e.seq IN(1,3) AND e.kind='research.delivery' AND NOT EXISTS(SELECT 1 FROM trace_entries t WHERE t.turn_id=w.id AND t.stage=CASE e.seq WHEN 1 THEN 'delivery' ELSE 'audit' END) ORDER BY w.rowid,e.seq";
    for item in b::rows(c, sql, [])? {
        let out = &item["out"];
        let mut r = json!({});
        crate::chat::delivery(&mut r, out);
        let (s, id) = (b::required(&item, "s")?, b::required(&item, "id")?);
        if item["seq"] == 1 {
            delivery(c, s, id, "delivery", &r)?;
        }
        if out["status"] != "pending" {
            delivery(c, s, id, "audit", &r)?;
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
