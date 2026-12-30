mod approvals;
mod asr;
mod business;
mod chat;
mod desk_book;
mod desk_market;
mod desk_store;
mod materials;
mod plans;
mod store;
mod trace;
mod tracking;
mod tracking_dashboard;
mod tracking_disclosure;
mod tracking_events;
mod tracking_files;
mod tracking_model;
mod tracking_monitor;
mod transport;
mod watch;
mod workbook_copy;
use anyhow::{Context, Result};
use hyper::{
    body::Incoming, server::conn::http1, service::service_fn, Method, Request, StatusCode,
};
use hyper_util::rt::TokioIo;
use pe_agent::{CancellationToken, LocalQwen4};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    convert::Infallible,
    env,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tokio::{net::TcpListener, sync::broadcast, task::JoinSet};
use transport::{json_response, payload, Reply};
#[derive(Debug)]
struct ApiError(StatusCode, String);
impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for ApiError {}
fn problem(status: StatusCode, msg: impl Into<String>) -> anyhow::Error {
    ApiError(status, msg.into()).into()
}
fn bad(msg: &str) -> anyhow::Error {
    problem(StatusCode::BAD_REQUEST, msg)
}
fn missing(msg: &str) -> anyhow::Error {
    problem(StatusCode::NOT_FOUND, msg)
}
fn not_found() -> anyhow::Error {
    missing("项目、会话或文件不存在")
}
fn conflict(msg: &str) -> anyhow::Error {
    problem(StatusCode::CONFLICT, msg)
}
pub(crate) fn encode(s: &str) -> String {
    percent_encoding::utf8_percent_encode(s, percent_encoding::NON_ALPHANUMERIC).to_string()
}
pub struct Config {
    pub host: String,
    pub port: u16,
    pub data_dir: PathBuf,
    pub web_dir: PathBuf,
    pub model: String,
    pub api_style: pe_agent::ApiStyle,
    pub endpoint: String,
    pub api_key: Option<String>,
    pub qwen4: Option<LocalQwen4>,
    pub default_model: Option<String>,
    pub enable_web: bool,
    pub full_chat_review: bool,
    pub public_dns_fallback: bool,
    pub scheduler_interval_ms: u64,
    pub asr_enabled: bool,
    pub asr_api_base: Option<String>,
    pub asr_api_key: Option<String>,
}
impl Default for Config {
    fn default() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        Self {
            host: "127.0.0.1".into(),
            port: 8787,
            data_dir: root.join("data_rs"),
            web_dir: root.join("web"),
            model: "deepseek-flash".into(),
            api_style: pe_agent::ApiStyle::Auto,
            endpoint: "https://api.deepseek.com/chat/completions".into(),
            api_key: None,
            qwen4: None,
            default_model: None,
            public_dns_fallback: true,
            enable_web: true,
            full_chat_review: true,
            scheduler_interval_ms: 30000,
            asr_enabled: false,
            asr_api_base: None,
            asr_api_key: None,
        }
    }
}
impl Config {
    pub fn from_env_args(args: impl IntoIterator<Item = String>) -> Result<Self> {
        Self::parse(args, |name| env::var(name).ok())
    }

