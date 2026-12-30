//! Interactive forecast workbooks. The immutable original is version 1.
//! Disclosure-backed actuals remain exclusively in tracking_model.
use crate::{
    bad,
    business::{self, required, Query},
    conflict, materials, not_found, store, tracking_files as files, transport, App,
};
use anyhow::{Context, Result};
use hyper::{body::Incoming, HeaderMap, Method, StatusCode};
use pe_core::{BasisType, CellRef, Decimal};
use pe_excel::Workbook;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

fn db(root: &Path) -> Result<Connection> {
    let c = store::db(root)?;
    c.execute_batch(
        "
        CREATE TABLE IF NOT EXISTS desk_books (
          id TEXT PRIMARY KEY REFERENCES materials(id), filename TEXT NOT NULL,
          scope TEXT NOT NULL, original TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS desk_book_events (
          id TEXT NOT NULL REFERENCES desk_books(id), seq INTEGER NOT NULL,
          event TEXT NOT NULL, PRIMARY KEY(id,seq));",
    )?;
    Ok(c)
}

fn history(db: &Connection, id: &str) -> Result<Value> {
    let snapshot = db.unchecked_transaction()?;
    let c = &*snapshot;
    let mut state = business::one(
        c,
        "SELECT json_object('id',b.id,'name',b.filename,'scope',b.scope,'original',b.original,
         'version',v.version,'sha256',v.blob_sha256)
         FROM desk_books b JOIN materials m ON m.id=b.id
         JOIN material_versions v ON v.material_id=m.id AND v.version=m.latest_version
         WHERE b.id=?",
        [id],
    )?;
    let events = business::rows(
        c,
        "SELECT event FROM desk_book_events WHERE id=? ORDER BY seq",
        [id],
    )?;
    state["events"] = Value::Array(events);
    Ok(state)
}

fn available(c: &Connection) -> Result<Value> {
    Ok(Value::Array(business::rows(
        c,
        "SELECT json_object('id',m.id,'name',coalesce(b.filename,m.name),'scope',b.scope,
         'version',m.latest_version,'original',coalesce(b.original,v.blob_sha256),'saved',json(iif(b.id IS NULL,'false','true')))
         FROM materials m JOIN web_materials w ON w.id=m.id JOIN material_versions v ON v.material_id=m.id AND v.version=m.latest_version LEFT JOIN desk_books b ON b.id=m.id
         WHERE w.visible=1 AND (b.id IS NOT NULL OR (m.kind='xlsx' AND lower(m.name) LIKE '%.xlsx'))
         ORDER BY m.updated_at DESC",
        [],
    )?))
}

fn digest(data: &[u8]) -> Result<String> {
    Ok(pe_store::hash_stream(data, io::sink())?.0)
}

fn open(
    app: &App,
    project: &str,
    root: &Path,
    name: &str,
    scope: &str,
    data: &[u8],
) -> Result<Value> {
    if !transport::name(name)?
        .to_ascii_lowercase()
        .ends_with(".xlsx")
        || scope.len() > 1024
    {
        return Err(bad("请选择有效的 XLSX 原件和标的"));
    }
    let sha = digest(data)?;
    let key = digest(&serde_json::to_vec(&(name, scope, &sha))?)?;
    let id = format!("working:desk-{key}");
    let mut c = db(root)?;
    let exists = |c: &Connection| -> Result<bool> {
        Ok(c.query_row(
            "SELECT EXISTS(SELECT 1 FROM desk_books WHERE id=?)",
            [&id],
            |r| r.get(0),
        )?)
    };
    if !exists(&c)? {
        let book = Workbook::read(io::Cursor::new(data))
            .map_err(|e| bad(&format!("无法解析工作簿 {e}")))?;
        if book.cell_count() > 200_000 {
            return Err(bad("工作簿超过 20 万格"));
        }
        drop(book);
        let _guard = app.writes.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if !exists(&tx)? {
            let rel = format!("exports/desk-books/{key}/{name}");
            files::register(&tx, root, project, &id, &rel, data)?;
            tx.execute(
                "INSERT INTO desk_books VALUES(?,?,?,?)",
                params![id, name, scope, sha],
            )?;
        }
        tx.commit()?;
        files::sync(&c, root)?;
    }
    files::check(root, &files::head(&c, &id)?)?;
    history(&c, &id)
}

fn archived(c: &Connection, root: &Path, id: &str, version: u32) -> Result<PathBuf> {
    let meta = business::one(
        c,
        "SELECT json_object('rel',v.rel_path,'sha',v.blob_sha256)
        FROM material_versions v JOIN desk_books b ON b.id=v.material_id
        WHERE b.id=? AND v.version=?",
        params![id, version],
    )?;
    let path = transport::inside(root, required(&meta, "rel")?)?;
    if files::hash(&path)? != meta["sha"] {
        return Err(conflict("归档摘要不符，请重新核对文件"));
    }
    Ok(path)
}

