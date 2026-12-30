use crate::{bad, not_found, store, transport, App};
use anyhow::{Context, Result};
use hyper::{body::Incoming, HeaderMap, StatusCode};
use pe_core::{CellCoord, MaterialId, ProjectId};
use pe_excel::{Value as Excel, Workbook};
use pe_store::Store;
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::Write,
    path::{Path, PathBuf},
};
type Query = BTreeMap<String, String>;
fn inline_material(name: &str) -> bool {
    matches!(
        ext(name).as_str(),
        "txt"
            | "md"
            | "pdf"
            | "xlsx"
            | "xlsm"
            | "mp3"
            | "wav"
            | "m4a"
            | "ogg"
            | "flac"
            | "webm"
            | "mp4"
    )
}
fn area(root: &Path, dir: &str) -> Result<PathBuf> {
    let p = root.join(dir);
    if p.canonicalize()? != p {
        return Err(bad("项目目录不能是外部链接"));
    }
    Ok(p)
}
fn approved_export(c: &rusqlite::Connection, name: &str) -> Result<bool> {
    Ok(c.query_row("SELECT EXISTS(SELECT 1 FROM approvals WHERE kind='workbook_copy' AND status='approved' AND json_extract(execution_json,'$.applied')=1 AND json_extract(execution_json,'$.target')=?)",[name],|r|r.get(0))?)
}
fn output(root: &Path, id: &str) -> Result<(String, PathBuf)> {
    let rel = id.strip_prefix("report:").ok_or_else(not_found)?;
    let rel = String::from_utf8(decode_hex(rel)?).map_err(|_| bad("报告标识无效"))?;
    if !rel.ends_with(".md")
        && !(rel.ends_with(".xlsx") && approved_export(&store::db(root)?, &rel)?)
    {
        return Err(not_found());
    }
    Ok((
        rel.clone(),
        transport::inside(&area(root, "exports")?, &rel)?,
    ))
}
fn decode_hex(id: &str) -> Result<Vec<u8>> {
    if !id.is_ascii() || !id.len().is_multiple_of(2) {
        return Err(bad("报告标识无效"));
    }
    (0..id.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&id[i..i + 2], 16).map_err(|_| bad("报告标识无效")))
        .collect()
}
fn output_id(rel: &str) -> String {
    use std::fmt::Write;
    let mut s = "report:".to_string();
    for b in rel.bytes() {
        write!(&mut s, "{b:02x}").unwrap();
    }
    s
}
fn date(ts: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(ts).to_rfc3339()
}
fn ext(s: &str) -> String {
    Path::new(s)
        .extension()
        .and_then(|x| x.to_str())
        .unwrap_or("")
        .to_lowercase()
}
pub fn record(root: &Path, project: &str, id: &str) -> Result<Value> {
    use chrono::{DateTime, NaiveDateTime, TimeDelta, Utc};
    let mut record = material(root, project, id)?;
    let stamp = record["updatedAt"].as_str().context("材料更新时间缺失")?;
    let time = DateTime::parse_from_rfc3339(stamp)
        .map(|d| d.to_utc())
        .or_else(|_| {
            NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S").map(|d| d.and_utc())
        })?;
    let local = time + TimeDelta::hours(8);
    let today =
        (DateTime::<Utc>::from(std::time::SystemTime::now()) + TimeDelta::hours(8)).date_naive();
    record["day"] = json!(match (today - local.date_naive()).num_days() {
        0 => "今天",
        1 => "昨天",
        _ => "更早",
    });
    record["time"] = json!(local.format("%Y-%m-%d %H:%M").to_string());
    record["path"] = record["relPath"].clone();
    Ok(record)
}
fn material(root: &Path, project: &str, id: &str) -> Result<Value> {
    let c = store::db(root)?;
    let report = id.starts_with("report:");
    let (name, rel, kind, source) = if crate::tracking_files::is_controlled(id) {
        let file = crate::tracking_files::head(&c, id)?;
        (
            crate::business::required(&file, "name")?.to_owned(),
            crate::business::required(&file, "rel")?.to_owned(),
            "output",
            "agent",
        )
    } else if report {
        let (rel, path) = output(root, id)?;
        let md = path.metadata()?;
        let name = path
            .file_name()
            .context("报告缺少文件名")?
            .to_string_lossy()
            .into_owned();
        let registered = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM materials WHERE project_id=? AND id=?)",
            params![project, id],
            |r| r.get::<_, bool>(0),
        )?;
        let rel = format!("exports/{rel}");
        if !registered {
            let at = date(md.modified()?);
            return Ok(
                json!({"id":id,"name":name,"relPath":rel,"kind":"output","status":"ready","source":"agent","version":1,"size":md.len(),"updatedAt":at,"versions":[{"v":1,"version":1,"size":md.len(),"at":at,"source":"agent","by":"研究助手","note":"报告交付","preview":{"type":"text","text":""}}],"rustPreview":true}),
            );
        }
        (name, rel, "output", "agent")
    } else {
        transport::name(id)?;
        (id.to_owned(), format!("uploads/{id}"), "input", "upload")
    };
    let mut q=c.prepare("SELECT v.version,v.size_bytes,v.blob_sha256,v.summary_json,coalesce(v.parsed_at,m.updated_at),m.latest_version,m.updated_at,(SELECT source_version FROM material_restores WHERE material_id=m.id AND version=v.version) FROM materials m JOIN material_versions v ON v.project_id=m.project_id AND v.material_id=m.id LEFT JOIN web_materials w ON w.id=m.id WHERE (w.visible=1 OR m.kind='report') AND m.project_id=?1 AND m.id=?2 ORDER BY (v.version=m.latest_version) DESC,v.version DESC")?;
    let mut rows = q.query(params![project, id])?;
    let mut versions = vec![];
    let mut latest = 0;
    let mut updated = String::new();
    while let Some(r) = rows.next()? {
        latest = r.get(5)?;
        updated = r.get(6)?;
        let n: u32 = r.get(0)?;
        let size: u64 = r.get(1)?;
        let sha: String = r.get(2)?;
        let preview: Value = serde_json::from_str(&r.get::<_, String>(3)?)?;
        let restored: Option<u32> = r.get(7)?;
        versions.push(json!({"by":if report&&restored.is_none(){"研究助手"}else{"本地用户"},"restoredFrom":restored,"note":restored.map(|i|format!("恢复自 v{i}")).unwrap_or_else(||if report{"报告交付".into()}else{"上传资料".into()}),"v":n,"version":n,"at":r.get::<_,String>(4)?,"size":size,"sha256":sha,"source":source,"preview":preview}));
    }
    if versions.is_empty() {
        return Err(not_found());
    }
    Ok(
        json!({"id":id,"name":name,"relPath":rel,"kind":kind,"status":"ready","source":source,"updatedAt":updated,"version":latest,"asr":crate::asr::summary(&c,id,latest,false)?,"versions":versions,"size":versions[0]["size"],"rustPreview":true}),
    )
}
fn report_tree(
    c: &rusqlite::Connection,
    base: &Path,
    dir: &Path,
    ids: &mut Vec<String>,
) -> Result<()> {
    for entry in fs::read_dir(dir)? {
        let e = entry?;
        let ty = e.file_type()?;
        if ty.is_dir() {
            report_tree(c, base, &e.path(), ids)?;
        } else if ty.is_file()
            && e.path()
                .extension()
                .is_some_and(|x| x == "md" || x == "xlsx")
        {
            if e.path().extension().is_some_and(|x| x == "xlsx")
                && (dir != base || !approved_export(c, &e.file_name().to_string_lossy())?)
            {
                continue;
            }
            ids.push(output_id(
                e.path()
                    .strip_prefix(base)?
                    .to_str()
                    .context("报告路径无效")?,
            ));
        }
    }
    Ok(())
}
pub fn list(root: &Path, project: &str) -> Result<Value> {
    let c = store::db(root)?;
    let mut q = c.prepare("SELECT id FROM web_materials WHERE visible=1 ORDER BY rowid DESC")?;
    let mut ids = q
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<Vec<String>>>()?;
    let exp = area(root, "exports")?;
    report_tree(&c, &exp, &exp, &mut ids)?;
    Ok(json!(ids
        .into_iter()
        .map(|id| record(root, project, &id))
        .collect::<Result<Vec<_>>>()?))
}
pub fn bound(root: &Path, project: &str, path: &str) -> Result<String> {
    let n = path.strip_prefix("uploads/").unwrap_or(path);
    transport::name(n)?;
    record(root, project, n)?;
    Ok(n.into())
}
/// Resolve output paths through the project registry. A newly published report
/// gets an immutable snapshot before it can become a source for another turn.
pub fn chat_attachment(root: &Path, project: &str, path: &str) -> Result<Value> {
    let id = if let Some(rel) = path.strip_prefix("exports/") {
        transport::relative(rel)?;
        let controlled: Option<String> = store::db(root)?
            .query_row("SELECT id FROM tracking_files WHERE rel=?", [path], |r| {
                r.get(0)
            })
            .optional()?;
        controlled.unwrap_or_else(|| output_id(rel))
    } else {
        bound(root, project, path)?
    };
    let mut item = record(root, project, &id)?;
    if id.starts_with("report:") && item["versions"][0]["sha256"].is_null() {
        let (_, source) = output(root, &id)?;
        archive_report(
            root,
            project,
            &id,
            item["name"].as_str().context("缺少报告名")?,
            &source,
        )?;
        item = record(root, project, &id)?;
    }
    Ok(json!({"id":id,"relPath":item["relPath"],"name":item["name"],"version":item["version"]}))
}
fn archive_report(root: &Path, project: &str, id: &str, name: &str, path: &Path) -> Result<()> {
    let mut archive = Store::open(root.join("research.sqlite"))?;
    let project_id = ProjectId(project.into());
    let material = MaterialId(id.into());
    if archive
        .latest_material_version(&project_id, &material)?
        .is_none()
    {
        let at = date(path.metadata()?.modified()?);
        archive.import_material(&project_id, &material, name, "report", path)?;
        store::db(root)?.execute("UPDATE material_versions SET parsed_at=?,summary_json='{ \"type\":\"text\" }' WHERE material_id=? AND version=1",params![at,id])?;
    }
    Ok(())
}
pub(crate) fn blob(
    root: &Path,
    project: &str,
    id: &str,
    version: Option<u32>,
) -> Result<(String, PathBuf, u32)> {
    let m = record(root, project, id)?;
    if id.starts_with("report:") && m["versions"][0]["sha256"].is_null() {
        if version.is_some_and(|n| n != 1) {
            return Err(not_found());
        }
        let (name, path) = output(root, id)?;
        return Ok((name, path, 1));
    }
    let v = version.unwrap_or(m["version"].as_u64().unwrap() as u32);
    let store = Store::reader(root.join("research.sqlite"))?;
    let meta = store
        .material_version(&ProjectId(project.into()), &MaterialId(id.into()), v)?
        .ok_or_else(not_found)?;
    let path = root.join(meta.rel_path).canonicalize()?;
    if !path.starts_with(area(root, "blobs")?) {
        return Err(bad("资料不在项目内"));
    }
    Ok((
        m["name"].as_str().context("材料文件名缺失")?.into(),
        path,
        v,
    ))
}
fn text(v: &Excel) -> String {
    match v {
        Excel::Number(n) => n.normalize().to_string(),
        Excel::Text(s) | Excel::Error(s) => s.clone(),
        Excel::Bool(b) => b.to_string(),
        Excel::Blank => String::new(),
    }
}
fn preview(
    name: &str,
    path: &Path,
    version: u32,
    q: &Query,
    project: &str,
    id: &str,
) -> Result<Value> {
    let link = format!(
        "/api/materials/{}/versions/{version}/file?project={}",
        crate::encode(id),
        crate::encode(project)
    );
    match ext(name).as_str() {
        "pdf" => {
            let m = pe_agent::pdf_overview(path)?;
            Ok(
                json!({"type":"pdf","pages":m["pages"],"outline":m["outline"],"url":link,"fileUrl":format!("/api/file?project={}&path={}&version={version}",crate::encode(project),crate::encode(&format!("uploads/{id}")))}),
            )
        }
        "xlsx" | "xlsm" => {
            let w = Workbook::open(path)?;
            let sheet = q
                .get("sheet")
                .or(w.sheet_order.first())
                .context("工作簿没有工作表")?;
            let s = w.sheets.get(sheet).ok_or_else(not_found)?;
            let start = q
                .get("row")
                .map(|x| x.parse::<u32>())
                .transpose()
                .map_err(|_| bad("行号不正确"))?
                .unwrap_or(1)
                .clamp(1, pe_core::MAX_ROW);
            let left = q
                .get("col")
                .map(|x| x.parse::<u32>())
                .transpose()
                .map_err(|_| bad("列号不正确"))?
                .unwrap_or(1)
                .clamp(1, pe_core::MAX_COL);
            let maxrow = s.cells.keys().map(|c| c.row).max().unwrap_or(1);
            let maxcol = s.cells.keys().map(|c| c.col).max().unwrap_or(1);
            // Calculate only formulas visible in this window, including their dependencies.
            let formulas = s
                .cells
                .iter()
                .filter(|(c, cell)| {
                    cell.formula.is_some()
                        && (start..=start + 39).contains(&c.row)
                        && (left..=left + 19).contains(&c.col)
                })
                .map(|(coord, _)| pe_core::CellRef {
                    sheet: sheet.to_owned(),
                    coord: *coord,
                })
                .collect::<Vec<_>>();
            let computed = w
                .calculate(&formulas)
                .targets
                .into_iter()
                .map(|row| {
                    let display = if row.reliable {
                        row.after_value.as_ref().map(text)
                    } else {
                        None
                    };
                    (
                        row.cell.coord,
                        display.unwrap_or_else(|| "无法可靠计算".to_owned()),
                    )
                })
                .collect::<BTreeMap<_, _>>();
            let rows = (start..=maxrow.min(start + 39))
                .map(|r| {
                    (left..=maxcol.min(left + 19))
                        .map(|c| {
                            let coord = CellCoord { row: r, col: c };
                            computed
                                .get(&coord)
                                .cloned()
                                .or_else(|| s.cells.get(&coord).map(|x| text(&x.value)))
                                .unwrap_or_default()
                        })
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>();
            Ok(
                json!({"type":"workbook","sheets":w.sheet_order,"sheet":sheet,"rows":rows,"startRow":start,"startCol":left,"maxRow":maxrow,"maxCol":maxcol,"url":link}),
            )
        }
        "md" | "markdown" | "txt" | "csv" | "tsv" | "json" => {
            Ok(json!({"type":"text","text":fs::read_to_string(path)?,"url":link}))
        }
        _ => Ok(json!({"type":"binary","url":link})),
    }
}
pub async fn action(
    root: &Path,
    project: &str,
    id: &str,
    version: Option<u32>,
    action: &str,
    q: &Query,
    h: &HeaderMap,
) -> Result<transport::Reply> {
    let (name, path, v) = blob(root, project, id, version)?;
    match action {
        "file" | "download" => {
            transport::file(
                &path,
                Path::new(&name),
                h,
                action == "download" || q.contains_key("download") || !inline_material(&name),
            )
            .await
        }
        "preview" => {
            let (q, p, i) = (q.clone(), project.to_owned(), id.to_owned());
            let val =
                tokio::task::spawn_blocking(move || preview(&name, &path, v, &q, &p, &i)).await??;
            Ok(transport::json_response(StatusCode::OK, val))
        }
        _ => Err(not_found()),
    }
}
pub fn restore(a: &App, project: &str, root: &Path, id: &str, version: u32) -> Result<Value> {
    let _lock = a.writes.lock().unwrap();
    if crate::tracking_files::is_controlled(id) {
        return Err(crate::conflict("请从对应跟踪轮次撤销受控文件变更"));
    }
    let (name, path, _) = blob(root, project, id, Some(version))?;
    let staged = if id.starts_with("report:") {
        archive_report(root, project, id, &name, &path)?;
        None
    } else {
        let dir = area(root, "uploads")?;
        let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
        std::io::copy(&mut fs::File::open(path)?, staged.as_file_mut())?;
        staged.as_file().sync_all()?;
        Some((staged, dir.join(id)))
    };
    let mut c = store::db(root)?;
    let tx = c.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let new:u32=tx.query_row("SELECT coalesce(max(version),0)+1 FROM material_versions WHERE project_id=? AND material_id=?",params![project,id],|r|r.get(0))?;
    tx.execute("INSERT INTO material_versions(project_id,material_id,version,rel_path,blob_sha256,size_bytes,parsed_at,summary_json) SELECT project_id,material_id,?,rel_path,blob_sha256,size_bytes,?,json_remove(summary_json,'$.url','$.fileUrl') FROM material_versions WHERE project_id=? AND material_id=? AND version=?",params![new,store::now(&tx)?,project,id,version])?;
    tx.execute(
        "UPDATE materials SET latest_version=?,updated_at=? WHERE project_id=? AND id=?",
        params![new, store::now(&tx)?, project, id],
    )?;
    tx.execute("UPDATE facts SET lifecycle='stale' WHERE project_id=? AND material_id=? AND lifecycle='active'",params![project,id])?;
    tx.execute(
        "INSERT INTO material_restores VALUES(?,?,?)",
        params![id, new, version],
    )?;
    if staged.is_some() {
        tx.execute("INSERT OR REPLACE INTO material_sync VALUES(?)", [id])?;
    }
    tx.commit()?;
    if let Some((file, destination)) = staged {
        file.persist(destination)?;
        c.execute("DELETE FROM material_sync WHERE id=?", [id])?;
    }
    let result = record(root, project, id)?;
    a.emit(
        project,
        None,
        json!({"type":"material.updated","material":result}),
    );
    Ok(result)
}
pub fn recover_uploads(root: &Path, project: &str) -> Result<()> {
    let c = store::db(root)?;
    for id in crate::business::rows(&c, "SELECT json_quote(id) FROM material_sync", [])? {
        let id = id.as_str().context("材料标识无效")?;
        let (_, source, _) = blob(root, project, id, None)?;
        let dir = area(root, "uploads")?;
        let mut staged = tempfile::NamedTempFile::new_in(&dir)?;
        std::io::copy(&mut fs::File::open(source)?, staged.as_file_mut())?;
        staged.persist(dir.join(id))?;
        c.execute("DELETE FROM material_sync WHERE id=?", [id])?;
    }
    Ok(())
}
pub async fn inspect(
    root: &Path,
    project: &str,
    id: &str,
    version: Option<u32>,
    kind: &str,
    q: &Query,
    input: Value,
) -> Result<transport::Reply> {
    let version = match input.get("version") {
        Some(v) => Some(
            v.as_u64()
                .and_then(|i| i.try_into().ok())
                .ok_or_else(|| bad("版本号无效"))?,
        ),
        None => version,
    };
    let (name, path, version) = blob(root, project, id, version)?;
    let pdf = kind == "pdf";
    let q = q.clone();
    let value=tokio::task::spawn_blocking(move ||->Result<Value>{
        let mut result=if pdf{
            if ext(&name)!="pdf"{return Err(bad("材料不是 PDF"));}
            if let Some(query)=q.get("query").map(String::as_str).or(input["query"].as_str()){
                if query.trim().is_empty(){return Err(bad("请输入检索词"));}
                let mut data=pe_agent::pdf_extract(&path,&json!({"mode":"search","terms":[query]}))?;
                let page_count=data["pages"].clone();
                let hits=data["hits"].as_array_mut().context("PDF 检索结果无效")?;
                for hit in &mut *hits {hit["snippet"]=hit["excerpt"].clone();}
                let pages=hits.iter().map(|h|h["page"].clone()).collect::<Vec<_>>();
                data["pages"]=json!(pages);data["pageCount"]=page_count;data
            } else if let Some(page)=q.get("page"){
                let n=page.parse::<u32>().map_err(|_|bad("页码无效"))?;
                let mut data=pe_agent::pdf_extract(&path,&json!({"mode":"page","page":n,"offset":q.get("offset").map(|s|s.parse::<u64>()).transpose().map_err(|_|bad("页偏移无效"))?.unwrap_or(0)})).map_err(|e|bad(&e.to_string()))?;
                let text=data["text"].as_str().unwrap_or("");let block=json!({"page":n,"chars":data["length"],"scanned":data["length"]==0,"paragraphs":text.lines().collect::<Vec<_>>(),"text":text});
                data["blocks"]=json!([block]);data
            } else if input.is_object(){return Err(bad("需要检索词 query"));} else {pe_agent::pdf_extract(&path,&json!({"mode":"summary"}))?}
        }else{
            if !matches!(ext(&name).as_str(),"xlsx"|"xlsm"){return Err(bad("需要工作簿材料"));}
            let query=if input.is_null(){json!({"mode":"overview"})}else{
                let query=input.get("query").unwrap_or(&input);
                if query.is_object()&&query["mode"].is_string(){query.clone()}else{
                    let term=query.as_str().or(query["address"].as_str()).or(query["keyword"].as_str()).ok_or_else(||bad("需要单元格、区域或搜索词"))?.trim();
                    if term.is_empty(){return Err(bad("查询不能为空"));}
                    if term.contains('!'){json!({"mode":"range","address":term})}
                    else if term.parse::<CellCoord>().is_ok() || term.split_once(':').is_some_and(|(l,r)|l.parse::<CellCoord>().is_ok()&&r.parse::<CellCoord>().is_ok()){
                        let w=Workbook::open(&path)?;let sheet=w.sheet_order.first().context("空工作簿")?;
                        json!({"mode":"range","address":format!("'{sheet}'!{term}")})
                    }else{json!({"mode":"search","keyword":term})}
                }
            };
            let mut data=pe_agent::workbook_query(&path,&query).map_err(|e|bad(&e.to_string()))?;
            if let Some(n)=input["maxCells"].as_u64(){if let Some(cells)=data["cells"].as_array_mut(){let truncated=cells.len() as u64>n;cells.truncate(n.min(120) as usize);if truncated{data["truncated"]=json!(true);}}}
            data
        };
        if !pdf {
            if let Some(cells)=result["cells"].as_array() {
                result["text"]=json!(cells.iter().map(|c|format!("{} {} {}",c["cell"].as_str().unwrap_or(""),c["metric"].as_str().unwrap_or(""),c["display"].as_str().unwrap_or(""))).collect::<Vec<_>>().join("\n"));
            }
            result["status"]=json!("ready");result["name"]=json!(name);result["path"]=json!(format!("uploads/{name}"));result["sha256"]=json!(path.file_name().context("工作簿缺少哈希")?.to_string_lossy());
        }
        result["version"]=json!(version);result["materialId"]=json!(name);Ok(result)
    }).await??;
    Ok(transport::json_response(StatusCode::OK, value))
}
pub async fn public_file(
    root: &Path,
    project: &str,
    rel: &str,
    h: &HeaderMap,
) -> Result<transport::Reply> {
    transport::relative(rel)?;
    let (folder, tail) = rel
        .split_once('/')
        .ok_or_else(|| bad("需要 uploads 或 exports 路径"))?;
    if !matches!(folder, "uploads" | "exports") {
        return Err(bad("只可读取公开项目材料"));
    }
    if folder == "exports" {
        let id: Option<String> = store::db(root)?
            .query_row("SELECT id FROM tracking_files WHERE rel=?", [rel], |r| {
                r.get(0)
            })
            .optional()?;
        if let Some(id) = id {
            let (name, content, _) = blob(root, project, &id, None)?;
            return transport::file(&content, Path::new(&name), h, !inline_material(&name)).await;
        }
    }
    let p = transport::inside(&area(root, folder)?, tail)?;
    if folder == "uploads" {
        let (name, content, _) = blob(root, project, tail, None)?;
        let safe = inline_material(&name);
        return transport::file(&content, Path::new(&name), h, !safe).await;
    }
    let safe = matches!(ext(tail).as_str(), "txt" | "md" | "pdf" | "xlsx" | "xlsm");
    transport::file(&p, &p, h, !safe).await
}
pub async fn upload(
    a: &App,
    project: &str,
    root: &Path,
    h: &HeaderMap,
    body: Incoming,
) -> Result<transport::Reply> {
    if h.get("content-type")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        != Some("application/octet-stream")
    {
        return Err(crate::problem(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "请上传二进制文件内容",
        ));
    }
    let fname = h
        .get("x-file-name")
        .and_then(|v| v.to_str().ok())
        .ok_or_else(|| bad("缺少 X-File-Name"))?;
    let name = percent_encoding::percent_decode_str(fname)
        .decode_utf8()
        .map_err(|_| bad("文件名编码无效"))?
        .into_owned();
    transport::name(&name)?;
    let original = h
        .get("x-desk-original")
        .map(|v| {
            v.to_str()
                .map(str::to_owned)
                .map_err(|_| bad("无效原件指纹"))
        })
        .transpose()?;
    let bytes = transport::bytes(body, 64 * 1024 * 1024).await?;
    let root = root.to_owned();
    let project = project.to_owned();
    let app = a.clone();
    let writer = app.clone();
    let project_id = project.clone();
    let project_root = root.clone();
    let (rec, path, v, name) = tokio::task::spawn_blocking(move || -> Result<_> {
        if let Some(hash) = &original {
            if bytes.is_empty() || pe_store::hash_stream(bytes.as_ref(), std::io::sink())?.0 != *hash {
                return Err(bad("原件为空或内容指纹不一致，请重新选择文件"));
            }
        }
        let _guard=writer.writes.lock().unwrap();
        writer.project(&project_id)?;
        let dir=area(&project_root,"uploads")?;
        let filename = match original {
            Some(hash) => crate::desk_store::upload_name(&project_root, &project_id, &name, &hash)?,
            None => name,
        };
        let mut staged=tempfile::NamedTempFile::new_in(&dir)?;
        staged.write_all(&bytes)?;
        staged.flush()?;
        let mut store=Store::open(project_root.join("research.sqlite"))?;
        let project=ProjectId(project_id);
        let material=MaterialId(filename.clone());
        let item=store.import_material(&project,&material,&filename,&ext(&filename),staged.path())?;
        let latest=store.latest_material_version(&project,&material)?.context("上传后缺少版本")?;
        // Importing a previously seen blob can return that older version without moving the head.
        if item.version!=latest.version {fs::copy(project_root.join(&latest.rel_path),staged.path())?;}
        staged.persist(dir.join(&filename))?;
        store::db(&project_root)?.execute(
            "INSERT INTO web_materials(id,visible) VALUES(?,1) ON CONFLICT(id) DO UPDATE SET visible=1",
            [&filename]
        )?;
        let rec=record(&project_root,&project.0,&filename)?;
        writer.emit(&project.0,None,json!({"type":"material.updated","material":rec}));
        Ok((rec,project_root.join(item.rel_path),item.version,filename))
    }).await??;
    if matches!(ext(&name).as_str(), "xlsx" | "xlsm" | "pdf") {
        tokio::task::spawn_blocking(move || {
            let run = || -> Result<()> {
                let result = preview(&name, &path, v, &Query::new(), &project, &name);
                let summary = match result {
                    Ok(mut preview) => {
                        if let Some(o) = preview.as_object_mut() {
                            o.remove("rows");
                        }
                        preview
                    }
                    Err(e) => json!({"type":"error","error":e.to_string()}),
                };
                let c = store::db(&root)?;
                c.execute("UPDATE material_versions SET parsed_at=strftime('%Y-%m-%dT%H:%M:%fZ','now'),summary_json=? WHERE project_id=? AND material_id=? AND version=?",params![summary.to_string(),project,name,v])?;
                let visible: Option<bool> = c
                    .query_row(
                        "SELECT visible FROM web_materials WHERE id=?",
                        [&name],
                        |r| r.get(0),
                    )
                    .optional()?;
                if visible == Some(true) {
                    let m = record(&root, &project, &name)?;
                    app.emit(&project,None,json!({"type":"material.parsed","version":v,"material":m,"ok":summary["error"].is_null()}));
                }
                Ok(())
            };
            if let Err(e) = run() {
                eprintln!("预热 {name} 失败：{e}");
            }
        });
    }
    Ok(transport::json_response(StatusCode::OK, rec))
}
pub fn delete(a: &App, project: &str, root: &Path, id: &str) -> Result<Value> {
    let _g = a.writes.lock().unwrap();
    if crate::tracking_files::is_controlled(id) {
        return Err(crate::conflict("跟踪文件由版本历史管理"));
    }
    record(root, project, id)?;
    if id.starts_with("report:") {
        let (_, p) = output(root, id)?;
        fs::remove_file(p)?;
    } else {
        let p = transport::inside(&area(root, "uploads")?, id)?;
        fs::remove_file(p)?;
        store::db(root)?.execute("UPDATE web_materials SET visible=0 WHERE id=?", [id])?;
    }
    let event = json!({"type":"material.deleted","id":id});
    a.emit(project, None, event);
    Ok(json!({"deleted":true,"id":id}))
}
