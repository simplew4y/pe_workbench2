use crate::{
    approvals, bad, business as b, conflict, materials, not_found, store,
    tracking::{self, arr, base, s},
    tracking_disclosure as disclosure, tracking_files as files, transport, App,
};
use anyhow::{Context, Result};
use hyper::Method;
use pe_core::{CellRef, Decimal};
use pe_excel::{Value as CellValue, Workbook};
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};
pub fn save_state(
    c: &Connection,
    root: &Path,
    p: &str,
    id: &str,
    rel: &str,
    st: &Value,
) -> Result<Value> {
    files::register(
        c,
        root,
        p,
        &format!("state:{id}"),
        rel,
        serde_json::to_vec_pretty(st)?.as_slice(),
    )
}
fn address(row: &Value) -> Result<CellRef> {
    Ok(CellRef {
        sheet: b::required(row, "sheet")?.into(),
        coord: b::required(row, "cell")?
            .parse()
            .map_err(|_| bad("无效 A1 地址"))?,
    })
}
fn validate(w: &Workbook, body: &Value) -> Result<(Vec<Value>, Vec<Value>)> {
    let mut sets = vec![];
    for key in ["bindings", "outputs"] {
        let mut rows = vec![];
        let mut seen = BTreeSet::new();
        let input = body
            .get(key)
            .map(|v| v.as_array().ok_or_else(|| bad("单元格映射须为数组")))
            .transpose()?;
        for row in input.into_iter().flatten() {
            let r = address(row)?;
            let cell = w
                .sheets
                .get(&r.sheet)
                .and_then(|sh| sh.cells.get(&r.coord))
                .ok_or_else(|| bad(&format!("{r} 单元格不存在")))?;
            if !seen.insert(r.clone()) {
                return Err(bad("重复的单元格"));
            }
            let mut out = json!({"sheet":r.sheet,"cell":r.coord.to_string()});
            if key == "bindings" {
                if cell.formula.is_some()
                    || !matches!(cell.value, CellValue::Blank | CellValue::Number(_))
                {
                    return Err(bad(&format!("{r} 是公式或非数值输入")));
                }
                out["metric"] = json!(b::required(row, "metric")?);
                out["verified"] = json!(row["verified"] == true);
                out["kind"] = json!("input");
                let cell_fact = w.fact(&r).context("单元格缺少元数据")?;
                out["entity"] = json!(cell_fact.entity);
                let supplied_currency =
                    pe_core::Currency::parse(&format!("{} {}", s(row, "currency"), s(row, "unit")));
                if cell_fact.currency != pe_core::Currency::Unknown
                    && supplied_currency != pe_core::Currency::Unknown
                    && supplied_currency != cell_fact.currency
                {
                    return Err(bad("输入币种与工作簿不一致"));
                }
                let supplied = pe_core::Unit::parse(s(row, "unit"));
                if supplied != pe_core::Unit::Unknown
                    && cell_fact.unit != pe_core::Unit::Unknown
                    && supplied != cell_fact.unit
                    && supplied != cell_fact.display_unit
                {
                    return Err(bad("输入单位与工作簿不一致"));
                }
                if let Some(period) = &cell_fact.period {
                    if !s(row, "period").is_empty()
                        && pe_core::Period::parse(s(row, "period")) != *period
                    {
                        return Err(bad("输入期间与工作簿不一致"));
                    }
                }
                for k in ["note", "unit", "period"] {
                    out[k] = json!(s(row, k));
                }
                if cell_fact.unit != pe_core::Unit::Unknown {
                    out["unit"] = json!(disclosure::unit_name(cell_fact.unit));
                }
                if let Some(period) = &cell_fact.period {
                    out["period"] = json!(disclosure::period_name(period));
                }
                let basis = pe_core::Period::with_basis(s(row, "period")).1;
                out["basis_type"] = json!(if cell_fact.basis_type == pe_core::BasisType::Unknown {
                    basis
                } else {
                    cell_fact.basis_type
                });
                out["currency"] = json!(disclosure::currency_code(
                    if cell_fact.currency == pe_core::Currency::Unknown {
                        supplied_currency
                    } else {
                        cell_fact.currency
                    }
                ));
            } else {
                out["label"] = json!(b::required(row, "label")?);
            }
            rows.push(out);
        }
        sets.push(rows);
    }
    let outputs = sets.pop().unwrap();
    let bindings = sets.pop().unwrap();
    if body["writeEnabled"] == true
        && (!bindings.iter().any(|b| b["verified"] == true) || outputs.is_empty())
    {
        return Err(bad("启用写回前请确认输入和校验输出"));
    }
    Ok((bindings, outputs))
}
fn model_event(a: &App, p: &str, c: &Connection, id: &str) -> Result<()> {
    let root = a.project(p)?;
    b::emit(
        a,
        p,
        "material.updated",
        "material",
        &materials::record(&root, p, &format!("working:{id}"))?,
    );
    tracking::emit(a, p, c, id)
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
    let root = a.project(p)?;
    let (mut st, sha) = tracking::state_with_hash(&root, &t)?;
    let wid = format!("working:{id}");
    let statepath = s(&t, "statePath");
    let prepared: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM tracking_files WHERE id=?)",
        [&wid],
        |r| r.get(0),
    )?;
    if tail.is_empty() && m == Method::GET {
        let version: Option<u32> = c.query_row(
            "SELECT max(version) FROM material_versions WHERE material_id=? AND blob_sha256=?",
            params![format!("state:{id}"), sha],
            |r| r.get(0),
        )?;
        let mut visible = st
            .get("model")
            .cloned()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        if !prepared {
            visible.as_object_mut().unwrap().remove("working_file");
            visible["write_enabled"] = json!(false);
        }
        let summary = json!({"sha256":sha,"version":version,"subject":st["subject"],"theses":arr(&st,"theses").len(),"falsifiers":arr(&st,"falsifiers").len()});
        return b::ok(
            json!({"trackingId":id,"statePath":statepath,"stateSummary":summary,"model":visible,"available":prepared}),
        );
    }
    if m != Method::POST {
        return Err(not_found());
    }
    if !matches!(tail, ["disclosure"]) && t["running"] == true {
        return Err(conflict("请等待本轮完成后修改模型设置"));
    }
    match tail {
        ["prepare"] => {
            if !prepared {
                let source = if s(&t, "targetName").to_lowercase().ends_with(".xlsx") {
                    s(&t, "targetId")
                } else {
                    v["sourceFile"]
                        .as_str()
                        .or(st["subject"]["model_file"].as_str())
                        .ok_or_else(|| bad("请选择项目内源 .xlsx"))?
                };
                let source = materials::bound(&root, p, source)?;
                let (name, path, version) = materials::blob(&root, p, &source, None)?;
                if !name.to_lowercase().ends_with(".xlsx") {
                    return Err(bad("需要项目内源 .xlsx"));
                }
                Workbook::open(&path).map_err(|e| bad(&e.to_string()))?;
                let rel = format!("exports/model-updates/{id}/model.xlsx");
                let tx = c.transaction()?;
                files::register(&tx, &root, p, &wid, &rel, fs::File::open(path)?)?;
                st["model"] = json!({"working_file":rel,"material_id":wid,"source_file":source,"source_version":version,"write_enabled":false,"bindings":[],"outputs":[]});
                save_state(&tx, &root, p, id, statepath, &st)?;
                tx.commit()?;
                files::sync(c, &root)?;
                model_event(a, p, c, id)?;
            } else {
                files::check(&root, &files::head(c, &wid)?)?;
            }
            b::ok(
                json!({"trackingId":id,"statePath":statepath,"model":st["model"],"material":materials::record(&root,p,&wid)?}),
            )
        }
        ["disclosure"] => {
            let inv = disclosure::inventory(a, p, &t, &st, v["disclosureFile"].as_str())?;
            let actual = disclosure::mapping(&inv, arr(&st["model"], "bindings"), None)?;
            b::ok(
                json!({"inventory":inv,"actuals":actual,"candidates":disclosure::candidates(&inv,arr(&st["model"],"bindings")),"issues":inv["issues"]}),
            )
        }
        ["bindings"] => {
            if !prepared {
                return Err(conflict("请先准备工作模型"));
            }
            let w = Workbook::open(files::check(&root, &files::head(c, &wid)?)?)?;
            let (bindings, outputs) = validate(&w, v)?;
            let mut config = st["model"].clone();
            if let Some(file) = v["disclosureFile"].as_str() {
                let inv = disclosure::inventory(a, p, &t, &st, Some(file))?;
                if inv["sha256"] != v["disclosureSha256"]
                    || v.get("disclosureVersion")
                        .is_some_and(|v| *v != inv["version"])
                    || !arr(&inv, "issues").is_empty()
                {
                    return Err(conflict("公告无法确认或已变化，请重新查看映射"));
                }
                let actual = disclosure::mapping(&inv, &bindings, v.get("actuals"))?;
                if actual.is_empty() {
                    return Err(conflict("没有可确认的映射"));
                }
                config["actuals"] = json!(actual);
                config["disclosure_file"] = inv["source"].clone();
                config["disclosure_sha256"] = inv["sha256"].clone();
                config["disclosure_version"] = inv["version"].clone();
            } else if v.get("actuals").is_some() {
                return Err(bad("变更披露映射需要同时确认公告及其版本"));
            } else if config["bindings"] != json!(bindings) {
                for key in [
                    "actuals",
                    "disclosure_file",
                    "disclosure_sha256",
                    "disclosure_version",
                ] {
                    config
                        .as_object_mut()
                        .context("工作模型配置无效")?
                        .remove(key);
                }
            }
            config["bindings"] = json!(bindings);
            config["outputs"] = json!(outputs);
            config["write_enabled"] = json!(v["writeEnabled"] == true);
            st["model"] = config.clone();
            let tx = c.transaction()?;
            save_state(&tx, &root, p, id, statepath, &st)?;
            tx.commit()?;
            files::sync(c, &root)?;
            tracking::emit(a, p, c, id)?;
            b::ok(json!({"trackingId":id,"model":config}))
        }
        _ => Err(not_found()),
    }
}
fn verified_actuals(a: &App, p: &str, t: &Value, st: &Value) -> Result<Vec<Value>> {
    let cfg = &st["model"];
    if cfg["write_enabled"] != true || arr(cfg, "actuals").is_empty() {
        return Ok(vec![]);
    }
    let inv = disclosure::inventory(a, p, t, st, Some(b::required(cfg, "disclosure_file")?))?;
    if inv["sha256"] != cfg["disclosure_sha256"] || inv["version"] != cfg["disclosure_version"] {
        return Err(conflict("公告版本已变化"));
    }
    disclosure::mapping(&inv, arr(cfg, "bindings"), cfg.get("actuals"))
}
pub fn propose(
    a: &App,
    p: &str,
    c: &Connection,
    t: &Value,
    snap: &Value,
    res: &Value,
) -> Result<Option<Value>> {
    let id = s(t, "id");
    let st = &snap["state"];
    let rows = verified_actuals(a, p, t, st)?;
    if rows.is_empty() {
        return Ok(None);
    }
    let root = a.project(p)?;
    let head = files::head(c, &format!("working:{id}"))?;
    let pinned = arr(snap, "refs")
        .iter()
        .find(|r| r["materialId"] == head["id"])
        .context("缺少工作模型快照")?;
    if head["sha256"] != pinned["sha256"] || head["version"] != pinned["materialVersion"] {
        return Err(conflict("运行期间工作模型已变化"));
    }
    let w = Workbook::open(files::check(&root, &head)?)?;
    let mut changes = vec![];
    let mut edits = vec![];
    for f in &rows {
        let r = address(f)?;
        let cell = w.cell(&r).ok_or_else(|| conflict("模型输入已变化"))?;
        let n: Decimal = b::required(f, "value")?.parse()?;
        if cell.value.decimal() == Some(n) {
            continue;
        }
        edits.push(json!({"sheet":r.sheet,"cell":r.coord.to_string(),"value":n.to_string(),"factId":f["id"]}));
        changes.push(json!({
            "ref": r.to_string(),
            "where": r.to_string(),
            "bindingVerified": f["bindingVerified"],
            "from": cell.value.decimal().map(|n|n.to_string()),
            "to": n.to_string(),
            "source": format!("{}#{}",s(f,"source"),s(f,"locator"))
        }));
    }
    if edits.is_empty() {
        return Ok(None);
    }
    let payload = json!({
        "trackingId": id,
        "runId": res["runId"],
        "materialId": head["id"],
        "baseSha256": head["sha256"],
        "baseVersion": head["version"],
        "validation": {"engine":"pe-excel","writeEnabled":true,"allBindingsVerified":true,"allTargetsAreLiteralInputs":true},
        "projectId": p,
        "outputsToVerify": st["model"]["outputs"],
        "workingModel": {"path":head["rel"],"baseVersion":head["version"],"file":head["rel"],"materialId":head["id"],"baseSha256":head["sha256"]},
        "changes": changes,
        "edits": edits,
        "actuals": rows,
        "outputs": st["model"]["outputs"]
    });
    let row = approvals::create(
        a,
        p,
        c,
        &json!({"title":"确认已披露实绩并写入工作模型","kind":"model_change","payload":payload,"threadId":t["sessionId"],"turnId":res["turnId"]}),
    )?;
    c.execute(
        "INSERT INTO tracking_proposals VALUES(?,?,?)",
        params![
            s(&row, "id"),
            s(res, "runId"),
            snap["refs"][1]["sha256"].as_str()
        ],
    )?;
    Ok(Some(row))
}
pub fn origin(c: &Connection, approval: &str) -> Result<Option<(String, String, String)>> {
    Ok(c.query_row("SELECT r.tracking_id,r.id,p.state_hash FROM tracking_proposals p JOIN tracking_runs r ON p.run_id=r.id WHERE p.approval_id=?",[approval],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).optional()?)
}
pub fn apply(
    a: &App,
    p: &str,
    c: &Connection,
    row: &Value,
    orig: &(String, String, String),
) -> Result<Value> {
    let (id, run, state_hash) = orig;
    let t = base(c, id)?;
    let root = a.project(p)?;
    let statepath = s(&t, "statePath");
    let mut st = tracking::state(&root, &t)?;
    let sh = files::head(c, &format!("state:{id}"))?;
    files::check(&root, &sh)?;
    if files::hash(&transport::inside(&root, statepath)?)? != *state_hash {
        return Err(conflict("分析状态或已确认的映射已变化"));
    }
    let pay = &row["payload"];
    let wid = format!("working:{id}");
    let h = files::head(c, &wid)?;
    if h["sha256"] != pay["baseSha256"] || h["version"] != pay["baseVersion"] {
        return Err(conflict("工作模型基线版本或 SHA-256 已变化"));
    }
    let blob = files::check(&root, &h)?;
    let actual = verified_actuals(a, p, &t, &st)?;
    let mut edits = BTreeMap::new();
    for edit in arr(pay, "edits") {
        let r = address(edit)?;
        let f = actual
            .iter()
            .find(|f| {
                f["sheet"] == edit["sheet"]
                    && f["cell"] == edit["cell"]
                    && f["factId"] == edit["factId"]
                    && f["value"] == edit["value"]
            })
            .ok_or_else(|| conflict("提案与当前已确认映射不一致"))?;
        if edits
            .insert(r, b::required(f, "value")?.parse::<Decimal>()?)
            .is_some()
        {
            return Err(conflict("重复的输入单元格"));
        }
    }
    let output = arr(&st["model"], "outputs")
        .iter()
        .map(address)
        .collect::<Result<Vec<_>>>()?;
    let tmp = tempfile::NamedTempFile::new_in(files::parent(&root, s(&h, "rel"))?)?;
    let verified = pe_excel::write_verified_inputs(&blob, tmp.path(), &edits, &output)
        .map_err(|e| conflict(&e.to_string()))?;
    files::check(&root, &h)?;
    files::check(&root, &sh)?;
    let new = files::register(c, &root, p, &wid, s(&h, "rel"), fs::File::open(tmp.path())?)?;
    let outputs = arr(&st["model"], "outputs")
        .iter()
        .map(|o| {
            let mut v = o.clone();
            v["value"] = json!(verified
                .get(&address(o)?)
                .context("校验输出缺失")?
                .normalize()
                .to_string());
            Ok(v)
        })
        .collect::<Result<Vec<_>>>()?;
    let at = store::now(c)?;
    st["model"]["last_applied"] = json!({"at":at,"runId":run,"version":new["version"]});
    let new_state = save_state(c, &root, p, id, statepath, &st)?;
    for (before, after) in [(&h, &new), (&sh, &new_state)] {
        c.execute("INSERT INTO tracking_run_changes(run_id,material_id,before_version,after_version) VALUES(?,?,?,?)",params![run,before["id"].as_str(),before["version"].as_i64(),after["version"].as_i64()])?;
    }
    let writeback = json!({
        "mode": "已审批写回",
        "note": "校验输出已重算",
        "version": new["version"],
        "model": {"materialId":wid,"file":new["rel"],"version":new["version"],"outputs":outputs},
        "applied": true,
        "beforeVersion": h["version"],
        "afterVersion": new["version"],
        "outputs": outputs,
        "changes": pay["changes"],
        "approval": {"id":row["id"],"status":"applied"}
    });
    c.execute("UPDATE tracking_runs SET result=json_set(result,'$.status','updated','$.writeback',json(?)) WHERE id=?",params![writeback.to_string(),run])?;
    Ok(json!({
        "status": "applied",
        "applied": true,
        "message": "已写入工作模型并通过全量公式重算校验",
        "trackingId": id,
        "runId": run,
        "materialId": wid,
        "version": new["version"],
        "sha256": new["sha256"],
        "outputs": outputs
    }))
}
pub fn publish(a: &App, p: &str, c: &Connection, id: &str) -> Result<()> {
    let root = a.project(p)?;
    files::sync(c, &root)?;
    b::emit(
        a,
        p,
        "material.updated",
        "material",
        &materials::record(&root, p, &format!("state:{id}"))?,
    );
    model_event(a, p, c, id)
}
pub fn undo(a: &App, p: &str, c: &mut Connection, run: &str) -> Result<b::Response> {
    let root = a.project(p)?;
    let tx = c.transaction()?;
    let changes=b::rows(&tx,"SELECT json_object('materialId',g.material_id,'before',g.before_version,'after',g.after_version,'tracking',r.tracking_id,'original',v.rel_path,'sha256',v.blob_sha256) FROM tracking_run_changes g JOIN tracking_runs r ON r.id=g.run_id JOIN material_versions v ON v.material_id=g.material_id AND v.version=g.before_version WHERE g.run_id=? AND r.undone_at IS NULL AND g.restored_version IS NULL",[run])?;
    if changes.is_empty() {
        return Err(conflict("这次运行没有可撤销的文件变更"));
    }
    let id = s(&changes[0], "tracking");
    let mut heads = vec![];
    for g in &changes {
        let h = files::head(&tx, s(g, "materialId"))?;
        files::check(&root, &h)?;
        if h["version"] != g["after"] {
            return Err(conflict("文件已有后续版本，无法撤销"));
        }
        let blob = transport::inside(&root, s(g, "original"))?;
        if files::hash(&blob)? != g["sha256"] {
            return Err(conflict("历史版本哈希校验失败"));
        }
        heads.push((h, blob));
    }
    let mut reverted = vec![];
    for (g, (h, blob)) in changes.iter().zip(heads) {
        let mid = s(g, "materialId");
        let restored = files::register(&tx, &root, p, mid, s(&h, "rel"), fs::File::open(blob)?)?;
        if restored["sha256"] != g["sha256"] {
            return Err(conflict("恢复版本哈希不一致"));
        }
        tx.execute(
            "INSERT INTO material_restores VALUES(?,?,?)",
            params![mid, restored["version"].as_i64(), g["before"].as_i64()],
        )?;
        tx.execute(
            "UPDATE tracking_run_changes SET restored_version=? WHERE run_id=? AND material_id=?",
            params![restored["version"].as_i64(), run, mid],
        )?;
        reverted.push(json!({"materialId":mid,"fromVersion":h["version"],"restoredFrom":g["before"],"version":restored["version"],"sha256":restored["sha256"]}));
    }
    tx.execute(
        "UPDATE tracking_runs SET undone_at=? WHERE id=?",
        params![store::now(&tx)?, run],
    )?;
    tx.execute("UPDATE notifications SET meta_json=json_set(meta_json,'$.actions',json('[]')) WHERE tracking_id=? AND json_extract(meta_json,'$.runId')=?",params![id,run])?;
    let note = b::notice(
        &tx,
        "已撤销本次模型更新",
        "原始内容已恢复，新版本保留完整历史",
        "undo",
        "info",
        json!({"trackingId":id,"runId":run}),
    )?;
    tx.commit()?;
    publish(a, p, c, id)?;
    b::emit(a, p, "notification.created", "notification", &note);
    b::ok(json!({"ok":true,"reverted":reverted,"notification":note}))
}
