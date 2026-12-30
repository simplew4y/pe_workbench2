use crate::{
    bad,
    business::{self as b, Response},
    chat, conflict, not_found, store, App,
};
use anyhow::Result;
use hyper::{Method, StatusCode};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
const SELECT:&str="SELECT json_object('id',id,'title',title,'name',title,'desc',prompt,'prompt',prompt,'schedule',schedule,'scheduleShort',schedule,'enabled',json(iif(enabled,'true','false')),'status',status,'running',json(iif(run_id IS NULL,'false','true')),'sessionId',session_id,'inputIds',json(input_ids),'intervalMs',interval_ms,'dailyTime',daily_time,'nextRunAt',next_run_at,'nextRun',coalesce(next_run_at,'—'),'lastRunAt',last_run_at,'lastRun',json(last_result),'lastResult',json(last_result),'history',json((SELECT json_group_array(json(result)) FROM (SELECT result FROM plan_runs WHERE plan_id=plans.id ORDER BY rowid DESC LIMIT 100)))) FROM plans";
// Match the definition and scheduling state the user actually reviewed, even
// when another window has just edited or run the same plan. Historical answers
// can be large and need not travel back to the server in a management request.
fn versioned(mut plan: Value) -> Value {
    let state = json!([
        plan["id"],
        plan["title"],
        plan["prompt"],
        plan["intervalMs"],
        plan["dailyTime"],
        plan["inputIds"],
        plan["sessionId"],
        plan["enabled"],
        plan["running"],
        plan["lastRunAt"],
        plan["nextRunAt"],
    ]);
    plan["revision"] = json!(pe_verify::publish::hash(state.to_string().as_bytes()));
    plan
}
fn get(c: &Connection, id: &str) -> Result<Value> {
    b::one(
        c,
        &format!("{SELECT} WHERE id=? AND status!='deleted'"),
        [id],
    )
    .map(versioned)
}