fn reference(w: &Workbook, raw: &str) -> Result<CellRef> {
    let (sheet, addr) = raw
        .rsplit_once('!')
        .ok_or_else(|| bad("需要明确的工作表和格址"))?;
    let cell = CellRef {
        sheet: sheet.into(),
        coord: addr.parse().map_err(|_| bad("格址无效"))?,
    };
    if !w.sheets.contains_key(sheet) || w.cell(&cell).is_none() || addr != cell.coord.to_string() {
        return Err(bad(&format!("{raw} 单元格不存在或地址格式无效")));
    }
    Ok(cell)
}

fn changes(w: &Workbook, event: &Value) -> Result<BTreeMap<CellRef, Decimal>> {
    let rows = event["changes"]
        .as_array()
        .filter(|r| (1..=512).contains(&r.len()))
        .ok_or_else(|| bad("每批需要 1 至 512 项变更"))?;
    let mut inputs = BTreeMap::new();
    for row in rows {
        let key = required(row, "ref")?;
        let cell = reference(w, key)?;
        let fact = w.fact(&cell).context("无法读取输入格")?;
        let before = row["before"].as_f64().ok_or_else(|| bad("旧值无效"))?;
        let after = row["after"]
            .as_number()
            .ok_or_else(|| bad("需要数值输入"))?
            .to_string();
        let n: Decimal = after
            .parse()
            .or_else(|_| Decimal::from_scientific(&after))
            .map_err(|_| bad("输入精度或范围超限"))?;
        let period_locked = matches!(fact.basis_type, BasisType::Actual)
            || (fact.period.is_some()
                && !matches!(fact.basis_type, BasisType::Forecast | BasisType::Assumption));
        if period_locked
            || fact.formula.is_some()
            || !matches!(fact.raw_value, pe_excel::Value::Number(_))
        {
            return Err(bad(&format!("{key} 实际期、公式和非数值格受保护")));
        }
        if fact.raw_value.text().parse::<f64>().ok() != Some(before)
            || row["after"].as_f64() == Some(before)
        {
            return Err(conflict(&format!(
                "{key} 的原值不符或没有变更，请重新打开工作簿"
            )));
        }
        if row.get("unit").is_some_and(|value| !value.is_string()) {
            return Err(bad("变更单位无效"));
        }
        required(row, "label")?;
        let sources = row["sources"]
            .as_array()
            .filter(|v| !v.is_empty())
            .ok_or_else(|| bad("缺少变更依据"))?;
        for source in sources {
            if !matches!(required(source, "kind")?, "fact" | "assumption") {
                return Err(bad("未知依据类型"));
            }
            for field in ["label", "location", "excerpt"] {
                required(source, field)?;
            }
        }
        if inputs.insert(key, (cell, n)).is_some() {
            return Err(bad("变更地址重复"));
        }
    }
    let mut edits = BTreeMap::new();
    let selected = event["accepted"]
        .as_array()
        .ok_or_else(|| bad("缺少逐项审批结果"))?;
    for item in selected {
        let key = item.as_str().ok_or_else(|| bad("无效的审批项"))?;
        let (cell, n) = inputs
            .remove(key)
            .ok_or_else(|| bad("审批项重复或不在本批中"))?;
        edits.insert(cell, n);
    }
    Ok(edits)
}

// Preserve the original JSON order for the browser's packet deduplication.
// Its extracted figures are references for forecasts, never new verified actuals.
fn filings(c: &Connection) -> Result<Option<String>> {
    Ok(c.query_row(
        "SELECT value FROM web_settings WHERE key='desk.filings'",
        [],
        |r| r.get(0),
    )
    .optional()?)
}
fn sync_filings(root: &Path, request: Option<Value>) -> Result<Value> {
    let mut db = store::db(root)?;
    let Some(body) = request else {
        let data = filings(&db)?;
        return Ok(
            json!({"raw":data, "revision":digest(data.as_deref().unwrap_or_default().as_bytes())?}),
        );
    };
    let raw = required(&body, "raw")?;
    let state: Value = serde_json::from_str(raw).map_err(|_| bad("公告记录格式无效"))?;
    if !state["rows"].is_array()
        || !state["alerts"].is_array()
        || !state["threshold"]
            .as_f64()
            .is_some_and(|n| n > 0.0 && n <= 100.0)
    {
        return Err(bad("请检查公告资料和预警阈值"));
    }
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let old = filings(&tx)?.unwrap_or_default();
    if body["revision"] != digest(old.as_bytes())? {
        return Err(conflict("其他窗口已更新公告记录，请刷新后重试"));
    }
    tx.execute(
        "INSERT OR REPLACE INTO web_settings VALUES('desk.filings',?)",
        [raw],
    )?;
    tx.commit()?;
    Ok(json!({"revision":digest(raw.as_bytes())?}))
}

