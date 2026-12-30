use crate::{pdf::Pdf, web, workbook, AgentConfig, SavedReport, TurnOutcome};
use anyhow::{bail, ensure, Context, Result};
use pe_core::{MaterialId, ProjectId, SessionId, TurnId};
use pe_excel::Workbook;
use pe_store::{Store, Stream};
use pe_verify::{Material, Receipt};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    path::{Component, Path, PathBuf},
    sync::{Arc, LazyLock, Mutex, OnceLock},
};

static SCHEMAS: LazyLock<Vec<Value>> =
    LazyLock::new(|| serde_json::from_str(include_str!("tool_schema.json")).unwrap());
pub(crate) fn field<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key]
        .as_str()
        .with_context(|| format!("缺少文本字段 {key}"))
}

pub(crate) struct Asset {
    pub name: String,
    pub kind: String,
    pub display_name: String,
    pub material: Material,
    blob: PathBuf,
    book: OnceLock<Result<Workbook, String>>,
}
pub(crate) type Assets = BTreeMap<String, Arc<Asset>>;
impl Asset {
    // Only consult an already opened book here; workbook IO stays on the tool path.
    pub(crate) fn may_have_sheet(&self, name: &str) -> bool {
        self.book.get().is_none_or(|result| {
            result.as_ref().is_ok_and(|book| {
                book.sheet_order
                    .iter()
                    .any(|s| s.eq_ignore_ascii_case(name))
            })
        })
    }
    fn workbook(&self) -> Result<&Workbook> {
        ensure!(
            matches!(self.kind.as_str(), "xlsx" | "xlsm"),
            "需要工作簿附件"
        );
        self.book
            .get_or_init(|| Workbook::open(&self.blob).map_err(|e| e.to_string()))
            .as_ref()
            .map_err(|e| anyhow::anyhow!("{e}"))
    }
    fn meta(&self) -> Value {
        json!({"file":self.name,"name":self.display_name,"kind":self.kind,"version":self.material.version,"sha256":self.material.sha256})
    }
}
pub(crate) struct Tools {
    pub root: PathBuf,
    project: ProjectId,
    session: SessionId,
    store: Mutex<Store>,
    assets: Mutex<HashMap<String, Arc<Asset>>>,
    pub(crate) pdf: Mutex<Pdf>,
}
impl Tools {
    pub fn open(c: &AgentConfig) -> Result<Self> {
        let mut store = Store::open(c.root.join("research.sqlite"))?;
        let project = ProjectId(c.project.clone());
        let session = SessionId(c.session.clone());
        store.ensure_session(
            &project,
            &session,
            c.root.to_str().context("目录不是 UTF-8")?,
        )?;
        Ok(Self {
            root: c.root.clone(),
            project,
            session,
            store: Mutex::new(store),
            assets: Default::default(),
            pdf: Mutex::new(Pdf::new(c.python.clone())),
        })
    }
    pub fn import(&self, path: &Path) -> Result<String> {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .context("需要材料文件名")?;
        ensure!(path.is_file() && !name.contains('\\'), "无效材料文件");
        let kind = Path::new(name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_lowercase();
        self.store.lock().unwrap().import_material(
            &self.project,
            &MaterialId::from(name),
            name,
            &kind,
            path,
        )?;
        Ok(name.into())
    }
    pub fn materials(&self, names: impl IntoIterator<Item = String>) -> Result<Assets> {
        let store = self.store.lock().unwrap();
        let mut cache = self.assets.lock().unwrap();
        let mut assets = Assets::new();
        for name in names {
            if assets.contains_key(&name) {
                continue;
            }
            let m = store
                .latest_material_version(&self.project, &MaterialId(name.clone()))?
                .with_context(|| format!("未知附件 {name}"))?;
            if cache.get(&name).is_none_or(|a| {
                a.material.version != m.version || a.material.sha256 != m.blob_sha256
            }) {
                let blob = self.root.join(&m.rel_path).canonicalize()?;
                ensure!(
                    blob.starts_with(self.root.join("blobs")),
                    "附件超出项目范围"
                );
                let display_name = store.material_name(&self.project, &MaterialId(name.clone()))?;
                let kind = Path::new(&display_name)
                    .extension()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_lowercase();
                cache.insert(
                    name.clone(),
                    Arc::new(Asset {
                        name: name.clone(),
                        display_name,
                        kind,
                        blob,
                        material: Material {
                            version: m.version,
                            sha256: m.blob_sha256,
                        },
                        book: OnceLock::new(),
                    }),
                );
            }
            assets.insert(name.clone(), cache[&name].clone());
        }
        Ok(assets)
    }
    pub fn history(&self) -> Result<Vec<Value>> {
        Ok(self
            .store
            .lock()
            .unwrap()
            .session_deliveries(&self.project, &self.session)?)
    }
    pub fn check_new_id(&self, id: &str) -> Result<()> {
        ensure!(
            self.store
                .lock()
                .unwrap()
                .entries(&self.project, &TurnId(id.into()), Stream::Event)?
                .is_empty(),
            "该轮次已交付"
        );
        Ok(())
    }
    pub fn persist(
        &self,
        out: &mut TurnOutcome,
        clock: &crate::llm::TurnStream,
        path: Option<&str>,
        materials: &BTreeMap<String, Material>,
        answer_versions: Value,
    ) -> Result<()> {
        let id = TurnId(out.id.clone());
        let mut audit = json!(out.audit);
        if out.audit.last() == Some(&pe_verify::AuditVerdict::Unavailable) {
            audit[out.audit.len() - 1]["reason"] = json!(&out.reason);
        }
        let mut db = self.store.lock().unwrap();
        let versions = if path.is_some() {
            materials
                .iter()
                .map(|(name, m)| (name.as_str(), m.version, m.sha256.as_str()))
                .collect()
        } else {
            Vec::new()
        };
        let timing = out.timing.clone();
        db.deliver_prepared_with_versions(
            &self.project,
            &self.session,
            &id,
            &timing,
            &versions,
            |current| {
                if clock.cancel.is_cancelled() {
                    return Err(pe_store::Error::Invalid("轮次已取消"));
                }
                if let Some(path) = path {
                    let published = if current {
                        self.publish(path, out)
                    } else {
                        Err(anyhow::anyhow!("审校后附件版本已变化"))
                    };
                    match published {
                        Ok(receipt) => out.report = Some(receipt),
                        Err(e) => {
                            out.status = crate::Status::Partial;
                            out.reason = e.to_string();
                        }
                    }
                }
                Ok((
                    serde_json::to_value(&*out)?,
                    audit.clone(),
                    Some(answer_versions),
                ))
            },
        )?;
        let value = serde_json::to_value(&*out)?;
        ensure!(
            db.entries(&self.project, &id, Stream::Event)?
                .last()
                .is_some_and(|r| r.payload == value)
                && db
                    .entries(&self.project, &id, Stream::Audit)?
                    .last()
                    .is_some_and(|r| r.payload == audit),
            "交付或审校记录回读不一致"
        );
        out.timing.total_ms = clock.start.elapsed().as_millis() as u64;
        db.confirm_delivery_time(&self.project, &id, 1, out.timing.total_ms)?;
        // The index records verified cells, never a sentence or value from
        // the answer. A failed review cannot invalidate an original receipt.
        let facts = crate::facts::from_receipts(&out.sources, materials);
        if !facts.is_empty() {
            // The transaction rechecks the current version on concurrent uploads.
            if let Err(err) = db.write_facts(&self.project, &facts) {
                eprintln!("项目事实索引未更新，仍可读取原件：{err}");
            }
        }
        Ok(())
    }
    fn publish(&self, path: &str, out: &TurnOutcome) -> Result<SavedReport> {
        let draft = out.status == crate::Status::Partial;
        let receipt = if draft {
            pe_verify::publish::save_review_draft(&self.root, path, &out.text, &out.verification)?
        } else {
            ensure!(
                out.status == crate::Status::Completed
                    && out.reviewed_sha256.as_deref() == Some(&out.verification.draft_sha256),
                "报告正文缺少对应的独立审校"
            );
            pe_verify::publish_report(
                &self.root,
                path,
                &out.text,
                &out.verification,
                out.audit.last().context("缺少独立审校")?,
            )?
        };
        Ok(SavedReport {
            draft,
            path: receipt.path,
            sha256: receipt.sha256,
            bytes: receipt.bytes,
        })
    }
}
pub(crate) struct Scope {
    pub assets: Assets,
    pub history: Vec<Value>,
    pub schemas: Vec<Value>,
    pub pdf_pages: Option<crate::research::PageScope>,
}
impl Scope {
    pub fn new(
        assets: Assets,
        history: Vec<Value>,
        pdf_pages: Option<crate::research::PageScope>,
        online: bool,
        save: bool,
        style: crate::ApiStyle,
        copy: Option<&crate::WorkbookCopy>,
    ) -> Self {
        let online = online && pdf_pages.is_none();
        let has = |k: &str| assets.values().any(|a| a.kind == k);
        let mut schemas: Vec<_> = SCHEMAS
            .iter()
            .filter(|t| match t["function"]["name"].as_str().unwrap() {
                "fact_query" => pdf_pages.is_none() && (has("pdf") || has("xlsx") || has("xlsm")),
                "history_search" => pdf_pages.is_none(),
                "pdf_read" => has("pdf"),
                "text_read" => ["txt", "md", "csv", "json", "tsv"]
                    .iter()
                    .any(|ext| has(ext)),
                "workbook_query" | "workbook_trace" | "model_whatif" => has("xlsx") || has("xlsm"),
                "report_save" => save,
                "deepseek_fetch" | "deepseek_search" => {
                    online && style == crate::ApiStyle::DeepSeek
                }
                "web_fetch" | "anysearch_search" => online,
                _ => true,
            })
            .cloned()
            .collect();
        if let Some(pages) = pdf_pages {
            if let Some(tool) = schemas
                .iter_mut()
                .find(|t| t["function"]["name"] == "pdf_read")
            {
                let spec = &mut tool["function"];
                spec["description"] = json!(format!(
                    "本轮仅限读取附件 PDF 物理页 {} 至 {}。page 为原文，tables 为页内表格。",
                    pages.first, pages.last
                ));
                let params = &mut spec["parameters"];
                params["required"] = json!(["file", "mode", "page"]);
                params["properties"]["mode"]["enum"] = json!(["page", "tables"]);
                params["properties"]["page"] =
                    json!({"type":"integer","minimum":pages.first,"maximum":pages.last});
            }
        }
        if let Some(copy) = copy.filter(|grant| {
            assets
                .get(&grant.source)
                .is_some_and(|asset| asset.material.sha256 == grant.source_hash)
        }) {
            let action = if copy.restore {
                "从已核实的原件恢复至独立副本，保留调整版"
            } else {
                "按审批清单修改数值、文本或布尔输入并重算，另存独立副本"
            };
            schemas.push(json!({"type":"function","function":{
                "name":"workbook_copy",
                "description":format!("{action}。仅在用户要求交付文件且授权匹配时调用，不得覆盖原件。仅允许该次操作，超出范围的修改未授权。由服务端核对、写入并返回回执。授权来源及目标 {} → {}，本次写入格 {}。",copy.source,copy.target,copy.changes),
                "parameters":{"type":"object","additionalProperties":false,"properties":{
                    "file":{"type":"string","enum":[copy.source]},
                    "target":{"type":"string","enum":[copy.target]}
                },"required":["file","target"]}
            }}));
        }
        Self {
            assets,
            history,
            schemas,
            pdf_pages,
        }
    }
}

pub(crate) fn source(name: &str) -> bool {
    !matches!(
        name,
        "materials" | "history_search" | "fact_query" | "report_save"
    )
}
pub(crate) fn report_path(name: &str) -> Result<String> {
    let path = Path::new(name);
    ensure!(
        !name.contains('\\')
            && !name.starts_with('.')
            && path.extension().is_some_and(|s| s == "md")
            && path.components().all(|c| matches!(c, Component::Normal(_)))
            && name
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != ".."),
        "需要 exports/ 以内的 Markdown 文件名"
    );
    if name.starts_with("exports/") {
        Ok(name.into())
    } else {
        ensure!(
            !name.contains('/'),
            "报告请使用单个文件名或 exports/ 相对路径"
        );
        Ok(format!("exports/{name}"))
    }
}
impl crate::Runtime {
    pub(crate) async fn tool(&self, name: &str, a: Value, scope: Arc<Scope>) -> Result<Value> {
        ensure!(
            scope.schemas.iter().any(|s| s["function"]["name"] == name),
            "本轮没有启用 {name}"
        );
        if matches!(
            name,
            "web_fetch" | "deepseek_fetch" | "deepseek_search" | "anysearch_search"
        ) {
            return web::execute(self, name, &a).await;
        }
        if name == "workbook_copy" {
            let grant = self
                .config
                .workbook_copy
                .clone()
                .context("缺少工作簿副本授权")?;
            ensure!(
                a.as_object().is_some_and(|m| m.len() == 2)
                    && a["file"] == grant.source
                    && a["target"] == grant.target,
                "仅允许指定的源和副本，禁止附加修改"
            );
            return tokio::task::spawn_blocking(move || (grant.publish)()).await?;
        }
        if name == "workbook_query"
            && scope
                .schemas
                .iter()
                .any(|s| s["function"]["name"] == "workbook_copy")
        {
            if let (Some(grant), Some(file)) =
                (self.config.workbook_copy.clone(), a["file"].as_str())
            {
                let target = file.strip_prefix("exports/").unwrap_or(file);
                if !scope.assets.contains_key(file) && !scope.assets.contains_key(target) {
                    let target = target.to_owned();
                    return tokio::task::spawn_blocking(move || {
                        let (book, hash) = (grant.readback)(&target)?;
                        let mut data = workbook::run("workbook_query", &a, Some(&book))?;
                        data["kind"] = json!("export_readback");
                        data["file"] = json!(target);
                        data["sha256"] = json!(hash);
                        data["baseFile"] = json!(grant.source);
                        data["baseSha256"] = json!(grant.source_hash);
                        data["scope"] = json!("核对已交付副本，不能替代原始资料");
                        Ok(data)
                    })
                    .await?;
                }
            }
        }
        let tools = self.tools.clone();
        let name = name.to_owned();
        tokio::task::spawn_blocking(move || tools.local_tool(&name, &a, &scope)).await?
    }
}
impl Tools {
    pub fn indexed_read(
        &self,
        file: &Asset,
        question: &str,
        period: &pe_core::Period,
    ) -> Result<Option<crate::facts::IndexedRead>> {
        crate::facts::indexed_read(
            &self.store.lock().unwrap(),
            &self.project,
            file,
            question,
            period,
        )
    }
    fn local_tool(&self, name: &str, args: &Value, scope: &Scope) -> Result<Value> {
        let asset = match args.get("file") {
            Some(_) => Some(
                scope
                    .assets
                    .get(field(args, "file")?)
                    .context("请选择本轮绑定的材料文件名")?,
            ),
            None => None,
        };
        let mut result = match name {
            "scenario_calc" => return crate::calculate_scenario(args.clone(), false),
            "materials" => {
                return Ok(json!(scope
                    .assets
                    .values()
                    .map(|a| a.meta())
                    .collect::<Vec<_>>()))
            }
            "fact_query" => {
                let file = asset.context("请指定本次绑定的源材料")?;
                return crate::facts::locators(
                    &self.store.lock().unwrap(),
                    &self.project,
                    file,
                    args,
                );
            }
            "history_search" => {
                let keyword = args["keyword"].as_str().unwrap_or("");
                return Ok(crate::research::journal::search(&scope.history, keyword));
            }
            "report_save" => {
                let path = report_path(field(args, "name")?)?;
                ensure!(!field(args, "text")?.trim().is_empty(), "报告正文为空");
                return Ok(json!({"path":path,"status":"awaiting_review"}));
            }
            "pdf_read" => {
                let file = asset.context("需要 PDF 附件")?;
                ensure!(file.kind == "pdf", "需要 PDF");
                if let Some(pages) = scope.pdf_pages {
                    ensure!(pages.allows(args), "本轮仅限读取 PDF 物理页 {} 至 {}，请使用 page 或 tables 并指定范围内的页码。",pages.first,pages.last);
                }
                self.pdf.lock().unwrap().read(
                    &file.name,
                    file.material.version,
                    &file.blob,
                    args,
                )?
            }
            "text_read" => {
                let file = asset.context("需要文本附件")?;
                ensure!(
                    matches!(file.kind.as_str(), "txt" | "md" | "csv" | "json" | "tsv"),
                    "需要文本附件"
                );
                let start = args["start"].as_u64().unwrap_or(1).max(1) as usize;
                let count = args["count"].as_u64().unwrap_or(60).clamp(1, 160) as usize;
                let raw = std::fs::read_to_string(&file.blob)?;
                let lines = raw
                    .lines()
                    .skip(start - 1)
                    .take(count)
                    .enumerate()
                    .map(|(i, text)| json!({"line":start+i,"text":text}))
                    .collect::<Vec<_>>();
                json!({"lines":lines})
            }
            "workbook_query" | "workbook_trace" | "model_whatif" | "calc" | "unit_convert" => {
                workbook::run(name, args, asset.map(|f| f.workbook()).transpose()?)?
            }
            _ => bail!("未知工具 {name}"),
        };
        if let Some(file) = asset {
            result["file"] = json!(file.name);
            result["version"] = json!(file.material.version);
            result["sha256"] = json!(file.material.sha256);
        }
        Ok(result)
    }
}
pub(crate) fn previous(history: &[&Value]) -> Result<Vec<Receipt>> {
    history
        .iter()
        .flat_map(|h| h["sources"].as_array().into_iter().flatten())
        .cloned()
        .map(|v| Ok(serde_json::from_value(v)?))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::research::{plan, PageScope};

    #[test]
    fn explicit_scope_limits_schemas_planning_and_dispatch_for_one_pdf() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let tools = Tools::open(&AgentConfig::new(
            dir.path().canonicalize()?,
            "scope",
            "example",
        ))?;
        let pdf = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brief.pdf");
        let name = tools.import(&pdf)?;
        let materials = tools.materials([name.clone()])?;
        let q = "只读第2页\n\n用户本次问题\n仅按附件第3至4页原文核对";
        let pages = PageScope::requested(q, &materials).expect("explicit range");
        let scope = Scope::new(
            materials,
            vec![],
            Some(pages),
            true,
            false,
            crate::ApiStyle::DeepSeek,
            None,
        );
        for tool in &scope.schemas {
            let id = tool["function"]["name"].as_str().unwrap();
            assert!(!id.contains("search") && !id.contains("fetch") && id != "fact_query");
        }
        let calls = plan(&scope, q, &[]);
        assert_eq!(calls.len(), 2);
        for (i, c) in calls.iter().enumerate() {
            assert_eq!(
                serde_json::from_str::<Value>(&c.function.arguments)?,
                json!({"file":name,"page":i+3,"mode":"page"})
            );
        }
        for (mode, page) in [("page", 2), ("tables", 5), ("search", 3)] {
            let result = tools.local_tool(
                "pdf_read",
                &json!({"file":name,"mode":mode,"page":page}),
                &scope,
            );
            assert!(result.unwrap_err().to_string().contains("仅限读取"));
        }
        let text = dir.path().join("context.txt");
        std::fs::write(&text, "补充依据")?;
        let mixed = tools.materials([name, tools.import(&text)?])?;
        assert!(PageScope::requested(q, &mixed).is_none());
        Ok(())
    }
}