    fn parse(
        args: impl IntoIterator<Item = String>,
        get_env: impl Fn(&str) -> Option<String>,
    ) -> Result<Self> {
        let mut c = Self {
            qwen4: get_env("PE_QWEN4_BASE_URL")
                .filter(|s| !s.trim().is_empty())
                .map(|s| LocalQwen4::new(s.trim()))
                .transpose()?,
            ..Self::default()
        };
        let mut v = HashMap::new();
        for k in [
            "HOST",
            "PORT",
            "DATA_DIR",
            "WEB_DIR",
            "MODEL",
            "API_STYLE",
            "ENDPOINT",
            "ASYNC_CHAT_AUDIT",
            "FULL_CHAT_REVIEW",
            "ENABLE_WEB",
            "PUBLIC_DNS_FALLBACK",
            "SCHEDULER_INTERVAL_MS",
            "ASR_ENABLED",
            "ASR_API_BASE",
        ] {
            if let Some(value) = get_env(&format!("PE_{k}")) {
                v.insert(k.to_string(), value);
            }
        }
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let k = arg
                .strip_prefix("--")
                .context("需要 --参数 值")?
                .to_uppercase()
                .replace('-', "_");
            anyhow::ensure!(
                [
                    "HOST",
                    "PORT",
                    "DATA_DIR",
                    "WEB_DIR",
                    "MODEL",
                    "API_STYLE",
                    "ENDPOINT",
                    "ASYNC_CHAT_AUDIT",
                    "FULL_CHAT_REVIEW",
                    "ENABLE_WEB",
                    "PUBLIC_DNS_FALLBACK",
                    "SCHEDULER_INTERVAL_MS",
                    "ASR_ENABLED",
                    "ASR_API_BASE"
                ]
                .contains(&k.as_str()),
                "未知参数 {arg}"
            );
            v.insert(k, it.next().context("缺少参数值")?);
        }
        for (k, s) in v {
            match k.as_str() {
                "HOST" => c.host = s,
                "PORT" => c.port = s.parse()?,
                "DATA_DIR" => c.data_dir = s.into(),
                "WEB_DIR" => c.web_dir = s.into(),
                "MODEL" => c.model = s,
                "API_STYLE" => c.api_style = s.parse()?,
                "ENDPOINT" => c.endpoint = s,
                "SCHEDULER_INTERVAL_MS" => c.scheduler_interval_ms = s.parse()?,
                "ASR_API_BASE" => c.asr_api_base = Some(s),
                "ASYNC_CHAT_AUDIT"
                | "FULL_CHAT_REVIEW"
                | "ENABLE_WEB"
                | "PUBLIC_DNS_FALLBACK"
                | "ASR_ENABLED" => {
                    let b = match s.as_str() {
                        "1" => true,
                        "0" => false,
                        _ => anyhow::bail!("布尔配置使用 0 或 1"),
                    };
                    if k == "FULL_CHAT_REVIEW" {
                        c.full_chat_review = b;
                    } else if k == "ASR_ENABLED" {
                        c.asr_enabled = b;
                    } else if k == "PUBLIC_DNS_FALLBACK" {
                        c.public_dns_fallback = b
                    } else if k == "ENABLE_WEB" {
                        c.enable_web = b
                    }
                    // Keep accepting the legacy flag in existing startup scripts.
                    // Web requests always finish review inside the turn worker.
                }
                _ => unreachable!(),
            }
        }
        if c.asr_enabled {
            c.asr_api_key = get_env("PE_ASR_API_KEY");
        }
        let url = url::Url::parse(&c.endpoint)?;
        let key = |name: &str| get_env(name).filter(|value| !value.trim().is_empty());
        c.api_key = key("PE_API_KEY").or_else(|| {
            if url.origin().ascii_serialization() == "https://api.deepseek.com" {
                key("DEEPSEEK_API_KEY")
            } else {
                None
            }
        });
        if let Some(base) = key("AUTODL_BASE_URL") {
            anyhow::ensure!(
                c.qwen4.is_none(),
                "AUTODL_BASE_URL 与 PE_QWEN4_BASE_URL 只能配置一个"
            );
            c.qwen4 = Some(LocalQwen4::autodl(base.trim(), key("AUTODL_API_KEY"))?);
        }
        c.default_model = key("PE_DEFAULT_MODEL");
        anyhow::ensure!(
            c.default_model() == c.model
                || (c.qwen4.is_some() && c.default_model() == LocalQwen4::MODEL),
            "默认模型不可用"
        );
        Ok(c)
    }

    fn default_model(&self) -> &str {
        self.default_model.as_deref().unwrap_or(&self.model)
    }

    fn models(&self) -> Vec<Value> {
        let local = url::Url::parse(&self.endpoint)
            .ok()
            .and_then(|u| u.host_str().map(str::to_owned))
            .is_some_and(|h| matches!(h.as_str(), "localhost" | "127.0.0.1" | "[::1]"));
        let mut models = vec![json!({"id":self.model,"name":self.model, "local":local,
            "configured":local || self.api_key.is_some() || !self.endpoint.starts_with("https://api.deepseek.com/"),
            "thinkingLevels":chat::levels(&self.model)})];
        if let Some(qwen) = &self.qwen4 {
            let mut item = json!({
                "id":LocalQwen4::MODEL,"name":"Qwen4 35B A3B FP8","local":!qwen.is_autodl(),
                "thinkingLevels":chat::levels(LocalQwen4::MODEL),
                "contextWindow":LocalQwen4::CONTEXT,"maxTokens":qwen.output_limit(),
                "maxConcurrent":LocalQwen4::CONCURRENCY
            });
            if qwen.is_autodl() {
                item["maxInputTokens"] = json!(LocalQwen4::AUTODL_INPUT);
                item["maxThinkingTokens"] = json!(LocalQwen4::AUTODL_THINKING);
            }
            models.push(item);
        }
        models
    }
}