fn check_notice(c: &Connection, root: &Path, id: &str, event: &Value) -> Result<()> {
    let Some(selected) = event["accepted"].as_array().filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let cited = event["changes"]
        .as_array()
        .context("缺少变更")?
        .iter()
        .filter(|row| selected.contains(&row["ref"]))
        .flat_map(|row| {
            row["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| s["kind"] == "fact")
                .map(move |s| (row, s))
        })
        .collect::<Vec<_>>();
    if cited.is_empty() && event["noticeId"].is_null() {
        return Ok(());
    }
    let stale = || conflict("绑定的公告或原件已变化，请重新核对公告再送审");
    let state: Value = serde_json::from_str(&filings(c)?.ok_or_else(stale)?)?;
    let record = state["rows"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["id"] == event["noticeId"]))
        .ok_or_else(stale)?;
    let scope = ["name", "code", "period"]
        .into_iter()
        .filter_map(|k| record[k].as_str().filter(|s| !s.is_empty()))
        .collect::<Vec<_>>()
        .join(" · ");
    let bound: String = c.query_row("SELECT scope FROM desk_books WHERE id=?", [id], |r| {
        r.get(0)
    })?;
    if bound != scope
        || record["demo"] != false
        || !record["error"].is_null()
        || record["triggered"] != true
        || !record["conflicts"].as_array().is_some_and(Vec::is_empty)
    {
        return Err(stale());
    }
    let mut checked = std::collections::BTreeSet::new();
    for (row, source) in cited {
        if !record["notice"]["facts"].as_array().is_some_and(|facts| {
            facts
                .iter()
                .any(|f| f["source"] == *source && f["value"] == row["after"])
        }) {
            return Err(stale());
        }
        let hash = required(&source["original"], "id")?;
        if checked.insert(hash) {
            let rel:String=c.query_row("SELECT v.rel_path FROM material_versions v JOIN web_materials w ON w.id=v.material_id
                JOIN materials m ON m.id=w.id WHERE w.visible=1 AND v.blob_sha256=? AND m.kind NOT IN ('tracking','report')
                AND v.version=m.latest_version LIMIT 1", [hash],|r| r.get(0)).optional()?.ok_or_else(stale)?;
            let path = transport::inside(root, &rel).map_err(|_| stale())?;
            if files::hash(&path)? != hash {
                return Err(stale());
            }
        }
    }
    Ok(())
}
fn verify_base(c: &Connection, id: &str, body: &Value) -> Result<Value> {
    let h = files::head(c, id)?;
    let count: u64 = c.query_row(
        "SELECT count(*) FROM desk_book_events WHERE id=?",
        [id],
        |r| r.get(0),
    )?;
    if h["sha256"] != body["baseSha256"]
        || h["version"] != body["baseVersion"]
        || body["seq"] != count
    {
        return Err(conflict("工作簿或审批记录已更新，请重新打开工作簿再复核"));
    }
    Ok(h)
}

fn decide(app: &App, project: &str, root: &Path, id: &str, body: &Value) -> Result<Value> {
    let mut c = db(root)?;
    let exists: bool = c.query_row(
        "SELECT EXISTS(SELECT 1 FROM desk_books WHERE id=?)",
        [id],
        |r| r.get(0),
    )?;
    if !exists {
        return Err(not_found());
    }
    let h = verify_base(&c, id, body)?;
    let path = files::check(root, &h)?;
    let mut event = body["event"].clone();
    if !event.is_object() {
        return Err(bad("缺少审批事件"));
    }
    let goal = required(&event, "goal")?.to_owned();
    let temp = tempfile::NamedTempFile::new()?;
    let mut target = None;
    // Recalculate outside the write transaction, then compare the head again before publication.
    let next = if let Some(restore) = event.get("restore") {
        let index = restore
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| bad("无效的历史版本"))?;
        if index >= h["version"].as_u64().unwrap().saturating_sub(1) as u32
            || event.get("changes").is_some()
            || event.get("accepted").is_some()
        {
            return Err(bad("只能恢复历史版本，不能夹带新变更"));
        }
        Some(archived(&c, root, id, index + 1)?)
    } else {
        let w = Workbook::open(&path)?;
        let edits = changes(&w, &event)?;
        if edits.is_empty() {
            None
        } else {
            let output = reference(&w, &goal)?;
            if w.cell(&output).is_none_or(|x| x.formula.is_none()) {
                return Err(bad("重算目标必须是公式"));
            }
            drop(w);
            let verified = pe_excel::write_verified_inputs(
                &path,
                temp.path(),
                &edits,
                std::slice::from_ref(&output),
            )
            .map_err(|e| conflict(&format!("重算或重开校验未通过 {e}")))?;
            let result = verified.get(&output).context("未取得重算输出")?;
            let actual = result.to_string().parse::<f64>()?;
            let expected = body["expectedTarget"]
                .as_f64()
                .ok_or_else(|| bad("缺少审批预览的重算值"))?;
            if (actual - expected).abs() > 1e-10 * actual.abs().max(1.0) {
                return Err(conflict(
                    "服务端重算与审批预览不一致，未保存。请核对公式和数据口径",
                ));
            }
            target = Some(result.normalize().to_string());
            Some(temp.path().to_owned())
        }
    };
    {
        let _guard = app.writes.lock().unwrap();
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let h = verify_base(&tx, id, body)?;
        files::check(root, &h)?;
        check_notice(&tx, root, id, &event)?;
        let saved = if let Some(next) = next {
            files::register(
                &tx,
                root,
                project,
                id,
                required(&h, "rel")?,
                fs::File::open(next)?,
            )?
        } else {
            h.clone()
        };
        let seq = body["seq"].as_u64().context("缺少审批序号")? + 1;
        event["date"] = json!(store::now(&tx)?);
        event["receipt"] = json!({
            "materialId":id, "baseSha256":h["sha256"], "version":saved["version"],
            "sha256":saved["sha256"], "target":target, "basis":"forecast"
        });
        tx.execute(
            "INSERT INTO desk_book_events VALUES(?,?,?)",
            params![id, seq, event.to_string()],
        )?;
        tx.commit()?;
        files::sync(&c, root)?;
    }
    let record = materials::record(root, project, id)?;
    business::emit(app, project, "material.updated", "material", &record);
    history(&c, id)
}

