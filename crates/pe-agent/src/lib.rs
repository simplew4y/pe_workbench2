//! Native, streaming investment research. Each agent owns one ordered session.
mod delivery;
mod facts;
mod llm;
mod official;
mod pdf;
mod pipeline;
mod prompts;
mod qwen4;
pub use qwen4::LocalQwen4;
mod research;
mod revision;
pub use revision::RevisionCheck;
mod scenario;
pub use delivery::{model_failure_message, qualified_answer, workbench_answer, ReviewNotice};
pub use official::{unread_filings, verified_filing_url};
pub use research::journal::{released_views, source_versions};
pub use research::original as has_source_content;
pub use scenario::calculate_scenario;
mod tools;
mod web;
mod workbook;

use anyhow::{bail, Result};
use pe_core::TurnTiming;
use pe_verify::{AuditVerdict, Receipt, Task, VerifyReport};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
pub use tokio_util::sync::CancellationToken;
pub type EventSink = Arc<dyn Fn(StreamEvent) + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThinkingLevel {
    Off,
    Low,
    High,
}
impl std::str::FromStr for ThinkingLevel {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s {
            "off" => Ok(Self::Off),
            "low" => Ok(Self::Low),
            "high" => Ok(Self::High),
            _ => bail!("无效思考档位 {s}，请使用 off / low / high"),
        }
    }
}

/// Select the wire format independently of the research workflow.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum ApiStyle {
    #[default]
    Auto,
    DeepSeek,
    Qwen,
    OpenAi,
}

impl std::str::FromStr for ApiStyle {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "auto" => Ok(Self::Auto),
            "deepseek" => Ok(Self::DeepSeek),
            "qwen" => Ok(Self::Qwen),
            "openai" => Ok(Self::OpenAi),
            _ => bail!("PE_API_STYLE 需为 auto、deepseek、qwen 或 openai"),
        }
    }
}

/// A per-request capability minted by the host from independent approval.
pub type CopyReader = dyn Fn(&str) -> Result<(pe_excel::Workbook, String)> + Send + Sync;
/// Names and checksums come from the authenticated binding, never tool input.
#[derive(Clone)]
pub struct WorkbookCopy {
    pub source: String,
    pub source_hash: String,
    pub target: String,
    pub changes: serde_json::Value,
    pub restore: bool,
    pub publish: Arc<dyn Fn() -> Result<serde_json::Value> + Send + Sync>,
    pub readback: Arc<CopyReader>,
}

