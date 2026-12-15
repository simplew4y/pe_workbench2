use crate::{
    bad,
    business::{self as b, Response},
    conflict, materials, not_found, store, App,
};
use anyhow::Result;
use hyper::{Method, StatusCode};
use pe_core::CellRef;
use pe_excel::{formula, Workbook};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::BTreeSet;
const SELECT:&str="SELECT json_object('id',id,'kind',kind,'status',status,'title',title,'summary',summary,'threadId',thread_id,'turnId',turn_id,'materialId',material_id,'payload',json(payload_json),'decisionNote',decision_note,'decidedBy',decided_by,'createdAt',created_at,'decidedAt',decided_at,'decision',json_object('reason',decision_note,'actor',decided_by),'execution',json(execution_json),'rowLabels',json_extract(labels_json,'$.rows'),'columnLabels',json_extract(labels_json,'$.columns'),'percentRefs',json_extract(labels_json,'$.percents'),'baseVersion',json_extract(labels_json,'$.version')) FROM approvals";
pub(crate) fn get(c: &Connection, id: &str) -> Result<Value> {
    b::one(c, &format!("{SELECT} WHERE id=?"), [id])
}
fn labels(
    a: &App,
    p: &str,
    material: Option<&str>,
    version: Option<u32>,
    payload: &Value,
) -> Result<Value> {
    let mut out = json!({"rows":{},"columns":{},"percents":[]});
    let Some(id) = material else { return Ok(out) };
    let (name, path, v) = materials::blob(&a.project(p)?, p, id, version)?;
    out["version"] = json!(v);
    if !name.to_lowercase().ends_with(".xlsx") && !name.to_lowercase().ends_with(".xlsm") {
        return Ok(out);
    }
    let w = Workbook::open(&path)?;
    let mut refs = BTreeSet::<CellRef>::new();
    for edit in payload["edits"].as_array().into_iter().flatten() {
        let sheet = b::required(edit, "sheet")?;
        let cell = b::required(edit, "cell")?;
        refs.insert(CellRef {
            sheet: sheet.into(),
            coord: cell.parse().map_err(|_| bad("变更单元格地址无效"))?,
        });
        if let Some(s) = edit["value"].as_str().filter(|s| s.starts_with('=')) {
            if let Ok(expr) = formula::parse(s) {
                let mut operands = vec![];
                if expr.references(sheet, &mut operands).is_ok() {
                    refs.extend(operands);
                }
            }
        }
    }
    for change in payload["changes"].as_array().into_iter().flatten() {
        if let Some(s) = change["ref"].as_str() {
            refs.insert(s.parse().map_err(|_| bad("变更引用地址无效"))?);
        }
    }
    let mut percents = vec![];
    for addr in refs {
        let label = format!("{}!{}", addr.sheet, addr.coord);
        if let Some(fact) = w.fact(&addr) {
            out["rows"][&label] = json!(fact.metric);
            let col = addr
                .coord
                .to_string()
                .trim_end_matches(|c: char| c.is_ascii_digit())
                .to_owned();
            out["columns"][&label] = json!(w.sheets[&addr.sheet]
                .headers
                .range(..=addr.coord.row)
                .rev()
                .filter(|(_, h)| h.columns.contains_key(&addr.coord.col))
                .find_map(|(row, _)| w.sheets[&addr.sheet]
                    .cells
                    .get(&pe_core::CellCoord {
                        row: *row,
                        col: addr.coord.col
                    })
                    .map(|cell| cell.value.text()))
                .unwrap_or(col));
            if w.cell(&addr)
                .and_then(|c| w.styles.get(c.style))
                .is_some_and(|s| s.percent_places.is_some())
            {
                percents.push(label);
            }
        }
    }
    out["percents"] = json!(percents);
    Ok(out)
}
// Only exposed through a same-origin loopback write. The payload describes
// a proposed change; deciding never executes arbitrary file paths or commands.
pub(crate) fn create(a: &App, p: &str, c: &Connection, v: &Value) -> Result<Value> {
    let title = b::required(v, "title")?;
    let kind = v["kind"].as_str().unwrap_or("review");
    let payload = v.get("payload").cloned().unwrap_or_else(|| json!({}));
    if !payload.is_object() {
        return Err(bad("审批 payload 须为对象"));
    }
    let requested = v["materialId"]
        .as_str()
        .or(payload["materialId"].as_str())
        .or(payload["workingModel"]["materialId"].as_str());
    let (material, version) = if let Some(hash) = payload["workingModel"]["baseSha256"]
        .as_str()
        .or(payload["baseSha256"].as_str())
    {
        let rows=b::rows(c,"SELECT json_object('id',v.material_id,'version',max(v.version)) FROM material_versions v JOIN web_materials w ON w.id=v.material_id AND w.visible=1 WHERE v.project_id=?1 AND v.blob_sha256=?2 AND (?3 IS NULL OR v.material_id=?3) GROUP BY v.material_id",params![p,hash,requested])?;
        let row = match rows.as_slice() {
            [row] => row,
            [] => return Err(conflict("审批基准文件或哈希不存在")),
            _ => return Err(bad("多个工作簿使用相同内容，请指定 materialId")),
        };
        (
            Some(b::required(row, "id")?.to_owned()),
            row["version"].as_u64().map(|n| n as u32),
        )
    } else {
        (requested.map(str::to_owned), None)
    };
    let label = labels(a, p, material.as_deref(), version, &payload)?;
    if let Some(s) = v["threadId"].as_str() {
        store::session(c, s)?;
    }
    let id = pe_agent::turn_id();
    c.execute("INSERT INTO approvals(id,kind,status,title,summary,thread_id,turn_id,material_id,payload_json,created_at,labels_json) VALUES(?,?,'pending',?,?,?,?,?,?,?,?)",
        params![id,kind,title,v["summary"].as_str().unwrap_or(""),v["threadId"].as_str(),v["turnId"].as_str(),material,payload.to_string(),store::now(c)?,label.to_string()])?;
    get(c, &id)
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
        [] if m == Method::GET => {
            let status = q.get("status").map(|s| match s.as_str() {
                "pending_approval" => "pending",
                "applied" => "approved",
                s => s,
            });
            b::ok(json!(b::rows(
                c,
                &format!("{SELECT} WHERE (?1 IS NULL OR status=?1) ORDER BY rowid DESC"),
                [status]
            )?))
        }
        [id] if m == Method::GET => b::ok(get(c, id)?),
        [] if m == Method::POST => {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = create(a, p, &tx, v)?;
            tx.commit()?;
            b::emit(a, p, "approval.created", "approval", &row);
            Ok((StatusCode::CREATED, row))
        }
        [id, decision @ ("approve" | "reject")] if m == Method::POST => {
            let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let row = get(&tx, id)?;
            let approved = *decision == "approve";
            let status = if approved { "approved" } else { "rejected" };
            let message = if approved {
                "已记录批准意见，文件未写入"
            } else {
                "已拒绝，文件未修改"
            };
            let actor = v["actor"].as_str().unwrap_or("本地用户");
            let reason = v["reason"]
                .as_str()
                .or(v["decisionNote"].as_str())
                .unwrap_or("");
            if row["status"] != "pending" {
                return Err(conflict("审批已处理"));
            }
            let origin = crate::tracking_model::origin(&tx, id)?;
            let execution = if let Some(orig) = origin.as_ref().filter(|_| approved) {
                crate::tracking_model::apply(a, p, &tx, &row, orig)?
            } else {
                json!({"status":if approved{"recorded"}else{"skipped"},"applied":false,"message":message})
            };
            let message = b::required(&execution, "message")?;
            if tx.execute("UPDATE approvals SET status=?,decided_by=?,decision_note=?,execution_json=?,decided_at=? WHERE id=? AND status='pending'",params![status,actor,reason,execution.to_string(),store::now(&tx)?,id])?==0{return Err(conflict("审批已处理"));}
            let note = b::notice(
                &tx,
                row["title"].as_str().unwrap(),
                message,
                "approval",
                "info",
                json!({"approvalId":id,"threadId":row["threadId"],"trackingId":origin.as_ref().map(|o|&o.0),"runId":execution["runId"],"actions":if execution["applied"]==true{vec!["undo"]}else{vec![]}}),
            )?;
            if let Some((_, run, _)) = origin.as_ref().filter(|_| !approved) {
                tx.execute("UPDATE tracking_runs SET result=json_set(result,'$.status','rejected','$.writeback.approval.status','rejected','$.writeback.mode','已拒绝') WHERE id=?",[run])?;
            }
            let updated = get(&tx, id)?;
            tx.commit()?;
            if let Some(orig) = origin {
                if approved {
                    crate::tracking_model::publish(a, p, c, &orig.0)?;
                } else {
                    crate::tracking::emit(a, p, c, &orig.0)?;
                }
            }
            b::emit(a, p, "approval.updated", "approval", &updated);
            b::emit(a, p, "notification.created", "notification", &note);
            b::ok(json!({"ok":true,"approval":updated}))
        }
        _ => Err(not_found()),
    }
}
