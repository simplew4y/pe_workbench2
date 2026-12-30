use crate::{
    business as b,
    tracking::{self, arr, s},
    tracking_events::safe_url,
    App,
};
use anyhow::Result;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn number(v: &Value) -> Option<f64> {
    v.as_f64()
        .or_else(|| v.as_str()?.trim().parse().ok())
        .filter(|n| n.is_finite())
}
fn per_share(unit: &str) -> bool {
    unit.contains("/股") || unit.contains("每股") || unit.to_ascii_lowercase().contains("/share")
}
fn unit_currency(unit: &str) -> Option<&'static str> {
    let upper = unit.to_ascii_uppercase();
    [
        ("USD", "USD"),
        ("美元", "USD"),
        ("HKD", "HKD"),
        ("港元", "HKD"),
        ("港币", "HKD"),
        ("EUR", "EUR"),
        ("欧元", "EUR"),
        ("JPY", "JPY"),
        ("日元", "JPY"),
        ("GBP", "GBP"),
        ("英镑", "GBP"),
        ("CNY", "CNY"),
        ("RMB", "CNY"),
        ("人民币", "CNY"),
    ]
    .into_iter()
    .find(|(label, _)| upper.contains(label))
    .map(|(_, currency)| currency)
}
fn links(v: &mut Value) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k.to_ascii_lowercase().ends_with("url") || k.eq_ignore_ascii_case("href") {
                    *x = json!(x.as_str().and_then(safe_url))
                } else {
                    links(x)
                }
            }
        }
        Value::Array(items) => items.iter_mut().for_each(links),
        _ => {}
    }
}
pub fn dashboard(
    a: &App,
    p: &str,
    c: &Connection,
    id: &str,
    requested: Option<&str>,
) -> Result<Value> {
    let t = tracking::base(c, id)?;
    let rs = tracking::runs(c, id)?;
    let latest = rs
        .iter()
        .find(|r| r["status"] != "running")
        .map(|r| s(r, "runId"));
    let selected = requested.or(latest);
    let (mut snap, result) = if let Some(r) = selected {
        let record=b::one(c,"SELECT json_object('snapshot',json(snapshot),'result',json_set(result,'$.undoneAt',undone_at)) FROM tracking_runs WHERE tracking_id=? AND id=?",params![id,r])?;
        (record["snapshot"].clone(), record["result"].clone())
    } else {
        match tracking::snapshot(a, p, c, &t) {
            Ok(snapshot) => (snapshot, Value::Null),
            Err(error) => (
                json!({
                    "state": {},
                    "at": crate::store::now(c)?,
                    "monitors": [],
                    "refs": [{"kind":"material","label":t["targetName"],"materialId":t["targetId"],"materialVersion":t["targetVersion"]},{"kind":"state","label":"分析状态","path":t["statePath"],"status":"broken"}],
                    "issue": error.to_string()
                }),
                Value::Null,
            ),
        }
    };
    if requested.is_none() {
        snap["monitors"] = json!(crate::tracking_monitor::items(c, id)?);
    }
    let previous = if let Some(run) = selected {
        b::rows(c,"SELECT json_object('state',json_extract(snapshot,'$.state'),'result',json(result)) FROM tracking_runs WHERE tracking_id=?1 AND rowid<(SELECT rowid FROM tracking_runs WHERE id=?2) AND json_extract(result,'$.ok')=1 ORDER BY rowid DESC LIMIT 1",params![id,run])?.pop().unwrap_or_default()
    } else {
        Value::Null
    };
    let st = &snap["state"];
    let at = &snap["at"];
    let mut refs = snap["refs"].clone();
    for r in refs.as_array_mut().into_iter().flatten() {
        r["version"] = r["materialVersion"].clone();
        if r["status"].is_null() {
            r["status"] = json!("ok");
        }
    }
    let valuations = arr(st, "valuations");
    let base = valuations
        .iter()
        .find(|v| v["scenario"] == "base" && number(&v["value"]).is_some())
        .cloned()
        .unwrap_or_default();
    let current = number(&st["market"]["price"])
        .or_else(|| number(&st["market"]["current_price"]))
        .or_else(|| number(&st["subject"]["current_price"]));
    let target = number(&base["value"]);
    let currency = s(&st["subject"], "currency");
    let unit = s(&base, "unit");
    let price_unit = st["market"]["price_unit"]
        .as_str()
        .or(st["subject"]["price_unit"].as_str())
        .unwrap_or(if per_share(unit) { unit } else { "" });
    let quote_currency = st["market"]["currency"].as_str().unwrap_or(currency);
    let target_currency = base["currency"].as_str().unwrap_or(currency);
    let pct = if per_share(price_unit)
        && per_share(unit)
        && !currency.is_empty()
        && quote_currency == target_currency
        && unit_currency(unit).is_none_or(|c| c == quote_currency)
        && unit_currency(price_unit).is_none_or(|c| c == quote_currency)
    {
        current
            .zip(target)
            .and_then(|(c, t)| (c > 0.0).then(|| (t / c - 1.0) * 100.0))
            .filter(|n| n.is_finite())
    } else {
        None
    };
    let mut warnings = vec![];
    if let Some(issue) = snap["issue"].as_str() {
        warnings.push(issue);
    }
    if let Some(issue) = result["proposalIssue"].as_str() {
        warnings.push(issue);
    }
    if current.is_none() {
        warnings.push("缺少现价")
    }
    if target.is_none() {
        warnings.push("缺少基准估值")
    }
    if current.is_some() && target.is_some() && pct.is_none() {
        warnings.push("两项价格的计量单位未能核对")
    }
    let conclusion = s(&result, "conclusion");
    let val = json!({
        "company": st["subject"]["company"].as_str().unwrap_or(s(&t,"targetName")),
        "asOf": base["as_of"].as_str(),
        "conclusion": conclusion,
        "currency": currency,
        "priceUnit": price_unit,
        "valueUnit": unit,
        "method": base["method"].as_str(),
        "currentPrice": current,
        "targetPrice": target,
        "upsidePercent": pct,
        "confidence": null,
        "unknowns": warnings,
        "sourceRefs": refs
    });
    let changes = arr(&result["writeback"], "changes");
    let applied = result["writeback"]["applied"] == true;
    let conclusion_changed = !previous.is_null()
        && !conclusion.is_empty()
        && s(&previous["result"], "conclusion") != conclusion;
    let mut deltas = vec![];
    for v in valuations {
        if let Some(old) = arr(&previous["state"], "valuations").iter().find(|o| {
            o["scenario"] == v["scenario"] && o["method"] == v["method"] && o["unit"] == v["unit"]
        }) {
            if let Some((a, b)) = number(&old["value"]).zip(number(&v["value"])) {
                if a != b {
                    deltas.push(json!({"label":format!("{} · {}",s(v,"scenario"),s(v,"method")),"from":a.to_string(),"to":b.to_string(),"note":s(v,"unit"),"tone":"neutral"}));
                }
            }
        }
    }
    let (status, label, kind) = match s(&result, "status") {
        "failed" => ("failed", "运行中断", "failed"),
        "needs_review" | "running" => ("needs_review", "待复核", "review"),
        _ if result["undoneAt"].is_string() => ("updated", "已撤销本轮写回", "business"),
        _ if applied => ("updated", "已写回", "business"),
        _ if result["writeback"]["approval"]["status"] == "rejected" => {
            ("no_change", "审批已拒绝，未写回", "none")
        }
        _ if !changes.is_empty() => ("needs_review", "待审批", "review"),
        _ if !deltas.is_empty() => ("updated", "估值发生变化", "business"),
        "changed" if result["localInputsChanged"] == true => {
            ("updated", "本地资料有变化", "business")
        }
        "changed" => ("updated", "复核发现变化", "business"),
        "reviewed" => ("needs_review", "已复核，未判断变化", "review"),
        _ if selected.is_none() => ("baseline", "初始状态", "baseline"),
        _ => ("no_change", "文件未变更", "none"),
    };
    let vlabel = |key: &str| {
        result["writeback"][key]
            .as_u64()
            .map(|v| format!("v{v}"))
            .unwrap_or_default()
    };
    let change = json!({
        "fromVersion": vlabel("beforeVersion"),
        "toVersion": vlabel("afterVersion"),
        "headline": conclusion,
        "status": status,
        "statusLabel": label,
        "changeKind": kind,
        "auditNote": s(&result,"verificationStatus"),
        "conclusionChanged": conclusion_changed,
        "deltas": deltas,
        "reasons": [],
        "sources": arr(&result, "evidenceReads").iter().map(|r|json!({
            "label":r["url"].as_str().or_else(||r["file"].as_str()).unwrap_or(s(r,"tool")),
            "date":r["version"].as_u64().map(|n|format!("v{n}")).unwrap_or_default()
        })).collect::<Vec<_>>(),
        "notUsed": [],
        "unverified": [],
        "sourceRefs": refs,
        "modelOutputs": arr(&result["writeback"],"outputs"),
        "writeback": {"applied":applied,"undoneAt":result["undoneAt"],"mode":s(&result["writeback"],"mode"),"version":result["writeback"]["version"],"changes":changes}
    });
    let mut rows = BTreeSet::new();
    let mut cols = BTreeSet::new();
    let mut cells = vec![];
    for v in valuations {
        let row = s(v, "scenario");
        let col = s(v, "method");
        if let Some(n) = number(&v["value"]) {
            if !col.is_empty() && !row.is_empty() {
                rows.insert(row);
                cols.insert(col);
                cells.push(json!({"row":row,"column":col,"value":n,"unit":s(v,"unit"),"isBaseCase":v==&base,"sourceRefs":refs}));
            }
        }
    }
    let matrix = json!({
        "title": "情景估值矩阵",
        "valueUnit": unit,
        "unknowns": if cells.len()<valuations.len(){vec!["部分估值缺少方法、情景或数值"]}else{vec![]},
        "available": !cells.is_empty(),
        "rowAxis": {"label":"情景","values":rows},
        "columnAxis": {"label":"方法","values":cols},
        "cells": cells,
        "baseCase": target.map(|v|json!({"value":v,"unit":unit})),
        "tests": arr(st,"sensitivity_tests").iter().filter(|r|r.is_object()).collect::<Vec<_>>(),
        "sourceRefs": refs
    });
    let mut counts = json!({"triggered":0,"warning":0,"unknown":0,"armed":0,"retired":0});
    let mut checks = vec![];
    let mut rules = arr(&snap, "monitors").to_vec();
    for f in arr(st, "falsifiers").iter().filter(|f| f.is_object()) {
        if !rules.iter().any(|r| r["falsifier_id"] == f["id"]) {
            let mut rule = f.clone();
            rule["status"] = json!("unknown");
            rule["falsifier_id"] = f["id"].clone();
            rules.push(rule);
        }
    }
    for item in &rules {
        let mut i = item.clone();
        let k = s(item, "status");
        let (k, label) = match k {
            "armed" => (k, "监测中"),
            "triggered" => (k, "已触发"),
            "warning" => (k, "接近阈值"),
            "retired" => (k, "已停用"),
            _ => ("unknown", "缺少观测"),
        };
        counts[k] = json!(counts[k].as_u64().unwrap() + 1);
        i["thesisId"] = item["thesis_id"].clone();
        i["falsifierId"] = item["falsifier_id"].clone();
        i["observed"] = item
            .get("last_observed")
            .or(item.get("observed"))
            .cloned()
            .unwrap_or_default();
        i["status"] = json!(k);
        i["statusLabel"] = json!(label);
        i["statusMeaning"] = json!(label);
        i["sourceRefs"] = refs.clone();
        checks.push(i);
    }
    let fals = json!({
        "unknowns": if counts["unknown"].as_u64().unwrap_or(0)>0{vec!["部分失效条件尚待检查"]}else{vec![]},
        "theses": arr(st,"theses").iter().filter(|x|x.is_object()).collect::<Vec<_>>(),
        "checks": checks,
        "counts": counts,
        "sourceRefs": refs
    });
    let options = rs
        .iter()
        .map(|r| {
            json!({
                "runId": r["id"],
                "at": r["at"],
                "status": r["status"],
                "label": format!("{} · {}",s(r,"at"),s(r,"status")),
                "hasResult": r["status"]!="running",
                "isLatest": latest==Some(s(r,"id"))
            })
        })
        .collect::<Vec<_>>();
    let mut out = json!({
        "schema": {"name":"pe.investment-dashboard","version":1},
        "projectId": p,
        "asOf": at,
        "timezone": "Asia/Shanghai",
        "dataState": if warnings.is_empty(){"complete"}else if cells.is_empty()&&checks.is_empty(){"empty"}else{"partial"},
        "source": {"trackingId":id,"runId":selected,"materialId":t["targetId"],"materialVersion":refs[0]["version"]},
        "runOptions": options,
        "runs": options,
        "valuationSummary": val,
        "versionChange": change,
        "sensitivityMatrix": matrix,
        "falsificationPanel": fals,
        "refs": refs,
        "warnings": warnings,
        "sections": [{"type":"valuation-summary","version":1,"data":val},{"type":"version-change","version":1,"data":change},{"type":"sensitivity-matrix","version":1,"data":matrix},{"type":"falsification-panel","version":1,"data":fals}]
    });
    links(&mut out);
    Ok(out)
}