fn check_revision(plan: &Value, v: &Value) -> Result<()> {
    if plan["revision"] != b::required(v, "revision")? {
        return Err(conflict("计划已更新，请核对最新内容后重新操作。"));
    }
    Ok(())
}
fn schedule(v: &Value) -> Result<(String, i64, Option<String>)> {
    let obj = &v["schedule"];
    let daily = v["dailyTime"]
        .as_str()
        .or(obj["dailyTime"].as_str())
        .or_else(|| obj.as_str().and_then(|s| s.strip_prefix("每天 ")));
    if let Some(t) = daily {
        b::clock(t)?;
        return Ok((format!("每天 {t}"), 86400000, Some(t.into())));
    }
    let minutes = v.get("intervalMinutes").or(obj.get("intervalMinutes"));
    let ms = if let Some(value) = v.get("intervalMs").or(obj.get("intervalMs")) {
        value.as_i64().ok_or_else(|| bad("intervalMs 无效"))?
    } else if let Some(value) = minutes {
        value
            .as_i64()
            .and_then(|n| n.checked_mul(60000))
            .ok_or_else(|| bad("intervalMinutes 无效"))?
    } else {
        match obj.as_str() {
            Some("hourly") => 3600000,
            Some("daily") | None if obj.is_null() || obj == "daily" => 86400000,
            _ => return Err(bad("请指定 intervalMinutes、intervalMs 或每天 HH:MM")),
        }
    };
    if !(1..=31536000000).contains(&ms) {
        return Err(bad("调度间隔超限"));
    }
    let label = if ms % 60000 == 0 {
        format!("每 {} 分钟", ms / 60000)
    } else {
        format!("每 {ms} 毫秒")
    };
    Ok((label, ms, None))
}
pub fn route(
    a: &App,
    p: &str,
    c: &mut Connection,
    path: &[&str],
    m: &Method,
    v: &Value,
) -> Result<Response> {
    match path {
        [] if m == Method::GET => b::ok(Value::Array(
            b::rows(
                c,
                &format!("{SELECT} WHERE status!='deleted' ORDER BY rowid DESC"),
                [],
            )?
            .into_iter()
            .map(versioned)
            .collect(),
        )),
        [] if m == Method::POST => {
            let title = b::required(v, "title")?;
            let prompt = b::required(v, "prompt")?;
            let (label, ms, daily) = schedule(v)?;
            let enabled = v["enabled"].as_bool().unwrap_or(true);
            let inputs = b::ids(&a.project(p)?, p, &v["inputIds"])?;
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let session = if let Some(id) = v["sessionId"].as_str() {
                store::session(&tx, id)?;
                id.to_owned()
            } else {
                chat::insert_session(&tx, a, title, v)?
            };
            let id = pe_agent::turn_id();
            tx.execute("INSERT INTO plans(id,title,prompt,schedule,interval_ms,daily_time,enabled,status,session_id,input_ids,created_at,next_run_at) VALUES(?,?,?,?,?,?,?,'idle',?,?,?,?)",
                params![id,title,prompt,label,ms,daily,enabled,session,json!(inputs).to_string(),store::now(&tx)?,enabled.then(||b::next(ms,daily.as_deref())).transpose()?])?;
            let plan = get(&tx, &id)?;
            tx.commit()?;
            b::emit(a, p, "plan.updated", "plan", &plan);
            Ok((StatusCode::CREATED, plan))
        }
        [id, action @ ("edit" | "delete")] if m == Method::POST => {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let plan = get(&tx, id)?;
            if plan["running"] == true {
                return Err(conflict("本次研究正在运行，请在结束后编辑或删除计划。"));
            }
            check_revision(&plan, v)?;
            if *action == "delete" {
                if v["confirm"] != true {
                    return Err(bad("请确认删除计划。"));
                }
                // plan_runs references this row. Retire the schedule without
                // deleting past executions, conversations or notifications.
                tx.execute(
                    "UPDATE plans SET enabled=0,next_run_at=NULL,status='deleted' WHERE id=?",
                    [id],
                )?;
                tx.commit()?;
                let removed = json!({"id": id, "deleted": true});
                b::emit(a, p, "plan.deleted", "plan", &removed);
                return b::ok(removed);
            }
            let title = b::required(v, "title")?;
            let prompt = b::required(v, "prompt")?;
            if !v["inputIds"].is_array()
                || (v.get("dailyTime").is_none()
                    && v.get("intervalMs").is_none()
                    && v.get("intervalMinutes").is_none())
            {
                return Err(bad("保存修改需要明确选择材料和周期。"));
            }
            let (label, ms, daily) = schedule(v)?;
            let inputs = b::ids(&a.project(p)?, p, &v["inputIds"])?;
            // Consent to the old schedule does not cover different materials
            // or a new prompt. Re-enabling uses the normal confirmation flow.
            tx.execute("UPDATE plans SET title=?,prompt=?,schedule=?,interval_ms=?,daily_time=?,input_ids=?,enabled=0,next_run_at=NULL WHERE id=?",
                params![title, prompt, label, ms, daily, json!(inputs).to_string(), id])?;
            let plan = get(&tx, id)?;
            tx.commit()?;
            b::emit(a, p, "plan.updated", "plan", &plan);
            b::ok(plan)
        }
        [id, "toggle"] if m == Method::POST => {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let plan = get(&tx, id)?;
            if v.get("revision").is_some() {
                check_revision(&plan, v)?;
            }
            let enabled = v["enabled"].as_bool().unwrap_or(plan["enabled"] != true);
            let next = enabled
                .then(|| {
                    b::next(
                        plan["intervalMs"].as_i64().unwrap(),
                        plan["dailyTime"].as_str(),
                    )
                })
                .transpose()?;
            tx.execute(
                "UPDATE plans SET enabled=?,next_run_at=? WHERE id=?",
                params![enabled, next, id],
            )?;
            let plan = get(&tx, id)?;
            tx.commit()?;
            b::emit(a, p, "plan.updated", "plan", &plan);
            b::ok(plan)
        }
        [id, "run"] if m == Method::POST => {
            if v.get("revision").is_some() {
                check_revision(&get(c, id)?, v)?;
            }
            Ok((StatusCode::ACCEPTED, start(a, p, c, id, false)?))
        }
        _ => Err(not_found()),
    }
}
pub fn start(a: &App, p: &str, c: &mut Connection, id: &str, due: bool) -> Result<Value> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let plan = get(&tx, id)?;
    let run = pe_agent::turn_id();
    let now = store::now(&tx)?;
    let claimed=tx.execute("UPDATE plans SET status='running',run_id=? WHERE id=? AND run_id IS NULL AND (?=0 OR (enabled=1 AND next_run_at<=?))",params![run,id,due,now])?;
    if claimed == 0 {
        return if due {
            Ok(Value::Null)
        } else {
            Err(conflict("计划正在运行"))
        };
    }
    let active = get(&tx, id)?;
    tx.commit()?;
    b::emit(a, p, "plan.updated", "plan", &active);
    let app = a.clone();
    let project = p.to_string();
    let root = a.project(p)?;
    let id = id.to_string();
    b::spawn(a, p, async move {
        let out = chat::job_turn(
            &app,
            &project,
            plan["sessionId"].as_str().unwrap(),
            &root,
            json!({"text":plan["prompt"],"attachments":plan["inputIds"]}),
        )
        .await;
        let mut c = store::db(&root)?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = get(&tx, &id)?;
        let at = store::now(&tx)?;
        let (ok, status, body, turn) = match out {
            Ok(r) => {
                let ok = r["status"] == "completed" && r["verificationStatus"] == "reviewed";
                let message = if ok { &r["text"] } else { &r["reason"] };
                (
                    ok,
                    r["status"].as_str().unwrap_or("failed").to_owned(),
                    message.as_str().unwrap_or_default().to_owned(),
                    r["turnId"].clone(),
                )
            }
            Err(e) => (false, "failed".into(), e.to_string(), Value::Null),
        };
        let result =
            json!({"at":at,"ok":ok,"status":status,"message":body,"note":body,"turnId":turn});
        let next = (row["enabled"] == true)
            .then(|| {
                b::next(
                    row["intervalMs"].as_i64().unwrap(),
                    row["dailyTime"].as_str(),
                )
            })
            .transpose()?;
        tx.execute("UPDATE plans SET status=?,last_run_at=?,last_result=?,next_run_at=?,run_id=NULL WHERE id=? AND run_id=?",params![if ok{"completed"}else{&status},at,result.to_string(),next,id,run])?;
        tx.execute(
            "INSERT INTO plan_runs VALUES(?,?,?,?)",
            params![run, id, at, result.to_string()],
        )?;
        let note = b::notice(
            &tx,
            plan["title"].as_str().unwrap(),
            &body,
            "plan",
            if ok { "info" } else { "warning" },
            json!({"planId":id,"sessionId":plan["sessionId"],"turnId":turn}),
        )?;
        let completed = get(&tx, &id)?;
        tx.commit()?;
        b::emit(&app, &project, "plan.updated", "plan", &completed);
        b::emit(
            &app,
            &project,
            "notification.created",
            "notification",
            &note,
        );
        Ok(())
    });
    Ok(json!({"accepted":true,"plan":active}))
}