pub async fn route(
    app: &App,
    project: &str,
    root: &Path,
    tail: &[&str],
    method: &Method,
    q: &Query,
    body: Incoming,
) -> Result<transport::Reply> {
    let app = app.clone();
    let root = root.to_owned();
    let project = project.to_owned();
    let response = match (method, tail) {
        (&Method::GET, []) => tokio::task::spawn_blocking(move || available(&db(&root)?)).await??,
        (&Method::GET, ["filings"]) => {
            tokio::task::spawn_blocking(move || sync_filings(&root, None)).await??
        }
        (&Method::POST, ["filings"]) => {
            let data = transport::bytes(body, 16 * 1024 * 1024).await?;
            tokio::task::spawn_blocking(move || {
                let request =
                    serde_json::from_slice(&data).map_err(|_| bad("公告记录须为 JSON"))?;
                sync_filings(&root, Some(request))
            })
            .await??
        }
        (&Method::POST, ["open"]) => {
            let data = transport::bytes(body, 10 * 1024 * 1024).await?;
            let name = q.get("name").ok_or_else(|| bad("缺少文件名"))?.clone();
            let scope = q.get("scope").cloned().unwrap_or_default();
            tokio::task::spawn_blocking(move || open(&app, &project, &root, &name, &scope, &data))
                .await??
        }
        (&Method::POST, [id, "decisions"]) => {
            let id = id.to_string();
            let v = transport::payload(body).await?;
            tokio::task::spawn_blocking(move || decide(&app, &project, &root, &id, &v)).await??
        }
        (&Method::GET, [id, version]) => {
            let id = id.to_string();
            let version = version.parse().map_err(|_| bad("版本号无效"))?;
            let (path, name) = tokio::task::spawn_blocking(move || -> Result<_> {
                let c = db(&root)?;
                let name: String = c
                    .query_row("SELECT filename FROM desk_books WHERE id=?", [&id], |r| {
                        r.get(0)
                    })
                    .optional()?
                    .ok_or_else(not_found)?;
                Ok((archived(&c, &root, &id, version)?, name))
            })
            .await??;
            let download = if version > 1 {
                let stem = Path::new(&name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("模型");
                format!("{stem}-工作副本-v1.{}.xlsx", version - 1)
            } else {
                name
            };
            return transport::file(&path, Path::new(&download), &HeaderMap::new(), true).await;
        }
        _ => return Err(not_found()),
    };
    Ok(transport::json_response(StatusCode::OK, response))
}