#[derive(Clone)]
pub struct AgentConfig {
    pub root: PathBuf,
    pub project: String,
    pub workbook_copy: Option<WorkbookCopy>,
    /// Optional content bindings supplied by the host before queuing a turn.
    pub expected_attachment_hashes: std::collections::BTreeMap<String, String>,
    pub session: String,
    /// Full chat/completions endpoint. Only this endpoint receives the model key.
    pub endpoint: String,
    pub model: String,
    pub api_style: ApiStyle,
    pub api_key: Option<String>,
    pub(crate) local_qwen4: Option<LocalQwen4>,
    pub tool_thinking: ThinkingLevel,
    pub primary_thinking: ThinkingLevel,
    pub audit_thinking: ThinkingLevel,
    pub repair_thinking: ThinkingLevel,
    pub report_repair_thinking: ThinkingLevel,
    /// Legacy hosts can still opt in. All reviews finish before delivery.
    pub async_chat_audit: bool,
    /// Wait for independent review even for a short, locally checkable lookup.
    pub require_chat_review: bool,
    /// Re-audit the entire repaired answer against the evidence, independently
    /// of the initial rejection. Hosts with a single audit budget can opt out.
    pub full_chat_review: bool,
    /// Revisit the reviewer's specific objections after an accepted chat edit.
    pub check_chat_revisions: bool,
    /// Opt in to localized corrections for ordinary independently checked answers.
    pub scoped_chat_edits: bool,
    /// Audit-only coverage check, independent of the revision strategy.
    pub coverage_audit: bool,
    /// Interactive Workbench sessions can spend additional calls on source
    /// lookups and full re-audits. CLI and scheduled jobs keep their budgets.
    pub recheck_workbooks: bool,
    /// Only interactive, explicitly requested exports may produce a marked draft.
    pub allow_report_drafts: bool,
    pub enable_web: bool,
    pub public_dns_fallback: bool,
    pub timeout: Duration,
    pub python: PathBuf,
}
/// Read the same PDF overview used by the research tool for a material preview.
pub fn pdf_overview(path: &Path) -> Result<serde_json::Value> {
    pdf_extract(path, &serde_json::json!({"mode":"overview"}))
}
pub fn pdf_extract(path: &Path, query: &serde_json::Value) -> Result<serde_json::Value> {
    let config = AgentConfig::new(".", "", "");
    pdf::Pdf::new(config.python).read("preview", 1, path, query)
}
/// Stream complete local PDF pages through one existing reader process.
pub fn visit_pdf_pages(path: &Path, mut visit: impl FnMut(u64, &str)) -> Result<()> {
    let config = AgentConfig::new(".", "", "");
    let mut reader = pdf::Pdf::new(config.python);
    let mut read = |args: &serde_json::Value| reader.read("disclosure", 1, path, args);
    let pages = read(&serde_json::json!({"mode":"overview"}))?["pages"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("公告页数无效"))?;
    for page in 1..=pages {
        let mut text = String::new();
        let mut offset = 0;
        loop {
            let part = read(&serde_json::json!({"mode":"page","page":page,"offset":offset}))?;
            text.push_str(
                part["text"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("公告正文无效"))?,
            );
            match part["nextOffset"].as_u64() {
                Some(n) if n > offset => offset = n,
                None => break,
                _ => anyhow::bail!("公告页读取不完整"),
            }
        }
        visit(page, &text);
    }
    Ok(())
}
pub fn workbook_query(path: &Path, query: &serde_json::Value) -> Result<serde_json::Value> {
    let book = pe_excel::Workbook::open(path)?;
    workbook::run("workbook_query", query, Some(&book))
}
impl AgentConfig {
    pub fn new(
        root: impl Into<PathBuf>,
        project: impl Into<String>,
        session: impl Into<String>,
    ) -> Self {
        let python =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/research-venv/bin/python");
        Self {
            root: root.into(),
            project: project.into(),
            workbook_copy: None,
            expected_attachment_hashes: Default::default(),
            session: session.into(),
            endpoint: "https://api.deepseek.com/chat/completions".into(),
            model: "deepseek-flash".into(),
            api_style: ApiStyle::Auto,
            api_key: None,
            local_qwen4: None,
            tool_thinking: ThinkingLevel::Off,
            primary_thinking: ThinkingLevel::Off,
            audit_thinking: ThinkingLevel::Low,
            repair_thinking: ThinkingLevel::Off,
            report_repair_thinking: ThinkingLevel::Low,
            async_chat_audit: false,
            require_chat_review: false,
            full_chat_review: false,
            check_chat_revisions: true,
            scoped_chat_edits: false,
            coverage_audit: false,
            recheck_workbooks: false,
            allow_report_drafts: false,
            public_dns_fallback: true,
            enable_web: false,
            timeout: Duration::from_secs(150),
            python: if python.exists() {
                python
            } else {
                "python3".into()
            },
        }
    }
    pub(crate) fn wire_style(&self) -> ApiStyle {
        if self.api_style != ApiStyle::Auto {
            return self.api_style;
        }
        let id = self
            .model
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if id.starts_with("qwen") {
            ApiStyle::Qwen
        } else if id.starts_with("deepseek") {
            ApiStyle::DeepSeek
        } else {
            ApiStyle::OpenAi
        }
    }

