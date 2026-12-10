//! Native, streaming investment research. Each agent owns one ordered session.
mod llm;
mod pdf;
mod pipeline;
mod prompts;
mod tools;
mod web;
mod workbook;

use anyhow::{bail, Context, Result};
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

#[derive(Clone)]
pub struct AgentConfig {
    pub root: PathBuf,
    pub project: String,
    pub session: String,
    /// Full chat/completions endpoint. Only this endpoint receives the model key.
    pub endpoint: String,
    pub model: String,
    pub api_key: Option<String>,
    pub tool_thinking: ThinkingLevel,
    pub primary_thinking: ThinkingLevel,
    pub audit_thinking: ThinkingLevel,
    pub repair_thinking: ThinkingLevel,
    pub async_chat_audit: bool,
    pub enable_web: bool,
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
    use serde_json::json;
    let mut book = pe_excel::Workbook::open(path)?;
    let mut data = workbook::run("workbook_query", query, Some(&book))?;
    let Some(cells) = data["cells"].as_array_mut() else {
        return Ok(data);
    };
    let targets = cells
        .iter()
        .filter(|cell| cell["formula"].is_string())
        .map(|cell| {
            cell["cell"]
                .as_str()
                .context("单元格无地址")?
                .parse()
                .map_err(anyhow::Error::msg)
        })
        .collect::<Result<Vec<pe_core::CellRef>>>()?;
    if targets.is_empty() {
        return Ok(data);
    }
    let result = book.calculate(&targets);
    for (cell, calculated) in cells
        .iter_mut()
        .filter(|cell| cell["formula"].is_string())
        .zip(result.targets)
    {
        cell["cachedValue"] = cell["value"].clone();
        cell["reliable"] = json!(calculated.reliable);
        if let Some(value) = calculated.after_value {
            cell["value"] = json!(value.text());
            let addr = calculated.cell;
            book.sheets
                .get_mut(&addr.sheet)
                .and_then(|s| s.cells.get_mut(&addr.coord))
                .context("公式单元格缺失")?
                .value = value;
            cell["display"] = json!(
                book.fact(&addr)
                    .context("缺少单元格显示格式")?
                    .display_value
            );
        } else {
            cell["value"] = serde_json::Value::Null;
            cell["display"] = json!("无法可靠计算");
        }
    }
    Ok(data)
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
            session: session.into(),
            endpoint: "https://api.deepseek.com/chat/completions".into(),
            model: "deepseek-flash".into(),
            api_key: None,
            tool_thinking: ThinkingLevel::Off,
            primary_thinking: ThinkingLevel::Off,
            audit_thinking: ThinkingLevel::Low,
            repair_thinking: ThinkingLevel::Low,
            async_chat_audit: false,
            enable_web: false,
            timeout: Duration::from_secs(150),
            python: if python.exists() {
                python
            } else {
                "python3".into()
            },
        }
    }
    pub fn apply_env(&mut self) -> Result<()> {
        for (key, target) in [
            ("PE_TOOL_THINKING", &mut self.tool_thinking),
            ("PE_PRIMARY_THINKING", &mut self.primary_thinking),
            ("PE_AUDIT_THINKING", &mut self.audit_thinking),
            ("PE_REPAIR_THINKING", &mut self.repair_thinking),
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
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    Partial,
    Pending,
    ReviewedWithIssues,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SavedReport {
    pub path: String,
    pub sha256: String,
    pub bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub id: String,
    pub question: String,
    pub text: String,
    pub status: Status,
    pub reason: String,
    pub model: String,
    pub timing: TurnTiming,
    pub prompt_cache_hit_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_delivery_ms: Option<u64>,
    pub sources: Vec<Receipt>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub citation_versions: std::collections::BTreeMap<String, u32>,
    pub audit: Vec<AuditVerdict>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub review_issues: Vec<String>,
    pub verification: VerifyReport,
    pub report: Option<SavedReport>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum StreamEvent {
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
    background: tokio::task::JoinSet<Result<()>>,
}
impl Drop for ResearchAgent {
    fn drop(&mut self) {
        self.background.detach_all();
    }
}
impl ResearchAgent {
    pub fn open(mut config: AgentConfig) -> Result<Self> {
        std::fs::create_dir_all(&config.root)?;
        config.root = config.root.canonicalize()?;
        let tools = Arc::new(tools::Tools::open(&config)?);
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(config.timeout)
            .build()?;
        pe_verify::initialize();
        Ok(Self {
            runtime: Runtime {
                config: Arc::new(config),
                client,
                tools,
            },
            background: Default::default(),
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
        pipeline::run(&self.runtime, req, cancel, events, &mut self.background).await
    }
    pub async fn finish_background(&mut self) -> Result<()> {
        while let Some(done) = self.background.join_next().await {
            done??;
        }
        Ok(())
    }
}