#[derive(Clone)]
struct Notice {
    project: String,
    session: Option<String>,
    data: Value,
}
type LiveMap = HashMap<(String, String), chat::Live>;
#[derive(Clone)]
pub struct App {
    config: Arc<Config>,
    _directory_lock: Arc<std::fs::File>,
    live: Arc<Mutex<LiveMap>>,
    bus: broadcast::Sender<Notice>,
    stop: CancellationToken,
    workers: tokio_util::task::TaskTracker,
    writes: Arc<Mutex<()>>,
    jobs: Arc<Mutex<HashMap<String, usize>>>,
}
impl App {
    pub fn open(mut c: Config) -> Result<Self> {
        anyhow::ensure!(
            c.qwen4.is_none() || c.model != LocalQwen4::MODEL,
            "本地 Qwen4 与默认模型 ID 重复"
        );
        anyhow::ensure!(c.scheduler_interval_ms > 0, "调度间隔必须为正数");
        if c.asr_enabled {
            asr::endpoint(&c)?;
        }
        std::fs::create_dir_all(&c.data_dir)?;
        c.data_dir = c.data_dir.canonicalize()?;
        c.web_dir = c.web_dir.canonicalize()?;
        let lock = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(c.data_dir.join(".pe-server.lock"))?;
        lock.try_lock()
            .context("数据目录正由另一个 Rust 服务使用")?;
        let a = Self {
            _directory_lock: Arc::new(lock),
            config: Arc::new(c),
            live: Default::default(),
            bus: broadcast::channel(512).0,
            writes: Default::default(),
            jobs: Default::default(),
            stop: CancellationToken::new(),
            workers: Default::default(),
        };
        store::init(&a)?;
        Ok(a)
    }
    fn emit(&self, p: &str, s: Option<&str>, data: Value) {
        let _ = self.bus.send(Notice {
            project: p.into(),
            session: s.map(str::to_owned),
            data,
        });
    }
    fn project(&self, id: &str) -> Result<PathBuf> {
        transport::name(id)?;
        store::project_path(self, id)
    }
    pub async fn serve(self, listener: TcpListener, shutdown: CancellationToken) -> Result<()> {
        let scheduler = tokio::spawn(business::scheduler(self.clone()));
        let mut conns = JoinSet::new();
        loop {
            tokio::select! {
                _ = shutdown.cancelled() => break,
                Some(result) = conns.join_next(), if !conns.is_empty() => { result?; },
                connection = listener.accept() => {
                    let (socket, _) = connection?;
                    let app = self.clone();
                    conns.spawn(app.connection(socket));
                }
            }
        }
        conns.abort_all();
        self.stop.cancel();
        scheduler.await?;
        while conns.join_next().await.is_some() {}
        self.workers.close();
        self.workers.wait().await;
        Ok(())
    }
    async fn connection(self, socket: tokio::net::TcpStream) {
        let local = socket.peer_addr().is_ok_and(|addr| addr.ip().is_loopback());
        let service = service_fn(move |request| {
            let app = self.clone();
            async move {
                let reply = app.route(request, local).await.unwrap_or_else(|e| {
                    let status = if let Some(api) = e.downcast_ref::<ApiError>() {
                        api.0
                    } else if e
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                    {
                        StatusCode::NOT_FOUND
                    } else {
                        StatusCode::INTERNAL_SERVER_ERROR
                    };
                    json_response(status, json!({"error":e.to_string()}))
                });
                Ok::<_, Infallible>(reply)
            }
        });
        if let Err(err) = http1::Builder::new()
            .serve_connection(TokioIo::new(socket), service)
            .await
        {
            if !err.is_incomplete_message() && !err.is_closed() {
                eprintln!("HTTP: {err}");
            }
        }
    }
    async fn route(&self, req: Request<Incoming>, local: bool) -> Result<Reply> {
        let (parts, body) = req.into_parts();
        let m = parts.method;
        let path = parts.uri.path();
        let pieces = path
            .strip_prefix('/')
            .ok_or_else(|| bad("无效路径"))?
            .split('/')
            .map(|s| {
                percent_encoding::percent_decode_str(s)
                    .decode_utf8()
                    .map(|v| v.into_owned())
                    .map_err(|_| bad("路径编码无效"))
            })
            .collect::<Result<Vec<_>>>()?;
        if pieces
            .iter()
            .any(|s| s.contains(['/', '\\', '\0']) || s == "." || s == "..")
        {
            return Err(bad("路径越界"));
        }
        let seg: Vec<_> = pieces.iter().map(String::as_str).collect();
        let desk = matches!(
            seg.as_slice(),
            ["api", "desk-book" | "desk-market" | "desk-store", ..]
        );
        if desk || (matches!(seg.as_slice(), ["api", "approvals", ..]) && m == Method::POST) {
            let host = parts
                .headers
                .get("host")
                .and_then(|s| s.to_str().ok())
                .unwrap_or("");
            let origin_ok = parts.headers.get("origin").is_none_or(|s| {
                s.to_str()
                    .ok()
                    .and_then(|o| url::Url::parse(o).ok())
                    .is_some_and(|u| {
                        matches!(u.scheme(), "http" | "https")
                            && u[url::Position::BeforeHost..url::Position::AfterPort] == *host
                    })
            });
            if (!local && (desk || seg.len() == 2)) || !origin_ok {
                return Err(problem(
                    StatusCode::FORBIDDEN,
                    "审批写入需要同源请求，创建入口限本机",
                ));
            }
        }
        let q: BTreeMap<_, _> =
            url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes())
                .into_owned()
                .collect();
        let project = q.get("project").map_or("default", String::as_str);
        let get = m == Method::GET;
        let post = m == Method::POST;
        let ok = |v| Ok(json_response(StatusCode::OK, v));
        match seg.as_slice() {
            ["api", "scenarios"] if post => {
                let result = pe_agent::calculate_scenario(payload(body).await?, true)
                    .map_err(|e| bad(&format!("请核对测算输入 {e}")))?;
                ok(result)
            }
            ["api", "health"] if get => ok(
                json!({"ok":true,"backend":"rust-pe-server","modelId":self.config.default_model(),"model":self.config.default_model(),"defaultThinkingLevel":chat::DEFAULT_THINKING_LEVEL,"models":self.config.models(),"copilotkitEnabled":false,"asyncChatAudit":false,"finalOnly":true}),
            ),
            ["api", "projects"] if get => ok(store::projects(self)?),
            ["api", "projects"] if post => ok(store::create(self, &payload(body).await?)?),
            ["api", "projects", id] if m == Method::PATCH => {
                ok(store::patch(self, id, &payload(body).await?)?)
            }
            ["api", "projects", id] if m == Method::DELETE => ok(store::delete(self, id)?),
            ["api", rest @ ..] => {
                let root = self.project(project)?;
                match rest {
                    ["desk-book", tail @ ..] => {
                        desk_book::route(self, project, &root, tail, &m, &q, body).await
                    }
                    ["desk-store", tail @ ..] => {
                        desk_store::route(self, project, &root, tail, &m, &q, body).await
                    }
                    ["desk-market", tail @ ..] => {
                        desk_market::route(self, project, &root, tail, &m, &q, body).await
                    }
                    ["events"] if get => transport::sse(self, project, None),
                    ["approvals" | "plans" | "watch" | "notifications" | "trace" | "trackings"
                    | "runs" | "monitors", ..] => {
                        let input = if get || m == Method::DELETE {
                            Value::Null
                        } else {
                            payload(body).await?
                        };
                        business::route(self, project, &root, rest, &m, &q, &input)
                    }

                    ["sessions"] if get => ok(store::sessions(&root)?),
                    ["sessions"] if post => {
                        ok(chat::create(self, project, &root, &payload(body).await?)?)
                    }
                    ["sessions", id, "state"] if get => ok(chat::snapshot(self, project, id)?),
                    ["sessions", id, "events"] if get => transport::sse(self, project, Some(id)),
                    ["sessions", id, "messages"] if post => Ok(json_response(
                        StatusCode::ACCEPTED,
                        chat::submit(self, project, id, &root, payload(body).await?)?,
                    )),
                    ["sessions", id, "abort"] if post => ok(chat::abort_turn(
                        self,
                        project,
                        id,
                        &root,
                        q.get("turnId").map(String::as_str),
                    )?),
                    ["sessions", id, "model"] if post => ok(chat::model(
                        self,
                        project,
                        id,
                        &root,
                        &payload(body).await?,
                    )?),
                    ["upload"] if post => {
                        materials::upload(self, project, &root, &parts.headers, body).await
                    }
                    ["materials"] if get => ok(materials::list(&root, project)?),
                    ["materials", id] if get => ok(materials::record(&root, project, id)?),
                    ["materials", id] if m == Method::DELETE => {
                        ok(materials::delete(self, project, &root, id)?)
                    }
                    ["materials", id, "versions", version, "restore"] if post => {
                        ok(materials::restore(
                            self,
                            project,
                            &root,
                            id,
                            version.parse().map_err(|_| bad("版本号无效"))?,
                        )?)
                    }
                    ["materials", id, "asr"] if get || post => asr::route(
                        self,
                        project,
                        &root,
                        id,
                        None,
                        post,
                        if post {
                            payload(body).await?
                        } else {
                            Value::Null
                        },
                    ),
                    ["materials", id, "versions", v, "asr"] if get => asr::route(
                        self,
                        project,
                        &root,
                        id,
                        Some(v.parse().map_err(|_| bad("版本号无效"))?),
                        false,
                        Value::Null,
                    ),
                    ["materials", id, "versions", v, "asr", "content"] if get => asr::content(
                        self,
                        project,
                        &root,
                        id,
                        v.parse().map_err(|_| bad("版本号无效"))?,
                        q.get("format").map_or("txt", String::as_str),
                    ),
                    ["materials", id, "query"] if post => {
                        materials::inspect(
                            &root,
                            project,
                            id,
                            None,
                            "workbook",
                            &q,
                            payload(body).await?,
                        )
                        .await
                    }
                    ["materials", id, "pdf", "search"] if post => {
                        materials::inspect(
                            &root,
                            project,
                            id,
                            None,
                            "pdf",
                            &q,
                            payload(body).await?,
                        )
                        .await
                    }
                    ["materials", id, action @ ("pdf" | "workbook")] if get => {
                        materials::inspect(&root, project, id, None, action, &q, Value::Null).await
                    }
                    ["materials", id, "versions", v, action @ ("pdf" | "workbook")] if get => {
                        materials::inspect(
                            &root,
                            project,
                            id,
                            Some(v.parse().map_err(|_| bad("版本号无效"))?),
                            action,
                            &q,
                            Value::Null,
                        )
                        .await
                    }
                    ["materials", id, action] if get => {
                        materials::action(&root, project, id, None, action, &q, &parts.headers)
                            .await
                    }
                    ["materials", id, "versions", v, action] if get => {
                        materials::action(
                            &root,
                            project,
                            id,
                            Some(v.parse().map_err(|_| bad("版本号无效"))?),
                            action,
                            &q,
                            &parts.headers,
                        )
                        .await
                    }
                    ["file"] if get => {
                        let rel = q.get("path").ok_or_else(|| bad("缺少 path"))?;
                        if let Some(version) = q.get("version") {
                            let id = rel
                                .strip_prefix("uploads/")
                                .ok_or_else(|| bad("带版本文件需要 uploads 路径"))?;
                            transport::name(id)?;
                            let version = version.parse().map_err(|_| bad("版本号无效"))?;
                            return materials::action(
                                &root,
                                project,
                                id,
                                Some(version),
                                "file",
                                &q,
                                &parts.headers,
                            )
                            .await;
                        }
                        materials::public_file(&root, project, rel, &parts.headers).await
                    }
                    _ => Err(not_found()),
                }
            }
            _ if get => {
                let rel = if path == "/"
                    || matches!(seg.as_slice(),["sessions",id]|["sessions",id,""] if !id.is_empty())
                {
                    "index.html".into()
                } else {
                    pieces.join("/")
                };
                let local = transport::inside(&self.config.web_dir, &rel)?;
                transport::file(&local, &local, &parts.headers, false).await
            }
            _ => Err(not_found()),
        }
    }
}

