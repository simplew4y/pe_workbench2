//! Single-use, session-bound authorization for an Excel export.
//! A review decision alone never grants a write. The host must bind the
//! approved operation to a new turn and the agent must request that copy.
use crate::{approvals, bad, business::required, conflict, store, transport};
use anyhow::{ensure, Context, Result};
use pe_core::{CellRef, Decimal};
use rusqlite::{params, Connection, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
};

fn digest(path: &Path) -> Result<String> {
    ensure!(path.symlink_metadata()?.is_file(), "不可操作链接或目录");
    Ok(pe_store::hash_stream(File::open(path)?, std::io::sink())?.0)
}

struct PriorCopy {
    approval: String,
    target: String,
    hash: String,
    edits: Value,
}

struct Plan {
    root: PathBuf,
    source: String,
    hash: String,
    target: String,
    edits: BTreeMap<CellRef, pe_excel::Value>,
    restore: Option<PriorCopy>,
    approval: String,
    turn: String,
    version: u64,
}

pub fn bind(
    c: &Connection,
    root: &Path,
    session: &str,
    turn: &str,
    id: &str,
    attachments: &[Value],
) -> Result<pe_agent::WorkbookCopy> {
    let grant = approvals::get(c, id)?;
    if grant["kind"] != "workbook_copy"
        || grant["threadId"] != session
        || grant["status"] != "approved"
        || grant["execution"]["applied"] != false
        || !grant["turnId"].is_null()
    {
        return Err(conflict("需要本会话未使用的工作簿副本授权"));
    }
    let payload = &grant["payload"];
    let target = transport::name(required(payload, "target")?)?;
    let source = transport::name(required(&grant, "materialId")?)?;
    let hash = required(payload, "baseSha256")?;
    let version = grant["baseVersion"]
        .as_u64()
        .ok_or_else(|| bad("审批须绑定原件版本"))?;
    if source.eq_ignore_ascii_case(target)
        || !target.ends_with(".xlsx")
        || !source.to_lowercase().ends_with(".xlsx")
        || !attachments
            .iter()
            .any(|f| f["id"] == source && f["version"] == version)
    {
        return Err(conflict("副本名称或绑定的工作簿版本无效"));
    }
    let mut edits = BTreeMap::new();
    let changes = payload["edits"]
        .as_array()
        .ok_or_else(|| bad("需要审批变更清单"))?;
    if changes.len() > 128 {
        return Err(bad("单笔操作变更过多"));
    }
    for edit in changes {
        let cell = CellRef {
            sheet: required(edit, "sheet")?.to_owned(),
            coord: required(edit, "cell")?
                .parse()
                .map_err(|_| bad("无效格址"))?,
        };
        let value = match &edit["value"] {
            Value::Number(n) => pe_excel::Value::Number(
                n.to_string()
                    .parse::<Decimal>()
                    .map_err(|_| bad("数值超出范围"))?,
            ),
            Value::Bool(b) => pe_excel::Value::Bool(*b),
            Value::String(text) if pe_excel::valid_input_text(text) => {
                pe_excel::Value::Text(text.clone())
            }
            _ => return Err(bad("仅允许数值、布尔或受限文本输入，不能写入公式")),
        };
        if edits.insert(cell, value).is_some() {
            return Err(bad("重复变更"));
        }
    }
    let restore = if let Some(prior) = payload.get("restoreOf") {
        if !edits.is_empty() {
            return Err(bad("恢复原件不得同时变更输入"));
        }
        let old = approvals::get(c, prior.as_str().ok_or_else(|| bad("无效原审批"))?)?;
        let receipt = &old["execution"];
        if old["kind"] != "workbook_copy"
            || old["status"] != "approved"
            || old["threadId"] != session
            || old["materialId"] != source
            || old["baseVersion"] != version
            || old["payload"]["baseSha256"] != hash
            || receipt["approvalId"] != *prior
            || receipt["applied"] != true
            || receipt["restored"] != false
            || receipt["sha256"] != payload["expectedEditedSha256"]
        {
            return Err(conflict("恢复所需的已交付副本回执不一致"));
        }
        Some(PriorCopy {
            approval: required(receipt, "approvalId")?.to_owned(),
            target: transport::name(required(receipt, "target")?)?.to_owned(),
            hash: required(receipt, "sha256")?.to_owned(),
            edits: receipt["edits"].clone(),
        })
    } else {
        if edits.is_empty() {
            return Err(bad("授权变更不能为空"));
        }
        None
    };
    let plan = Plan {
        root: root.into(),
        source: source.into(),
        hash: hash.into(),
        target: target.into(),
        edits,
        restore,
        approval: id.into(),
        turn: turn.into(),
        version,
    };
    plan.check(c)?;
    if c.execute(
        "UPDATE approvals SET turn_id=? WHERE id=? AND turn_id IS NULL AND status='approved'",
        params![turn, id],
    )? != 1
    {
        return Err(conflict("授权已绑定"));
    }
    let plan = Arc::new(plan);
    let reader = plan.clone();
    Ok(pe_agent::WorkbookCopy {
        source: source.into(),
        source_hash: hash.into(),
        target: target.into(),
        changes: json!(changes),
        restore: plan.restore.is_some(),
        publish: Arc::new(move || plan.publish()),
        readback: Arc::new(move |name| reader.readback(name)),
    })
}

