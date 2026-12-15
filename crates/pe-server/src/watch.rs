use crate::{
    bad,
    business::{self as b, Response},
    chat, conflict, materials, not_found, store, tracking, App,
};
use anyhow::{Context, Result};
use hyper::{Method, StatusCode};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
const WATCH:&str="SELECT json_object('id',id,'name',name,'enabled',json(iif(enabled,'true','false')),'status',status,'intervalMinutes',interval_minutes,'deepCheckTime',deep_check_time,'conditions',json(conditions),'inputIds',json(bindings),'autoBind',json(iif(automatic_bindings,'true','false')),'brief',json(brief),'modelPath',json_extract(brief,'$.modelPath'),'reportPath',json_extract(brief,'$.reportPath'),'createdAt',created_at,'nextScanAt',next_scan_at,'nextDeepAt',next_deep_at,'lastScanAt',last_scan_at,'sessionId',session_id,'counts',json_object('unread',unread,'findings',(SELECT count(*) FROM watch_messages WHERE watch_id=watches.id AND kind='finding')),'lastCheck',json((SELECT payload FROM watch_logs WHERE watch_id=watches.id AND kind='run_end' AND json_extract(payload,'$.trigger')!='ask' ORDER BY seq DESC LIMIT 1))) FROM watches";
const MESSAGES:&str="SELECT json_object('id',id,'watchId',watch_id,'runId',run_id,'role',role,'kind',kind,'title',title,'body',body,'createdAt',at,'at',at) FROM watch_messages WHERE watch_id=?1";
const LOGS:&str="SELECT json_object('seq',seq,'id',seq,'watchId',watch_id,'runId',run_id,'kind',kind,'payload',json(payload),'at',at) FROM watch_logs WHERE watch_id=?1";
fn get(c: &Connection, id: &str) -> Result<Value> {
    b::one(c, &format!("{WATCH} WHERE id=?"), [id])
}
fn messages(c: &Connection, id: &str, limit: u32, after: Option<&String>) -> Result<Vec<Value>> {
    let mut rows=b::rows(c,&format!("{MESSAGES} AND (?2 IS NULL OR rowid>coalesce((SELECT rowid FROM watch_messages WHERE id=?2 AND watch_id=?1),0)) ORDER BY rowid DESC LIMIT ?3"),params![id,after,limit])?;
    rows.reverse();
    Ok(rows)
}
// Only use a state file belonging to the report or included in this watch's
// selected inputs. A working model or state mirror isn't a published report.
fn focus(state: &Value) -> (Value, Vec<Value>, Vec<Value>) {
    let base = tracking::arr(state, "valuations")
        .iter()
        .find(|v| v["scenario"] == "base")
        .cloned()
        .unwrap_or_default();
    let mut sensitivities = tracking::arr(state, "sensitivities")
        .iter()
        .filter(|s| s.is_object())
        .cloned()
        .collect::<Vec<_>>();
    for item in &mut sensitivities {
        if item["impactPercent"].is_null() {
            item["impactPercent"] = item["impact_percent"].clone();
        }
    }
    let impact = |v: &Value| {
        v["impactPercent"]
            .as_f64()
            .or_else(|| {
                v["impactPercent"]
                    .as_str()?
                    .trim_end_matches('%')
                    .parse()
                    .ok()
            })
            .unwrap_or_default()
            .abs()
    };
    sensitivities.sort_by(|a, b| impact(b).total_cmp(&impact(a)));
    sensitivities.truncate(3);
    let falsifiers = tracking::arr(state, "falsifiers")
        .iter()
        .filter(|f| f.is_object())
        .cloned()
        .collect();
    (base, sensitivities, falsifiers)
}
fn binding(
    a: &App,
    p: &str,
    name: &str,
    explicit: Option<&Value>,
) -> Result<(Vec<String>, Value, Value)> {
    let root = a.project(p)?;
    let list = materials::list(&root, p)?;
    let inputs = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["kind"] == "input");
    let ids = if let Some(v) = explicit {
        b::ids(&root, p, v)?
    } else {
        inputs
            .clone()
            .filter_map(|m| m["id"].as_str().map(String::from))
            .collect()
    };
    let bound=inputs.filter(|m|ids.iter().any(|id|m["id"]==**id)).map(|m|json!({"id":m["id"],"name":m["name"],"path":m["relPath"],"version":m["version"],"sha256":m["versions"][0]["sha256"]})).collect::<Vec<_>>();
    let report = list
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| explicit.is_none() && tracking::s(m, "id").starts_with("report:"))
        .max_by_key(|m| m["updatedAt"].as_str());
    let companion = report
        .map(|m| {
            std::path::Path::new(tracking::s(m, "relPath")).with_file_name("analysis-state.json")
        })
        .filter(|path| root.join(path).is_file());
    let mut warnings = vec![];
    let mut state = Value::Null;
    let mut state_path = None;
    if let Some(path) = companion {
        match tracking::state(&root, &json!({"statePath":path})) {
            Ok(v) => {
                state = v;
                state_path = Some(path);
            }
            Err(_) => warnings.push("同目录分析状态不可用，未加载估值关注点"),
        }
    } else if let Some(input) = bound.iter().find(|m| m["name"] == "analysis-state.json") {
        let (_, path, _) = materials::blob(&root, p, tracking::s(input, "id"), None)?;
        match serde_json::from_reader::<_, Value>(std::fs::File::open(path)?) {
            Ok(v) if v.is_object() => {
                state = v;
                state_path = Some(tracking::s(input, "path").into());
            }
            _ => warnings.push("分析状态无法解析，未加载估值关注点"),
        }
    }
    let subject = &state["subject"];
    let company = subject["company"].as_str().filter(|n| !n.trim().is_empty());
    let requested_model = subject["model_file"].as_str();
    let model = bound.iter().find(|m| {
        let path = tracking::s(m, "path");
        let lower = path.to_lowercase();
        (lower.ends_with(".xlsx") || lower.ends_with(".xlsm"))
            && requested_model.is_none_or(|rel| path == rel || m["name"] == rel)
    });
    let target = if name.is_empty() {
        company
            .or_else(|| model.or(bound.first()).and_then(|m| m["name"].as_str()))
            .or_else(|| report.and_then(|m| m["name"].as_str()))
            .unwrap_or("项目盯盘")
    } else {
        name
    };
    let (base, sensitivities, falsifiers) = focus(&state);
    if base.is_null() {
        warnings.push("缺少基准估值，本次仅复核可读取的材料");
    }
    let brief = json!({"target":{"company":target,"subject":company,"security":subject["security"]},
        "valuation":{"base":base},"bindings":bound,"statePath":state_path,
        "modelPath":model.map(|m|&m["path"]),"reportPath":report.map(|m|&m["relPath"]),
        "reportId":report.map(|m|&m["id"]),"sensitivities":sensitivities,"falsifiers":falsifiers,
        "warnings":warnings});
    let detection = json!({"found":!bound.is_empty()||report.is_some(),"company":target,"security":subject["security"],
        "baseValue":base["value"],"modelPath":brief["modelPath"],"reportPath":brief["reportPath"],
        "focus":{"base":base,"sensitivities":sensitivities,"falsifiers":falsifiers},"warnings":warnings});
    Ok((ids, brief, detection))
}
fn view(a: &App, p: &str, c: &Connection, id: Option<&str>) -> Result<Value> {
    let w = if let Some(id) = id {
        Some(get(c, id)?)
    } else {
        b::rows(c, WATCH, [])?.pop()
    };
    let (messages, checks, detect) = if let Some(w) = &w {
        let id = b::required(w, "id")?;
        (messages(c,id,200,None)?,b::rows(c,"SELECT payload FROM watch_logs WHERE watch_id=? AND kind='run_end' AND json_extract(payload,'$.trigger')!='ask' ORDER BY seq DESC LIMIT 20",[id])?,json!({"found":true,"company":w["name"],"baseValue":w["brief"]["valuation"]["base"]["value"],"focus":{"base":w["brief"]["valuation"]["base"],"sensitivities":w["brief"]["sensitivities"],"falsifiers":w["brief"]["falsifiers"]}}))
    } else {
        (vec![], vec![], binding(a, p, "", None)?.2)
    };
    Ok(json!({"watch":w,"checks":checks,"messages":messages,"detection":detect}))
}
fn save(
    a: &App,
    p: &str,
    c: &mut Connection,
    id: Option<&str>,
    v: &Value,
    refresh: bool,
) -> Result<(bool, Value)> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let prior = if let Some(id) = id {
        get(&tx, id)?
    } else {
        b::rows(&tx, WATCH, [])?.pop().unwrap_or(Value::Null)
    };
    let created = prior.is_null();
    let enabled = v["enabled"].as_bool().unwrap_or_else(|| {
        if created {
            true
        } else {
            prior["enabled"] == true
        }
    });
    let interval = v
        .get("intervalMinutes")
        .or(prior.get("intervalMinutes"))
        .map(|n| n.as_i64().ok_or_else(|| bad("频次必须为整数")))
        .transpose()?
        .unwrap_or(60);
    if !(1..=525600).contains(&interval) {
        return Err(bad("频次必须在 1 至 525600 分钟之间"));
    }
    let deep = v["deepCheckTime"]
        .as_str()
        .or(prior["deepCheckTime"].as_str())
        .unwrap_or("18:00");
    b::clock(deep)?;
    let inputs = v.get("materialIds").or(v.get("inputIds")).or_else(|| {
        if prior["autoBind"] == false {
            prior.get("inputIds")
        } else {
            None
        }
    });
    let proposed = v["name"]
        .as_str()
        .or(v["target"].as_str())
        .or(v["target"]["company"].as_str())
        .or(prior["name"].as_str())
        .unwrap_or("");
    let (ids, brief, _) = binding(a, p, proposed, inputs)?;
    let name = b::required(&brief["target"], "company")?;
    let conditions = v
        .get("conditions")
        .or(prior.get("conditions"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let next = if !enabled {
        None
    } else if !created && prior["enabled"] == true && prior["intervalMinutes"] == interval {
        prior["nextScanAt"].as_str().map(String::from)
    } else {
        Some(b::next(interval * 60000, None)?)
    };
    let next_deep = if !enabled {
        None
    } else if prior["enabled"] == true && prior["deepCheckTime"] == deep {
        prior["nextDeepAt"].as_str().map(String::from)
    } else {
        Some(b::next(0, Some(deep))?)
    };
    let id = if created {
        let id = pe_agent::turn_id();
        let session = b::session(&tx, a, &format!("盯盘 · {name}"), &Value::Null)?;
        tx.execute("INSERT INTO watches(id,name,enabled,interval_minutes,deep_check_time,conditions,bindings,automatic_bindings,brief,status,session_id,created_at,next_scan_at,next_deep_at) VALUES(?,?,?,?,?,?,?,?,?,'idle',?,?,?,?)",
            params![id,name,enabled,interval,deep,conditions.to_string(),json!(ids).to_string(),inputs.is_none(),brief.to_string(),session,store::now(&tx)?,next,next_deep])?;
        id
    } else {
        let id = b::required(&prior, "id")?;
        tx.execute("UPDATE watches SET name=?,enabled=?,interval_minutes=?,deep_check_time=?,conditions=?,bindings=?,automatic_bindings=?,brief=?,next_scan_at=?,next_deep_at=? WHERE id=?",params![name,enabled,interval,deep,conditions.to_string(),json!(ids).to_string(),inputs.is_none(),brief.to_string(),next,next_deep,id])?;
        id.into()
    };
    let mut result = view(a, p, &tx, Some(&id))?;
    result["created"] = json!(created);
    result["refreshed"] = json!(refresh);
    tx.commit()?;
    b::emit(a, p, "watch.updated", "watch", &result["watch"]);
    Ok((created, result))
}
fn log(c: &Connection, id: &str, run: &str, kind: &str, payload: Value) -> Result<()> {
    c.execute(
        "INSERT INTO watch_logs(watch_id,run_id,kind,payload,at) VALUES(?,?,?,?,?)",
        params![id, run, kind, payload.to_string(), store::now(c)?],
    )?;
    Ok(())
}
fn message(
    c: &Connection,
    id: &str,
    run: &str,
    role: &str,
    kind: &str,
    title: &str,
    body: &str,
) -> Result<Value> {
    let key = pe_agent::turn_id();
    c.execute(
        "INSERT INTO watch_messages VALUES(?,?,?,?,?,?,?,?)",
        params![key, id, run, role, kind, title, body, store::now(c)?],
    )?;
    b::one(c, &format!("{MESSAGES} AND id=?2"), params![id, key])
}
pub enum Trigger<'a> {
    Scheduled,
    Manual,
    Deep,
    Ask(&'a str),
}
impl Trigger<'_> {
    fn name(&self) -> &str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::Deep => "deep",
            Self::Ask(_) => "ask",
        }
    }
}
pub fn start(a: &App, p: &str, c: &mut Connection, id: &str, trigger: Trigger) -> Result<Value> {
    let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut w = get(&tx, id)?;
    // Re-resolve bindings on each run so logged hashes describe the current material versions.
    let (inputs, brief, _) = binding(
        a,
        p,
        b::required(&w, "name")?,
        (w["autoBind"] == false).then_some(&w["inputIds"]),
    )?;
    tx.execute(
        "UPDATE watches SET bindings=?,brief=? WHERE id=?",
        params![json!(inputs).to_string(), brief.to_string(), id],
    )?;
    w["inputIds"] = json!(inputs);
    w["brief"] = brief;
    let ask = matches!(trigger, Trigger::Ask(_));
    let due = matches!(trigger, Trigger::Scheduled);
    if !ask && w["enabled"] != true {
        return if due {
            Ok(Value::Null)
        } else {
            Err(conflict("请先开启自动盯盘"))
        };
    }
    let run = pe_agent::turn_id();
    let at = store::now(&tx)?;
    if tx.execute("UPDATE watches SET status=?,run_id=? WHERE id=? AND run_id IS NULL AND (?4=0 OR (enabled=1 AND (next_scan_at<=?5 OR next_deep_at<=?5)))",params![if ask{"answering"}else{"checking"},run,id,due,at])?==0{return if due{Ok(Value::Null)}else{Err(conflict("盯盘助手正在处理上一项任务"))};}
    let mut user = None;
    let deep_due = due && w["nextDeepAt"].as_str().is_some_and(|t| t <= at.as_str());
    let label = if deep_due { "deep" } else { trigger.name() }.to_owned();
    let mut question = if let Trigger::Ask(text) = trigger {
        user = Some(message(&tx, id, &run, "user", "chat", "", text)?);
        format!("盯盘追问。关注点及绑定材料：{}。问题：{text}", w["brief"])
    } else {
        format!("执行{label}盯盘巡检。标的：{}。绑定材料：{}。监控条件：{}。查阅可用材料或公开来源，只报告有证据的重大变化，标出来源。请用 JSON 对象回答，material 表示是否发现重大变化，summary 为结论与证据，evidenceSufficient 表示本轮读取的原文能否支持结论。证据不足时 material 为 null、evidenceSufficient 为 false，并说明缺口。仅当本轮读取并核实了相关原文且未发现变化，才返回 material 为 false、evidenceSufficient 为 true。",w["name"],w["brief"],w["conditions"])
    };
    let mut report_read = false;
    if let Some(report) = w["brief"]["reportId"].as_str() {
        use std::io::Read;
        let (name, path, version) = materials::blob(&a.project(p)?, p, report, None)?;
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take(16 * 1024)
            .read_to_end(&mut bytes)?;
        report_read = !bytes.is_empty();
        question.push_str(&format!(
            "\n绑定报告 {name} v{version} 的原文摘录（最多 16 KiB）\n{}",
            String::from_utf8_lossy(&bytes)
        ));
        log(
            &tx,
            id,
            &run,
            "source",
            json!({"observed":true,"label":name,"version":version,"bytes":bytes.len()}),
        )?;
    }
    log(
        &tx,
        id,
        &run,
        "run_start",
        json!({"trigger":label,"question":question}),
    )?;
    for source in w["brief"]["bindings"].as_array().into_iter().flatten() {
        log(
            &tx,
            id,
            &run,
            "source",
            json!({"label":source["name"],"path":source["path"],"version":source["version"],"sha256":source["sha256"]}),
        )?;
    }
    let active = get(&tx, id)?;
    tx.commit()?;
    if let Some(msg) = &user {
        b::emit(a, p, "watch.message", "message", msg);
    }
    b::emit(a, p, "watch.updated", "watch", &active);
    let (app, project, root, id) = (a.clone(), p.to_string(), a.project(p)?, id.to_string());
    b::spawn(a, p, async move {
        let result = chat::job_turn(
            &app,
            &project,
            w["sessionId"].as_str().unwrap(),
            &root,
            json!({"text":question,"attachments":w["inputIds"],"readOnly":true}),
        )
        .await;
        let mut c = store::db(&root)?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM watches WHERE id=? AND run_id=?)",
            params![id, run],
            |r| r.get::<_, bool>(0),
        )? {
            return Ok(());
        }
        let response = result.and_then(|r| {
            for tool in r["tools"].as_array().into_iter().flatten() {
                log(
                    &tx,
                    &id,
                    &run,
                    "tool_end",
                    json!({"name":tool["name"],"toolCallId":tool["id"],"status":tool["status"]}),
                )?;
            }
            anyhow::ensure!(
                r["status"] == "completed" && r["verificationStatus"] == "reviewed",
                "答复待复核：{}",
                r["reason"].as_str().unwrap_or("审校未通过")
            );
            let reads = r["evidenceReads"].as_array().cloned().unwrap_or_default();
            for source in &reads {
                log(
                    &tx,
                    &id,
                    &run,
                    "source",
                    json!({"observed":true,"source":source,"label":source["tool"]}),
                )?;
            }
            let text = b::required(&r, "text")?;
            if ask {
                return Ok(("answered", text.to_owned()));
            }
            let json_text = text
                .trim()
                .trim_start_matches("```json")
                .trim_start_matches("```")
                .trim_end_matches("```")
                .trim();
            let judgment: Value =
                serde_json::from_str(json_text).context("巡检结果缺少结构化判断")?;
            let summary = b::required(&judgment, "summary")?.to_owned();
            let status = match judgment["material"].as_bool() {
                Some(true) if reads.is_empty() && !report_read => {
                    anyhow::bail!("重大变化缺少本轮材料或公开原文的读取凭证")
                }
                Some(true) if judgment["evidenceSufficient"] != false => "finding",
                // A prior report excerpt on its own cannot prove absence of new events.
                Some(false) if judgment["evidenceSufficient"] == true && !reads.is_empty() => {
                    "quiet"
                }
                _ => "insufficient",
            };
            Ok((status, summary))
        });
        let (status, body) = response.unwrap_or_else(|err| ("failed", err.to_string()));
        let material = match status {
            "finding" => Some(true),
            "quiet" => Some(false),
            _ => None,
        };
        let finding = status == "finding";
        let failed = status == "failed";
        log(
            &tx,
            &id,
            &run,
            if failed {
                "error"
            } else if ask {
                "assistant"
            } else {
                "judgment"
            },
            json!({"material":material,"summary":body,"message":body,"text":body}),
        )?;
        let msg = if finding || ask {
            Some(message(
                &tx,
                &id,
                &run,
                "assistant",
                if failed {
                    "error"
                } else if finding {
                    "finding"
                } else {
                    "chat"
                },
                if finding {
                    "巡检发现"
                } else if failed {
                    "助手未完成"
                } else {
                    ""
                },
                &body,
            )?)
        } else {
            None
        };
        let note = if finding {
            Some(b::notice(
                &tx,
                "盯盘发现",
                &body,
                "watch",
                "warning",
                json!({"trackingId":id,"watchId":id,"runId":run}),
            )?)
        } else {
            None
        };
        let done = store::now(&tx)?;
        let current = get(&tx, &id)?;
        let next = if !ask && current["enabled"] == true {
            Some(b::next(
                current["intervalMinutes"].as_i64().unwrap() * 60000,
                None,
            )?)
        } else {
            current["nextScanAt"].as_str().map(String::from)
        };
        tx.execute("UPDATE watches SET status='idle',run_id=NULL,unread=unread+?,last_scan_at=CASE WHEN ? THEN last_scan_at ELSE ? END,next_scan_at=? WHERE id=?",params![finding,ask,done,next,id])?;
        log(
            &tx,
            &id,
            &run,
            "run_end",
            json!({"runId":run,"trigger":label,"status":status,"startedAt":at,"finishedAt":done,"error":if failed{Some(&body)}else{None},"result":{"material":material,"summary":body,"evidenceSufficient":material.is_some()}}),
        )?;
        if deep_due && current["enabled"] == true {
            tx.execute(
                "UPDATE watches SET next_deep_at=? WHERE id=?",
                params![b::next(0, current["deepCheckTime"].as_str())?, id],
            )?;
        }
        let final_watch = get(&tx, &id)?;
        tx.commit()?;
        if let Some(msg) = msg {
            b::emit(&app, &project, "watch.message", "message", &msg);
        }
        if let Some(note) = note {
            b::emit(
                &app,
                &project,
                "notification.created",
                "notification",
                &note,
            );
        }
        b::emit(&app, &project, "watch.updated", "watch", &final_watch);
        Ok(())
    });
    Ok(json!({"accepted":true,"watch":active,"message":user}))
}
pub fn route(
    a: &App,
    p: &str,
    c: &mut Connection,
    path: &[&str],
    m: &Method,
    q: &b::Query,
    v: &Value,
) -> Result<Response> {
    match path {
        [] if m == Method::GET => b::ok(view(a, p, c, None)?),
        [] if m == Method::POST => {
            let (created, w) = save(a, p, c, None, v, false)?;
            Ok((
                if created {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                },
                w,
            ))
        }
        [id] if m == Method::GET => b::ok(view(a, p, c, Some(id))?),
        [id] if m == Method::PATCH || m == Method::POST => {
            b::ok(save(a, p, c, Some(id), v, false)?.1)
        }
        [id] if m == Method::DELETE => {
            let watch = get(c, id)?;
            c.execute("DELETE FROM watches WHERE id=?", [id])?;
            if watch["status"] != "idle" {
                chat::abort(a, p, b::required(&watch, "sessionId")?, &a.project(p)?)?;
            }
            a.emit(
                p,
                None,
                json!({"type":"watch.deleted","id":id,"watchId":id}),
            );
            b::ok(json!({"removed":true}))
        }
        [id, "read"] if m == Method::POST => {
            if c.execute("UPDATE watches SET unread=0 WHERE id=?", [id])? == 0 {
                return Err(not_found());
            }
            let w = get(c, id)?;
            b::emit(a, p, "watch.updated", "watch", &w);
            b::ok(json!({"watch":w}))
        }
        [id, "refresh"] if m == Method::POST => b::ok(save(a, p, c, Some(id), v, true)?.1),
        [id, "check"] if m == Method::POST => Ok((
            StatusCode::ACCEPTED,
            start(
                a,
                p,
                c,
                id,
                if v["deep"] == true {
                    Trigger::Deep
                } else {
                    Trigger::Manual
                },
            )?,
        )),
        [id, "messages"] if m == Method::POST => Ok((
            StatusCode::ACCEPTED,
            start(a, p, c, id, Trigger::Ask(b::required(v, "text")?))?,
        )),
        [id, "messages"] if m == Method::GET => {
            get(c, id)?;
            b::ok(json!({"messages":messages(c,id,b::limit(q,200,1000)?,q.get("after"))?}))
        }
        [id, "logs"] if m == Method::GET => {
            get(c, id)?;
            let mut logs = b::rows(
                c,
                &format!("{LOGS} AND (?2 IS NULL OR run_id=?2) ORDER BY seq DESC LIMIT ?3"),
                params![id, q.get("run"), b::limit(q, 600, 2000)?],
            )?;
            logs.reverse();
            b::ok(json!({"logs":logs}))
        }
        _ => Err(not_found()),
    }
}