#[cfg(test)]
mod endpoint_auth_tests {
    use super::Config;
    use anyhow::Result;

    #[test]
    fn full_chat_review_defaults_on_and_can_be_overridden() -> Result<()> {
        let legacy = |k: &str| (k == "PE_FULL_CHAT_REVIEW").then(|| "0".into());
        assert!(Config::parse([], |_| None)?.full_chat_review);
        assert!(!Config::parse([], legacy)?.full_chat_review);
        assert!(Config::parse(["--full-chat-review".into(), "1".into()], legacy)?.full_chat_review);
        assert!(Config::parse(["--full-chat-review".into(), "2".into()], legacy).is_err());
        Ok(())
    }

    #[test]
    fn autodl_config_keeps_the_primary_route_and_separates_keys() -> Result<()> {
        let env = |k: &str| match k {
            "AUTODL_BASE_URL" => Some("https://gateway.example/llm/v1/".into()),
            "AUTODL_API_KEY" => Some("autodl-test-key".into()),
            "DEEPSEEK_API_KEY" => Some("primary-test-key".into()),
            "PE_DEFAULT_MODEL" => Some(super::LocalQwen4::MODEL.into()),
            _ => None,
        };
        let cfg = Config::parse([], env)?;
        assert_eq!(cfg.default_model(), super::LocalQwen4::MODEL);
        assert_eq!(cfg.api_key.as_deref(), Some("primary-test-key"));
        let mut agent = pe_agent::AgentConfig::new(&cfg.data_dir, "test", "test");
        cfg.qwen4.as_ref().unwrap().configure(&mut agent)?;
        assert_eq!(
            agent.endpoint,
            "https://gateway.example/llm/v1/chat/completions"
        );
        assert_eq!(agent.api_key.as_deref(), Some("autodl-test-key"));
        let models = cfg.models();
        assert_eq!(models[0]["id"], "deepseek-flash");
        assert_eq!(models[1]["maxInputTokens"], 491520);
        assert_eq!(models[1]["maxTokens"], 32768);
        assert!(!serde_json::to_string(&models)?.contains("test-key"));
        for (name, value) in [
            ("AUTODL_BASE_URL", "http://example.com/v1"),
            ("AUTODL_API_KEY", ""),
            ("PE_QWEN4_BASE_URL", "http://127.0.0.1:8008/v1"),
            ("PE_DEFAULT_MODEL", "unknown"),
        ] {
            assert!(Config::parse([], |k| if k == name {
                Some(value.into())
            } else {
                env(k)
            })
            .is_err());
        }
        Ok(())
    }