impl Plan {
    fn check(&self, c: &Connection) -> Result<()> {
        let active:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM materials m JOIN web_materials w ON m.id=w.id JOIN material_versions v ON m.id=v.material_id AND m.latest_version=v.version WHERE m.id=? AND w.visible=1 AND v.version=? AND v.blob_sha256=?)",params![self.source,self.version,self.hash],|r|r.get(0))?;
        let exports = self.root.join("exports");
        if !active
            || !exports.symlink_metadata()?.is_dir()
            || !self.root.join("uploads").symlink_metadata()?.is_dir()
            || digest(&self.root.join("uploads").join(&self.source))? != self.hash
        {
            return Err(conflict("原件或版本已变化，须重新审批"));
        }
        if exports.join(&self.target).try_exists()? {
            return Err(conflict("副本已存在，不能覆盖"));
        }
        if let Some(prior) = &self.restore {
            if digest(&exports.join(&prior.target))? != prior.hash {
                return Err(conflict("已交付版本发生变化，不能恢复"));
            }
        }
        Ok(())
    }

    /// A tool cannot open an arbitrary export. Match this running turn's
    /// applied receipt before looking at the filesystem, including on undo.
    fn readback(&self, name: &str) -> Result<(pe_excel::Workbook, String)> {
        use std::io::Seek;
        let c = store::db(&self.root)?;
        let grant = approvals::get(&c, &self.approval)?;
        let receipt = &grant["execution"];
        let running: bool = c.query_row(
            "SELECT EXISTS(SELECT 1 FROM web_turns WHERE id=? AND status='running')",
            [&self.turn],
            |r| r.get(0),
        )?;
        ensure!(
            running
                && grant["turnId"] == self.turn
                && grant["status"] == "approved"
                && grant["kind"] == "workbook_copy"
                && receipt["applied"] == true
                && receipt["approvalId"] == self.approval
                && receipt["target"] == self.target
                && receipt["file"] == self.source
                && receipt["version"] == self.version
                && receipt["baseSha256"] == self.hash,
            "本轮副本未交付或授权不匹配"
        );
        let expected = if name == self.target {
            required(receipt, "sha256")?
        } else {
            let proof = &receipt["priorCopy"];
            let prior = self
                .restore
                .as_ref()
                .filter(|p| {
                    name == p.target
                        && proof["target"] == p.target
                        && proof["approvalId"] == p.approval
                        && proof["matchesReceipt"] == true
                        && proof["sha256"] == p.hash
                        && receipt["restoredFromBase"] == true
                        && receipt["sha256"] == self.hash
                })
                .context("仅可回读本轮已核验的副本")?;
            &prior.hash
        };
        let folder = self.root.join("exports");
        let path = folder.join(name);
        ensure!(
            folder.symlink_metadata()?.is_dir() && path.symlink_metadata()?.is_file(),
            "副本路径已变化"
        );
        // Parse exactly the bytes that passed the digest check. Reading the
        // path again after checking it would allow a replacement in between.
        let mut snapshot = tempfile::tempfile()?;
        let (hash, _) = pe_store::hash_stream(File::open(path)?, &mut snapshot)?;
        ensure!(hash == expected, "副本已变化，不能使用原交付回执");
        snapshot.rewind()?;
        Ok((pe_excel::Workbook::read(snapshot)?, hash))
    }

    fn publish(&self) -> Result<Value> {
        let mut c = store::db(&self.root)?;
        self.check(&c)?;
        let exports = self.root.join("exports");
        let source = self.root.join("uploads").join(&self.source);
        let tmp = tempfile::NamedTempFile::new_in(&exports)?;
        if self.restore.is_some() {
            fs::copy(&source, tmp.path())?;
            ensure!(digest(tmp.path())? == self.hash, "恢复副本哈希不一致");
        } else {
            let checked = pe_excel::write_verified_copy(&source, tmp.path(), &self.edits)?;
            ensure!(checked == self.edits, "重开后的输入值与审批不一致");
        }
        tmp.as_file().sync_all()?;
        let hash = digest(tmp.path())?;
        let tx = c.transaction_with_behavior(TransactionBehavior::Immediate)?;
        self.check(&tx)?;
        let target = exports.join(&self.target);
        let mut result = json!({"status":"applied","applied":true,"message":"工作簿副本已独立保存并核验","approvalId":self.approval,
            "file":self.source,"version":self.version,"baseSha256":self.hash,"target":self.target,
            "path":format!("exports/{}",self.target),"sha256":hash,"restored":self.restore.is_some(),
            "edits":approvals::get(&tx,&self.approval)?["payload"]["edits"]});
        // Report what was actually checked, only after the final digest
        // comparisons. A restore has no new edits of its own.
        if let Some(prior) = &self.restore {
            result["priorCopy"] = json!({
                "approvalId":prior.approval,"target":prior.target,"sha256":prior.hash,
                "matchesReceipt":true,"edits":prior.edits
            });
            result["restoredFromBase"] = json!(hash == self.hash);
            result["message"] = json!("已核对原件与调整版回执，调整版未变。恢复副本与原件逐字节一致，两个已有文件均保留。");
        } else {
            result["verifiedInputsAfterReopen"] = json!(true);
        }
        ensure!(tx.execute("UPDATE approvals SET execution_json=? WHERE id=? AND turn_id=? AND status='approved' AND kind='workbook_copy' AND json_extract(execution_json,'$.applied')=0 AND EXISTS(SELECT 1 FROM web_turns WHERE id=? AND status='running')",params![result.to_string(),self.approval,self.turn,self.turn])?==1,"授权已使用或本轮已结束");
        tmp.persist_noclobber(&target)
            .context("该副本已存在或不可写")?;
        if let Err(error) = tx.commit() {
            if digest(&target).is_ok_and(|h| h == hash) {
                let _ = fs::remove_file(target);
            }
            return Err(error.into());
        }
        Ok(result)
    }
}
