use anyhow::{bail, ensure, Context, Result};
use pe_agent::{AgentConfig, CancellationToken, EventSink, ResearchAgent, TurnRequest};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};

const HELP:&str="pe-cli MANIFEST.json\npe-cli --question 问题 --directory 项目目录 [--project 项目标识] [--session 会话标识] [--id 轮次标识] [--file 原附件]...\n\nPE_LLM_ENDPOINT 可指定本机模拟服务的完整 /chat/completions 地址。输出为逐行 JSON 事件，逐题遥测在项目目录 telemetry/。";
#[derive(Deserialize)]
struct Manifest {
    directory: PathBuf,
    project: String,
    session: String,
    #[serde(default)]
    materials: Vec<PathBuf>,
    turns: Vec<TurnRequest>,
    endpoint: Option<String>,
    async_chat_audit: Option<bool>,
    enable_web: Option<bool>,
}
fn read_options(args: Vec<String>) -> Result<Manifest> {
    if args.len() == 1 && !args[0].starts_with("--") {
        let file = fs::canonicalize(&args[0])?;
        let base = file.parent().unwrap();
        let mut m: Manifest = serde_json::from_reader(fs::File::open(&file)?)?;
        m.directory = base.join(m.directory);
        for file in &mut m.materials {
            *file = base.join(&*file);
        }
        return Ok(m);
    }
    let mut root = None;
    let mut question = None;
    let mut materials = Vec::new();
    let mut project = "research".to_owned();
    let mut session = "main".to_owned();
    let mut id = None;
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let v = args.next().with_context(|| format!("{flag} 缺少参数"))?;
        match flag.as_str() {
            "--question" => question = Some(v),
            "--directory" => root = Some(PathBuf::from(v)),
            "--project" => project = v,
            "--session" => session = v,
            "--file" => materials.push(PathBuf::from(v)),
            "--id" => id = Some(v),
            _ => bail!("未知选项 {flag}"),
        }
    }
    let mut t = TurnRequest::new(
        id.unwrap_or_else(pe_agent::turn_id),
        question.context(HELP)?,
    );
    t.files = materials
        .iter()
        .map(|p| {
            p.file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
                .context("无效附件路径")
        })
        .collect::<Result<_>>()?;
    Ok(Manifest {
        directory: root.context(HELP)?,
        project,
        session,
        materials,
        turns: vec![t],
        endpoint: None,
        enable_web: None,
        async_chat_audit: None,
    })
}
fn write_telemetry(root: &Path, session: &str, row: &Value) -> Result<PathBuf> {
    let dir = root.join("telemetry");
    fs::create_dir_all(&dir)?;
    ensure!(
        dir.canonicalize()?.starts_with(root),
        "遥测目录超出项目根目录"
    );
    let digest =
        pe_verify::publish::hash(serde_json::to_string(&(session, &row["id"]))?.as_bytes());
    let path = dir.join(format!("{digest}.json"));
    let mut tmp = tempfile::NamedTempFile::new_in(&dir)?;
    serde_json::to_writer_pretty(&mut tmp, row)?;
    tmp.write_all(b"\n")?;
    tmp.as_file().sync_all()?;
    tmp.persist(&path)?;
    ensure!(
        serde_json::from_reader::<_, Value>(fs::File::open(&path)?)? == *row,
        "遥测回读不一致"
    );
    Ok(path)
}
#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<_> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let m = read_options(args)?;
    let mut cfg = AgentConfig::new(m.directory, &m.project, &m.session);
    cfg.apply_env()?;
    if let Some(url) = m.endpoint.or_else(|| env::var("PE_LLM_ENDPOINT").ok()) {
        cfg.endpoint = url;
    }
    let url = reqwest::Url::parse(&cfg.endpoint)?;
    let local = url.host_str().is_some_and(|h| {
        h == "localhost"
            || h == "[::1]"
            || h.parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(url.scheme() == "https" || local, "远程模型接口需要 HTTPS");
    if url.origin().ascii_serialization() == "https://api.deepseek.com" {
        cfg.api_key =
            Some(env::var("DEEPSEEK_API_KEY").context("官方接口需要宿主传入 DEEPSEEK_API_KEY")?);
    } else if !local {
        cfg.api_key = env::var("PE_LLM_API_KEY").ok();
    }
    cfg.async_chat_audit = m
        .async_chat_audit
        .unwrap_or_else(|| env::var("PE_ASYNC_CHAT_AUDIT").as_deref() == Ok("1"));
    cfg.enable_web = m
        .enable_web
        .unwrap_or_else(|| env::var("PE_ENABLE_WEB").as_deref() == Ok("1"));
    if let Some(p) = env::var_os("PYTHON_BIN") {
        cfg.python = p.into();
    }
    let root = cfg.root.clone();
    let mut agent = ResearchAgent::open(cfg)?;
    let root = root.canonicalize()?;
    for f in m.materials {
        agent.import(f)?;
    }
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            signal.cancel();
        }
    });
    let mut pending = BTreeSet::new();
    for turn in m.turns {
        let id = turn.id.clone();
        let events: EventSink = Arc::new(move |event| {
            let mut e = json!(event);
            e["turn_id"] = json!(id);
            let _ = writeln!(io::stdout().lock(), "{e}");
        });
        let out = agent.turn(turn, cancel.clone(), events).await?;
        let path = write_telemetry(&root, &m.session, &json!(out))?;
        println!(
            "{}",
            json!({"event":"telemetry","id":out.id,"status":out.status,"path":path,"total_ms":out.timing.total_ms})
        );
        if out.status == pe_agent::Status::Pending {
            pending.insert(out.id);
        }
    }
    agent.finish_background().await?;
    if !pending.is_empty() {
        for h in agent.history()? {
            if h["id"].as_str().is_some_and(|id| pending.contains(id)) {
                let path = write_telemetry(&root, &m.session, &h)?;
                println!(
                    "{}",
                    json!({"event":"telemetry","id":h["id"],"status":h["status"],"path":path,"total_ms":h["timing"]["total_ms"]})
                );
            }
        }
    }
    Ok(())
}