    #[test]
    fn custom_endpoint_never_inherits_the_official_key() -> Result<()> {
        let official_env = |name: &str| match name {
            "PE_API_KEY" => Some(String::new()),
            "DEEPSEEK_API_KEY" => Some("official-test-value".into()),
            _ => None,
        };
        assert_eq!(
            Config::parse([], official_env)?.api_key.as_deref(),
            Some("official-test-value")
        );
        for endpoint in [
            "https://gateway.example/v1/chat/completions",
            "https://api.deepseek.com.example/chat/completions",
            "https://api.deepseek.com:8443/chat/completions",
            "http://api.deepseek.com/chat/completions",
        ] {
            let args = ["--endpoint".into(), endpoint.into()];
            assert!(
                Config::parse(args, official_env)?.api_key.is_none(),
                "{endpoint}"
            );
        }
        Ok(())
    }

    #[test]
    fn public_dns_fallback_is_independent_of_the_web_switch() -> Result<()> {
        let disabled = |k: &str| (k == "PE_PUBLIC_DNS_FALLBACK").then(|| "0".to_owned());
        let c = Config::parse([], disabled)?;
        assert!(c.enable_web && !c.public_dns_fallback);
        assert!(
            Config::parse(["--public-dns-fallback".into(), "1".into()], disabled)?
                .public_dns_fallback
        );
        assert!(Config::parse(["--public-dns-fallback".into(), "other".into()], disabled).is_err());
        Ok(())
    }

    #[test]
    fn explicit_key_is_used_for_the_configured_endpoint() -> Result<()> {
        let endpoint = "https://gateway.example/v1/chat/completions";
        let gateway_env = |name: &str| match name {
            "PE_ENDPOINT" => Some(endpoint.into()),
            "PE_API_KEY" => Some("gateway-test-value".into()),
            "DEEPSEEK_API_KEY" => panic!("the explicit key takes precedence"),
            _ => None,
        };
        let config = Config::parse([], gateway_env)?;
        assert_eq!(config.endpoint, endpoint);
        assert_eq!(config.api_key.as_deref(), Some("gateway-test-value"));
        let args = ["--endpoint".into(), Config::default().endpoint];
        assert_eq!(
            Config::parse(args, gateway_env)?.api_key.as_deref(),
            Some("gateway-test-value")
        );
        Ok(())
    }
}
