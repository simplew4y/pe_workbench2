use crate::{
    bad, business as b, chat, conflict, not_found, store,
    tracking::{self, arr, base, s},
    App,
};
use anyhow::Result;
use hyper::{Method, StatusCode};
use pe_core::Decimal;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;
pub fn items(c: &Connection, id: &str) -> Result<Vec<Value>> {
    b::rows(c,"SELECT json_set(item,'$.next_check_at',next_at,'$.nextCheckAt',next_at,'$.lastObserved',json_extract(item,'$.last_observed'),'$.lastCheckedAt',json_extract(item,'$.last_checked_at'),'$.thesisId',json_extract(item,'$.thesis_id'),'$.falsifierId',json_extract(item,'$.falsifier_id')) FROM monitor_items WHERE tracking_id=? ORDER BY rowid",[id])
}
fn interval_days(i: &Value) -> Option<i64> {
    match s(i, "frequency") {
        "daily" | "event" => Some(1),
        "weekly" => Some(7),
        "monthly" => Some(30),
        "quarterly" => Some(90),
        _ => None,
    }
}
fn due(i: &Value) -> Result<Option<String>> {
    if i["enabled"] == false || i["status"] == "retired" || i["frequency"] == "event" {
        return Ok(None);
    }
    let days = interval_days(i).ok_or_else(|| bad("监测频率无效"))?;
    Ok(Some(b::next(days * 86_400_000, None)?))
}
fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}
fn derive(st: &Value) -> Vec<Value> {
    arr(st, "falsifiers")
        .iter()
        .enumerate()
        .map(|(n, f)| {
            let mut i = f.clone();
            if !i.is_object() {
                return json!({});
            }
            i["id"] = json!(f["monitor_id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("MON{}", n + 1)));
            i["falsifier_id"] = f["id"].clone();
            if s(&i, "metric").is_empty() {
                i["metric"] = i["statement"].clone();
            }
            if i["source"].is_string() {
                i["source"] = json!({"text":i["source"]});
            }
            i
        })
        .collect()
}
fn validated(id: &str, inputs: &[Value]) -> std::result::Result<Vec<Value>, Vec<String>> {
    let mut errors = vec![];
    let mut keys = BTreeSet::new();
    let mut result = vec![];
    for (index, raw) in inputs.iter().enumerate() {
        if !raw.is_object() {
            errors.push(format!("第 {} 项须为对象", index + 1));
            continue;
        }
        let mut v = raw.clone();
        let key = raw["ruleId"]
            .as_str()
            .or(raw["id"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| format!("MON{}", index + 1));
        if key.is_empty() || key.len() > 160 || !keys.insert(key.clone()) {
            errors.push(format!("监测项标识无效或重复 {key}"))
        }
        v["ruleId"] = json!(key);
        v["id"] = json!(format!("{id}.{key}"));
        v["tracking_id"] = json!(id);
        v["trackingId"] = json!(id);
        if v["source"].is_string() {
            v["source"] = json!({"text":v["source"]});
        }
        for k in ["metric", "thesis_id", "threshold", "action"] {
            if scalar(&v[k]).trim().is_empty() {
                errors.push(format!("{key} 缺少 {k}"))
            }
        }
        if s(&v["source"], "text").trim().is_empty() && s(&v["source"], "primary").trim().is_empty()
        {
            errors.push(format!("{key} 缺少信源"))
        }
        for (k, default, allowed) in [
            (
                "frequency",
                "monthly",
                &["daily", "weekly", "monthly", "quarterly", "event"][..],
            ),
            (
                "autonomy",
                "auto_notify",
                &["observe", "propose", "auto_notify", "auto_silent"][..],
            ),
            (
                "status",
                "armed",
                &["armed", "warning", "triggered", "unknown", "retired"][..],
            ),
        ] {
            if v.get(k).is_none() || v[k].is_null() {
                v[k] = json!(default)
            }
            if !allowed.contains(&s(&v, k)) {
                errors.push(format!("{key} {k} 无效"))
            }
        }
        if v.get("operator")
            .is_some_and(|x| !x.is_null() && !x.is_string())
        {
            errors.push(format!("{key} 比较符须为字符串"));
        }
        if let Some(op) = v["operator"].as_str() {
            if !["", "<", "<=", ">", ">=", "=", "==", "!=", "≤", "≥"].contains(&op) {
                errors.push(format!("{key} 比较符无效"))
            }
        }
        if v.get("enabled").is_some_and(|x| !x.is_boolean()) {
            errors.push(format!("{key} enabled 无效"))
        } else if v.get("enabled").is_none() {
            v["enabled"] = json!(true);
        }
        result.push(v);
    }
    if errors.is_empty() {
        Ok(result)
    } else {
        Err(errors)
    }
}
fn invalid(errors: Vec<String>) -> b::Response {
    (
        StatusCode::BAD_REQUEST,
        json!({"error":"监测方案校验失败","errors":errors}),
    )
}
fn save(c: &Connection, id: &str, item: &Value) -> Result<()> {
    c.execute("INSERT INTO monitor_items VALUES(?,?,?,?,?) ON CONFLICT(id) DO UPDATE SET item=excluded.item,next_at=excluded.next_at",params![s(item,"id"),id,s(item,"ruleId"),item.to_string(),due(item)?])?;
    Ok(())
}
fn broadcast(a: &App, p: &str, c: &Connection, id: &str) -> Result<Value> {
    let list = items(c, id)?;
    a.emit(
        p,
        None,
        json!({"type":"monitor.updated","trackingId":id,"items":list}),
    );
    Ok(json!({"trackingId":id,"items":list}))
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
    let t = base(c, id)?;
    match tail {
        [] if m == Method::GET => b::ok(json!({
            "trackingId": id,
            "items": items(c,id)?,
            "runs": b::rows(c,"SELECT result FROM monitor_runs WHERE tracking_id=? ORDER BY rowid DESC LIMIT 30",[id])?
        })),
        ["plan" | "activate"] if m == Method::POST => {
            let st = tracking::state(&a.project(p)?, &t)?;
            let derived = derive(&st);
            let input = match v.get("items") {
                Some(Value::Array(list)) => list,
                Some(_) => return Ok(invalid(vec!["items 须为数组".into()])),
                None => &derived,
            };
            let plan = validated(id, input);
            if tail == ["plan"] {
                return b::ok(json!({
                    "schema": "pe.monitoring.plan/v1",
                    "trackingId": id,
                    "statePath": t["statePath"],
                    "targetPath": t["targetPath"],
                    "items": plan.as_ref().ok().unwrap_or(&derived),
                    "warnings": plan.as_ref().err().cloned().unwrap_or_default(),
                    "existing": items(c,id)?
                }));
            }
            if t["running"] == true {
                return Err(conflict("跟踪正在运行"));
            }
            let rules = match plan {
                Ok(r) => r,
                Err(e) => return Ok(invalid(e)),
            };
            let tx = c.transaction()?;
            tx.execute("DELETE FROM monitor_items WHERE tracking_id=?", [id])?;
            for i in &rules {
                save(&tx, id, i)?;
            }
            tx.commit()?;
            let out = broadcast(a, p, c, id)?;
            tracking::emit(a, p, c, id)?;
            b::ok(out)
        }
        ["check"] if m == Method::POST => start(a, p, c, id, v, false),
        _ => Err(not_found()),
    }
}
pub fn update(a: &App, p: &str, c: &Connection, id: &str, v: &Value) -> Result<b::Response> {
    let mut row = b::one(c, "SELECT item FROM monitor_items WHERE id=?", [id])?;
    let tid = s(&row, "tracking_id").to_owned();
    if base(c, &tid)?["running"] == true {
        return Err(conflict("检查正在进行"));
    }
    for k in [
        "enabled",
        "threshold",
        "operator",
        "frequency",
        "warning",
        "status",
        "action",
        "autonomy",
        "source",
    ] {
        if let Some(x) = v.get(k) {
            row[k] = x.clone()
        }
    }
    let rules = match validated(&tid, &[row]) {
        Ok(r) => r,
        Err(e) => return Ok(invalid(e)),
    };
    save(c, &tid, &rules[0])?;
    broadcast(a, p, c, &tid)?;
    tracking::emit(a, p, c, &tid)?;
    b::ok(json!({"item":rules[0],"trackingId":tid}))
}
fn matches_threshold(value: Decimal, rule: &Value, default_op: &str) -> Option<bool> {
    let text = scalar(rule);
    let text = text.trim();
    let (op, raw) = ["<=", ">=", "==", "!=", "≤", "≥", ">", "<", "="]
        .into_iter()
        .find_map(|op| text.strip_prefix(op).map(|r| (op, r)))
        .unwrap_or((default_op, text));
    let n: Decimal = raw.trim().parse().ok()?;
    Some(match op {
        "<" => value < n,
        "<=" | "≤" => value <= n,
        ">" => value > n,
        ">=" | "≥" => value >= n,
        "=" | "==" => value == n,
        "!=" => value != n,
        _ => return None,
    })
}
fn observed_time(text: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::{DateTime, NaiveDate, TimeDelta};
    DateTime::parse_from_rfc3339(text)
        .map(|t| t.to_utc())
        .ok()
        .or_else(|| {
            // Date-only observations are effective at the start of the Shanghai day.
            let day = NaiveDate::parse_from_str(text, "%Y-%m-%d").ok()?;
            day.and_hms_opt(0, 0, 0)?
                .and_utc()
                .checked_sub_signed(TimeDelta::hours(8))
        })
}

fn observe(st: &Value, i: &Value, at: &str) -> Value {
    let obs = arr(st, "observations").iter().rev().find(|o| {
        o["monitor_id"] == i["ruleId"]
            || o["falsifier_id"]
                .as_str()
                .is_some_and(|f| !f.is_empty() && f == s(i, "falsifier_id"))
    });
    let f = arr(st, "falsifiers")
        .iter()
        .find(|f| f["id"].is_string() && f["id"] == i["falsifier_id"]);
    let source = obs.or(f).unwrap_or(&Value::Null);
    let observed = if obs.is_some() {
        source.get("value").or(source.get("observed"))
    } else {
        source.get("last_observed").or(source.get("observed"))
    };
    let stamp = ["observed_at", "last_observed_at", "as_of", "date"]
        .iter()
        .find_map(|k| source[*k].as_str());
    let timestamp = stamp.and_then(observed_time);
    let last = i["last_checked_at"].as_str().and_then(observed_time);
    let fresh = timestamp.zip(observed_time(at)).is_some_and(|(seen, now)| {
        seen <= now
            && now - seen < chrono::TimeDelta::days(interval_days(i).unwrap_or(1))
            && last.is_none_or(|prior| seen > prior)
    });
    let val = observed.and_then(|v| scalar(v).parse::<Decimal>().ok());
    let op = s(i, "operator");
    let status = match val.and_then(|v| matches_threshold(v, &i["threshold"], op)) {
        Some(true) => "triggered",
        Some(false) if val.and_then(|v| matches_threshold(v, &i["warning"], op)) == Some(true) => {
            "warning"
        }
        Some(false) => "armed",
        None => "unknown",
    };
    let mut row = i.clone();
    // A poll time is not an observation time. Undated or repeated local data
    // may be shown for context, but must not clear or trigger a fresh alert.
    row["status"] = json!(if fresh { status } else { "unknown" });
    row["last_checked_at"] = json!(at);
    row["last_observed"] = json!(observed.filter(|_| fresh).map(scalar));
    row["observedAt"] = json!(stamp);
    row["localValue"] = json!(observed.map(scalar));
    row["sourceKind"] = json!("local_state");
    row["note"] = json!(if val.is_none() {
        "本地分析状态缺少可核验的数值"
    } else if timestamp.is_none() {
        "本地记录缺少有效观测日期"
    } else if !fresh {
        "未取得本轮有效的新观测"
    } else if status == "unknown" {
        "阈值无法核对"
    } else {
        "依据本地分析状态核对"
    });
    row
}
pub fn start(
    a: &App,
    p: &str,
    c: &mut Connection,
    id: &str,
    v: &Value,
    scheduled: bool,
) -> Result<b::Response> {
    let t = base(c, id)?;
    if t["running"] == true {
        return Err(conflict("跟踪正在运行"));
    }
    let all = items(c, id)?;
    let at = store::now(c)?;
    let ids = match v.get("itemIds") {
        Some(Value::Array(list)) => list.as_slice(),
        None => &[],
        _ => return Err(bad("监测标识列表无效")),
    };
    if ids
        .iter()
        .any(|id| !all.iter().any(|i| i["id"] == *id || i["ruleId"] == *id))
    {
        return Err(bad("未知监测项"));
    }
    let active = all
        .iter()
        .filter(|i| {
            i["enabled"] == true
                && i["status"] != "retired"
                && (ids.is_empty() || ids.contains(&i["id"]) || ids.contains(&i["ruleId"]))
                && (!scheduled
                    || i["next_check_at"]
                        .as_str()
                        .is_some_and(|x| x <= at.as_str()))
        })
        .collect::<Vec<_>>();
    if active.is_empty() {
        return Err(conflict("没有待检查的监测项"));
    }
    let root = a.project(p)?;
    let st = tracking::state(&root, &t)?;
    let checks = active
        .into_iter()
        .map(|i| observe(&st, i, &at))
        .collect::<Vec<_>>();
    let run = pe_agent::turn_id();
    let tx = c.transaction()?;
    if tx.execute("UPDATE trackings SET monitor_run_id=? WHERE id=? AND monitor_run_id IS NULL AND run_id IS NULL",params![run,id])?!=1{return Err(conflict("监测检查正在运行"))}
    tx.execute(
        "INSERT INTO monitor_runs VALUES(?,?,?,?)",
        params![
            run,
            id,
            json!({"id":run,"status":"running"}).to_string(),
            at
        ],
    )?;
    tx.commit()?;
    let app = a.clone();
    let project = p.to_owned();
    let tracking = id.to_owned();
    let rid = run.clone();
    b::spawn(a, p, async move {
        let prompt = format!(
            "只读复核本地分析状态中的监测记录与证据缺口。unknown 表示尚未核实，localValue 仅供参考，不能当成本轮观测。记录：{}",
            json!(checks)
        );
        let out = chat::job_turn(
            &app,
            &project,
            s(&t, "sessionId"),
            &root,
            json!({"text":prompt,"readOnly":true}),
        )
        .await;
        let _lock = app.writes.lock().unwrap();
        let mut c = store::db(&root)?;
        let tx = c.transaction()?;
        let (reviewed, body, turn) = match out {
            Ok(r) => (
                r["verificationStatus"] == "reviewed" && r["status"] == "completed",
                s(&r, "text").to_owned(),
                r["turnId"].clone(),
            ),
            Err(e) => (false, e.to_string(), Value::Null),
        };
        for i in &checks {
            save(&tx, &tracking, i)?;
        }
        let complete = reviewed && checks.iter().all(|i| i["status"] != "unknown");
        let result = json!({"id":rid,"at":at,"status":if complete{"completed"}else{"needs_review"},"monitorChecks":checks,"conclusion":body,"turnId":turn,"sourceKind":"local_state"});
        tx.execute(
            "UPDATE monitor_runs SET result=? WHERE id=?",
            params![result.to_string(), rid],
        )?;
        tx.execute(
            "UPDATE trackings SET monitor_run_id=NULL WHERE id=? AND monitor_run_id=?",
            params![tracking, rid],
        )?;
        let note = b::notice(
            &tx,
            if complete {
                "本地监测检查完成"
            } else {
                "本地监测待复核"
            },
            &body,
            "monitor",
            if !complete
                || checks
                    .iter()
                    .any(|i| i["status"] == "triggered" || i["status"] == "warning")
            {
                "warn"
            } else {
                "info"
            },
            json!({"trackingId":tracking,"monitorRunId":rid}),
        )?;
        tx.commit()?;
        broadcast(&app, &project, &c, &tracking)?;
        b::emit(
            &app,
            &project,
            "notification.created",
            "notification",
            &note,
        );
        tracking::emit(&app, &project, &c, &tracking)
    });
    tracking::emit(a, p, c, id)?;
    Ok((
        StatusCode::ACCEPTED,
        json!({"runId":run,"tracking":tracking::detail(c,id)?}),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn monitoring_only_accepts_dated_observations_within_the_current_period() {
        let rule = json!({"ruleId":"MON1","frequency":"daily","threshold":"<75"});
        let at = "2026-12-14T02:00:00.000Z";
        let check = |date: Option<&str>| {
            let st =
                json!({"observations":[{"monitor_id":"MON1","value":"72","observed_at":date}]});
            observe(&st, &rule, at)
        };
        // The source day is in Shanghai local time.
        assert_eq!(check(Some("2026-12-14"))["status"], "triggered");
        for date in [
            None,
            Some("invalid"),
            Some("2026-12-13"),
            Some("2026-12-15"),
        ] {
            let result = check(date);
            assert_eq!(result["status"], "unknown");
            assert!(result["last_observed"].is_null());
            assert_eq!(result["localValue"], "72");
        }
    }
}