    pub fn apply_env(&mut self) -> Result<()> {
        if let Ok(style) = std::env::var("PE_API_STYLE") {
            self.api_style = style.parse()?;
        }
        for (key, target) in [
            ("PE_TOOL_THINKING", &mut self.tool_thinking),
            ("PE_PRIMARY_THINKING", &mut self.primary_thinking),
            ("PE_AUDIT_THINKING", &mut self.audit_thinking),
            ("PE_REPAIR_THINKING", &mut self.repair_thinking),
            ("PE_REPAIR_THINKING", &mut self.report_repair_thinking),
        ] {
            if let Ok(v) = std::env::var(key) {
                *target = v.parse()?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct TurnRequest {
    #[serde(default = "turn_id")]
    pub id: String,
    pub question: String,
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub task: Task,
    pub limit: Option<usize>,
    pub online: Option<bool>,
    #[serde(default)]
    pub read_only: bool,
    /// A server can supply its own explicit attachment scope, including an empty one.
    #[serde(default)]
    pub explicit_scope: bool,
}
pub fn turn_id() -> String {
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!(
        "{}-{}-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
impl TurnRequest {
    pub fn new(id: impl Into<String>, question: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            question: question.into(),
            files: vec![],
            task: Task::Auto,
            limit: None,
            online: None,
            read_only: false,
            explicit_scope: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    /// One edit followed by a deterministic check. Never a publication grant.
    LocallyRechecked,
    /// All original objections were resolved. This is not approval of the whole answer.
    RevisionChecked,
    Partial,
    Pending,
    ReviewedWithIssues,
    Failed,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ModelFailure {
    Interrupted,
    AccessDenied,
    RateLimited,
    InsufficientBalance,
    ContextLength,
    ModelNotFound,
    InvalidRequest,
    InvalidResponse,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedReport {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub draft: bool,
    pub path: String,
    pub sha256: String,
    pub bytes: usize,
}

/// Private receipt of a delivery guard. Keep the triggering markers and
/// original hash, never the rejected body or reasoning.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeliveryGuard {
    pub original_sha256: String,
    pub triggers: Vec<pe_verify::Finding>,
    pub recovered: bool,
}

/// Retain the identity and local findings of a withheld answer, never its prose.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WithheldWorkbook {
    /// Only source coordinates, never the original draft or the reviewer's claims.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cell_anchors: Vec<String>,
    /// Set only on an exact, independently confirmed and locally rechecked excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_sha256: Option<String>,
    pub draft_sha256: String,
    pub blockers: Vec<pe_verify::Finding>,
}

impl From<&VerifyReport> for WithheldWorkbook {
    fn from(check: &VerifyReport) -> Self {
        Self {
            cell_anchors: Vec::new(),
            confirmed_sha256: None,
            draft_sha256: check.draft_sha256.clone(),
            blockers: check.blocking_issues.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub id: String,
    pub question: String,
    pub text: String,
    pub status: Status,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_failure: Option<ModelFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_http_status: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_guard: Option<DeliveryGuard>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub withheld_workbook: Option<WithheldWorkbook>,
    /// Exact, user-visible analysis retained with a warning. Never a release
    /// receipt, and never inferred for older deliveries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_workbook_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub discarded_workbook_revisions: Vec<WithheldWorkbook>,
    pub model: String,
    pub timing: TurnTiming,
    pub prompt_cache_hit_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_delivery_ms: Option<u64>,
    pub sources: Vec<Receipt>,
    /// Local provenance of the excerpts included in the primary request.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_sources: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub citation_versions: std::collections::BTreeMap<String, u32>,
    pub audit: Vec<AuditVerdict>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision_check: Option<RevisionCheck>,
    /// Identifies the text discussed by the latest review, even if a later
    /// revision was applied and cannot inherit its predecessor’s approval.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reviewed_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub views: Vec<pe_verify::views::View>,
    /// Malformed suggestions are observable without recording untrusted prose.
    #[serde(default)]
    pub skipped_views: usize,
    pub verification: VerifyReport,
    #[serde(default)]
    pub report_requested: bool,
    pub report: Option<SavedReport>,
}

/// Only verified answers can be reused as evidence or published. Displaying
/// a qualified answer does not grant that permission. Locally approved lookups have an
/// empty audit array and explicitly record their eligibility.
pub fn released_answer(out: &serde_json::Value) -> Option<&str> {
    let check = &out["verification"];
    let text = out["text"].as_str()?;
    let edited = ["compression_calls", "repair_calls"]
        .iter()
        .any(|&k| out["timing"][k].as_u64().is_some_and(|n| n > 0));
    if out["status"] != "completed"
        || out["report"]["draft"] == true
        || !out["withheld_workbook"].is_null()
        || !out["revision_check"].is_null()
        || !pe_verify::readable_body(text)
        || (out["report_requested"] == true && !out["report"].is_object())
        || !check["blocking_issues"].as_array()?.is_empty()
        || check["draft_sha256"].as_str()? != pe_verify::publish::hash(text.as_bytes())
    {
        return None;
    }
    match out["audit"].as_array()?.last() {
        Some(last)
            if last["status"] == "Approved"
                && (!edited && out["reviewed_sha256"].is_null()
                    || out["reviewed_sha256"] == check["draft_sha256"]) =>
        {
            Some(text)
        }
        None if !edited
            && check["can_skip_llm_audit"] == true
            && out["report_requested"] != true =>
        {
            Some(text)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum StreamEvent {
    /// Discard deltas from the interrupted attempt. None ends the retry indicator.
    ModelRetry {
        attempt: Option<u8>,
    },
    ThinkingDelta {
        phase: &'static str,
        text: String,
    },
    /// Live draft text. The complete verified text is carried by TurnDelivered.
    TextDelta {
        phase: &'static str,
        text: String,
    },
    ToolStart {
        id: String,
        name: String,
    },
    ToolEnd {
        id: String,
        name: String,
        ok: bool,
    },
    AuditStarted,
    AuditCompleted {
        verdict: AuditVerdict,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    AuditUpdated {
        id: String,
        status: Status,
        text: Option<String>,
        revised: bool,
        issues: Vec<String>,
    },
    TurnDelivered {
        id: String,
        status: Status,
        text: String,
    },
}

#[derive(Clone)]
struct Runtime {
    config: Arc<AgentConfig>,
    client: reqwest::Client,
    tools: Arc<tools::Tools>,
}
pub struct ResearchAgent {
    runtime: Runtime,
}
impl ResearchAgent {
    pub fn open(mut config: AgentConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.root)?;
        config.root = config.root.canonicalize()?;
        let tools = Arc::new(tools::Tools::open(&config)?);
        let mut client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(config.timeout);
        if config.local_qwen4.as_ref().is_some_and(|q| !q.is_autodl()) {
            client = client.no_proxy();
        }
        let client = client.build()?;
        pe_verify::initialize();
        Ok(Self {
            runtime: Runtime {
                config: Arc::new(config),
                client,
                tools,
            },
        })
    }
    /// Only the host chooses files to import. Model-supplied paths never enter this API.
    pub fn import(&mut self, file: impl AsRef<Path>) -> Result<String> {
        self.runtime.tools.import(file.as_ref())
    }
    pub fn history(&self) -> Result<Vec<serde_json::Value>> {
        self.runtime.tools.history()
    }
    pub async fn turn(
        &mut self,
        req: TurnRequest,
        cancel: CancellationToken,
        events: EventSink,
    ) -> Result<TurnOutcome> {
        pipeline::run(&self.runtime, req, cancel, events).await
    }
    /// Compatibility for hosts which used to drain a second delivery queue.
    pub async fn finish_background(&mut self) -> Result<()> {
        Ok(())
    }
}
