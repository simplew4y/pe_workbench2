#[allow(dead_code)]
#[path = "../../pe-agent/tests/support/mod.rs"]
mod support;
use anyhow::{Context, Result};
use pe_agent::CancellationToken;
use pe_server::{App, Config};
use reqwest::{Client, Response};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use support::{Mock, Script, APPROVE, REJECT};
use tokio::{net::TcpListener, sync::Notify, time::timeout};

#[path = "cases/business.rs"]
mod business_cases;
#[path = "cases/tracking.rs"]
mod tracking_cases;
struct Server {
    dir: tempfile::TempDir,
    base: String,
    http: Client,
    stop: CancellationToken,
    mock: Mock,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl Server {
    async fn start(scripts: Vec<Script>) -> Result<Self> {
        Self::configured(scripts, |_| {}).await
    }
    async fn configured(scripts: Vec<Script>, configure: impl FnOnce(&mut Config)) -> Result<Self> {
        let dir = support::root();
        let mock = Mock::new(scripts).await;
        let mut cfg = Config {
            data_dir: dir.path().join("service"),
            endpoint: mock.endpoint.clone(),
            enable_web: false,
            ..Config::default()
        };
        configure(&mut cfg);
        let a = App::open(cfg)?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let stop = CancellationToken::new();
        tokio::spawn(a.serve(listener, stop.clone()));
        let http = Client::builder().no_proxy().build()?;
        Ok(Self {
            dir,
            base,
            http,
            stop,
            mock,
        })
    }
    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
    async fn get(&self, path: &str) -> Result<Value> {
        Ok(self
            .http
            .get(self.url(path))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn post(&self, path: &str, body: Value) -> Result<Response> {
        Ok(self.http.post(self.url(path)).json(&body).send().await?)
    }
    async fn session(&self) -> Result<String> {
        let s: Value = self
            .post("/api/sessions", json!({}))
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(s["id"].as_str().context("session")?.to_owned())
    }
    async fn send(&self, s: &str, q: &str) -> Result<Value> {
        let r = self
            .post(&format!("/api/sessions/{s}/messages"), json!({"text":q}))
            .await?;
        assert_eq!(r.status(), 202);
        Ok(r.json().await?)
    }
    async fn state(&self, s: &str) -> Result<Value> {
        self.get(&format!("/api/sessions/{s}/state")).await
    }
    async fn upload(&self, n: &str, bytes: Vec<u8>) -> Result<Value> {
        Ok(self
            .http
            .post(self.url("/api/upload"))
            .header("Content-Type", "application/octet-stream")
            .header(
                "X-File-Name",
                url::form_urlencoded::byte_serialize(n.as_bytes())
                    .collect::<String>()
                    .replace('+', "%20"),
            )
            .body(bytes)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn events(&self, s: Option<&str>) -> Result<Events> {
        let path = s.map_or("/api/events".into(), |s| {
            format!("/api/sessions/{s}/events")
        });
        let response = self
            .http
            .get(self.url(&path))
            .send()
            .await?
            .error_for_status()?;
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let mut e = Events {
            response,
            buf: vec![],
        };
        if s.is_some() {
            assert_eq!(e.next().await?["type"], "snapshot");
        }
        Ok(e)
    }
    fn root(&self) -> PathBuf {
        self.dir.path().join("service/projects/default")
    }
}
struct Events {
    response: Response,
    buf: Vec<u8>,
}
impl Events {
    async fn next(&mut self) -> Result<Value> {
        timeout(Duration::from_secs(7), async {
            loop {
                while let Some(i) = self.buf.windows(2).position(|x| x == b"\n\n") {
                    let frame: Vec<_> = self.buf.drain(..i + 2).collect();
                    let s = std::str::from_utf8(&frame)?;
                    if let Some(rest) = s.strip_prefix("data: ") {
                        return Ok(serde_json::from_str(rest.trim())?);
                    }
                }
                self.buf
                    .extend_from_slice(&self.response.chunk().await?.context("SSE 已关闭")?);
            }
        })
        .await?
    }
    async fn until(&mut self, t: &str) -> Result<Value> {
        loop {
            let e = self.next().await?;
            if e["type"] == t {
                return Ok(e);
            }
        }
    }
}
fn hold(text: &str) -> (Script, Arc<Notify>) {
    let gate = Arc::new(Notify::new());
    let mut s = Script::text(text);
    s.hold = Some(gate.clone());
    (s, gate)
}
fn pdf() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../pe-agent/tests/fixtures/brief.pdf")
}
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

#[tokio::test]
async fn static_boot_api_project_isolation_and_models() -> Result<()> {
    let a = Server::start(vec![]).await?;
    for (path, typ) in [
        ("/", "text/html"),
        ("/ui/bootstrap.js", "text/javascript"),
        ("/vendor/marked.umd.js", "text/javascript"),
    ] {
        let r = a.http.get(a.url(path)).send().await?;
        assert_eq!(r.status(), 200);
        assert!(r.headers()["content-type"].to_str()?.starts_with(typ));
        let date = r.headers()["date"].to_str()?;
        assert_eq!(date.len(), 29);
        chrono::DateTime::parse_from_rfc2822(date)?;
        assert!(!r.text().await?.is_empty());
    }
    for p in [
        "sessions",
        "materials",
        "approvals",
        "plans",
        "notifications",
    ] {
        assert_eq!(a.get(&format!("/api/{p}")).await?, json!([]));
    }
    assert!(a.get("/api/watch").await?["watch"].is_null());
    let trace = a.get("/api/trace/current").await?;
    assert_eq!(trace["entries"], json!([]));
    assert_eq!(trace["summary"]["total"], 0);
    let h = a.get("/api/health").await?;
    assert_eq!(h["backend"], "rust-pe-server");
    assert_eq!(h["asyncChatAudit"], true);
    assert_eq!(a.get("/api/projects").await?[0]["id"], "default");
    let r: Value = a
        .post("/api/projects", json!({"name":"独立项目"}))
        .await?
        .json()
        .await?;
    let p = r["id"].as_str().unwrap();
    let s = a.session().await?;
    assert_eq!(
        a.get(&format!("/api/sessions?project={p}")).await?,
        json!([])
    );
    assert_eq!(
        a.http
            .get(a.url(&format!("/api/sessions/{s}/state?project={p}")))
            .send()
            .await?
            .status(),
        404
    );
    let model: Value = a
        .post(
            &format!("/api/sessions/{s}/model"),
            json!({"thinkingLevel":"high"}),
        )
        .await?
        .json()
        .await?;
    assert_eq!(model["thinkingLevel"], "high");
    assert_eq!(
        a.post(
            &format!("/api/sessions/{s}/model"),
            json!({"model":"unknown"})
        )
        .await?
        .status(),
        400
    );
    assert_eq!(
        a.http
            .patch(a.url(&format!("/api/projects/{p}")))
            .json(&json!({"name":"改名"}))
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(
        a.http
            .delete(a.url(&format!("/api/projects/{p}")))
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(
        a.http
            .delete(a.url("/api/projects/default"))
            .send()
            .await?
            .status(),
        409
    );
    Ok(())
}

#[tokio::test]
async fn uploaded_versions_warmup_sse_previews_ranges_and_containment() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let mut ev = a.events(None).await?;
    let book = std::fs::read(support::book())?;
    let doc = std::fs::read(pdf())?;
    for (n, data, kind) in [
        ("投研.xlsx", book.as_slice(), "workbook"),
        ("brief.pdf", doc.as_slice(), "pdf"),
    ] {
        let rec = a.upload(n, data.to_vec()).await?;
        assert_eq!(rec["name"], n);
        assert_eq!(rec["versions"][0]["sha256"], sha(data));
        assert_eq!(
            ev.until("material.updated").await?["material"]["id"],
            rec["id"]
        );
        let parsed = ev.until("material.parsed").await?;
        assert_eq!(parsed["ok"], true, "{parsed}");
        let uri = format!("/api/materials/{n}/preview");
        let preview = a.get(&uri).await?;
        assert_eq!(preview["type"], kind);
        if kind == "pdf" {
            assert!(preview["pages"].as_u64().unwrap() > 0);
            assert!(preview["fileUrl"]
                .as_str()
                .unwrap()
                .starts_with("/api/file?"));
        } else {
            assert!(!preview["sheets"].as_array().unwrap().is_empty());
            assert!(!preview["rows"].as_array().unwrap().is_empty());
        }
    }
    let path = "/api/file?path=uploads%2Fbrief.pdf";
    let r = a
        .http
        .get(a.url(path))
        .header("Range", "bytes=0-7")
        .send()
        .await?;
    assert_eq!(r.status(), 206);
    assert_eq!(
        r.headers()["content-range"],
        format!("bytes 0-7/{}", doc.len())
    );
    assert_eq!(r.bytes().await?.as_ref(), &doc[..8]);
    assert_eq!(
        a.http
            .get(a.url(path))
            .header("Range", "bytes=999999999-")
            .send()
            .await?
            .status(),
        416
    );
    for bad in [
        "..%2F..%2Fetc%2Fpasswd",
        "uploads%2F..%2Fresearch.sqlite",
        "research.sqlite",
        "%2Fetc%2Fpasswd",
    ] {
        let r = a
            .http
            .get(a.url(&format!("/api/file?path={bad}")))
            .send()
            .await?;
        assert!(matches!(r.status().as_u16(), 400 | 403));
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            a.root().join("research.sqlite"),
            a.root().join("uploads/alias.pdf"),
        )?;
        assert_ne!(
            a.http
                .get(a.url("/api/file?path=uploads/alias.pdf"))
                .send()
                .await?
                .status(),
            200
        );
    }
    assert_eq!(
        a.http
            .post(a.url("/api/upload"))
            .header("Content-Type", "application/octet-stream")
            .header("X-File-Name", "..%2Fescape")
            .body("x")
            .send()
            .await?
            .status(),
        400
    );
    a.upload("note.txt", b"one".to_vec()).await?;
    let two = a.upload("note.txt", b"two".to_vec()).await?;
    assert_eq!(two["version"], 2);
    assert_eq!(
        a.get("/api/materials/note.txt/versions/1/preview").await?["text"],
        "one"
    );
    assert_eq!(
        a.http
            .delete(a.url("/api/materials/note.txt"))
            .send()
            .await?
            .status(),
        200
    );
    assert_eq!(
        a.http
            .get(a.url("/api/file?path=uploads/note.txt"))
            .send()
            .await?
            .status(),
        404
    );
    Ok(())
}

#[tokio::test]
async fn early_durable_delivery_utf16_offsets_then_async_approval() -> Result<()> {
    let (audit, gate) = hold(APPROVE);
    let a = Server::start(vec![Script::text("研📚应核对回款风险。"), audit]).await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    let ack = a.send(&s, "分析客户回款风险").await?;
    let started = e.until("turn.started").await?;
    assert_eq!(started["turnId"], ack["turnId"]);
    let mut draft = String::new();
    let pending = loop {
        let v = e.next().await?;
        match v["type"].as_str() {
            Some("assistant.draft_delta") => {
                assert_eq!(v["offset"], draft.encode_utf16().count());
                draft.push_str(v["delta"].as_str().unwrap());
            }
            Some("turn.delivered") => break v,
            x => assert_ne!(x, Some("turn.audit_updated")),
        }
    };
    assert_eq!(draft, "研📚应核对回款风险。");
    assert_eq!(pending["record"]["verificationStatus"], "async_pending");
    assert!(pending["record"]["timing"]["pendingDeliveryMs"].is_number());
    assert_eq!(
        a.state(&s).await?["messages"][1]["verificationStatus"],
        "async_pending"
    );
    gate.notify_one();
    let final_event = e.until("turn.audit_updated").await?;
    assert_eq!(final_event["status"], "reviewed");
    assert_eq!(final_event["revised"], false);
    let snap = a.state(&s).await?;
    let row = &snap["messages"][1];
    assert_eq!(row, &final_event["record"]);
    assert_eq!(row["timing"]["llmCalls"], 2);
    let h = pe_store::Store::reader(a.root().join("research.sqlite"))?
        .session_deliveries(&"default".into(), &s.as_str().into())?;
    assert_eq!(h[0]["status"], "completed");
    assert_eq!(h[0]["text"], row["text"]);
    assert_eq!(h[0]["timing"]["total_ms"], row["timing"]["totalMs"]);
    Ok(())
}

#[tokio::test]
async fn background_repair_reaudits_and_replaces_only_its_turn() -> Result<()> {
    let (audit, gate) = hold(REJECT);
    let a = Server::start(vec![
        Script::text("应核查回款。"),
        audit,
        Script::text("应核查回款和存货库龄。"),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    a.send(&s, "分析风险").await?;
    assert_eq!(
        e.until("turn.delivered").await?["record"]["text"],
        "应核查回款。"
    );
    gate.notify_one();
    let update = e.until("turn.audit_updated").await?;
    assert_eq!(update["revised"], true);
    assert_eq!(update["status"], "reviewed");
    assert_eq!(update["text"], "应核查回款和存货库龄。");
    assert_eq!(update["record"]["audit"], json!(["Rejected", "Approved"]));
    assert_eq!(a.mock.requests().len(), 4);
    let snap = a.state(&s).await?;
    assert_eq!(snap["messages"][1], update["record"]);
    assert!(!snap["messages"][1]["text"]
        .as_str()
        .unwrap()
        .contains("pass"));
    Ok(())
}

#[tokio::test]
async fn unavailable_and_repeated_rejections_are_durable_non_green() -> Result<()> {
    for (scripts, status) in [
        (
            vec![
                Script::text("核查账龄。"),
                Script::text(REJECT),
                Script::text("核查客户账龄。"),
                Script::text(REJECT),
            ],
            "needs_review",
        ),
        (
            vec![
                Script::text("核查账龄。"),
                Script::text("无效回执"),
                Script::truncated(),
            ],
            "unavailable",
        ),
        (
            vec![
                Script::text("核查账龄。"),
                Script::text(REJECT),
                Script::text("√0.0075=10%。"),
            ],
            "needs_review",
        ),
    ] {
        let a = Server::start(scripts).await?;
        let s = a.session().await?;
        let mut e = a.events(Some(&s)).await?;
        a.send(&s, "分析风险").await?;
        e.until("turn.delivered").await?;
        let u = e.until("turn.audit_updated").await?;
        assert_eq!(u["status"], status);
        assert!(!u["issues"].as_array().unwrap().is_empty());
        let row = &a.state(&s).await?["messages"][1];
        assert_eq!(row["verificationStatus"], status);
        assert_eq!(row["status"], "partial");
        assert_eq!(row["text"], "核查账龄。");
        assert_eq!(row["verificationIssues"], u["issues"]);
        assert_eq!(u["revised"], false);
        if status == "unavailable" {
            assert!(row["reason"]
                .as_str()
                .unwrap()
                .contains("finish_reason=length"));
        }
        assert!(!row["text"].as_str().unwrap().contains("issues"));
    }
    Ok(())
}

#[tokio::test]
async fn abort_then_publish_formal_report_only_after_approval_and_hash_readback() -> Result<()> {
    let (primary, gate) = hold("等待取消的长答复。");
    let (audit, release) = hold(APPROVE);
    let body = "本报告核查客户回款与账龄。";
    let a = Server::start(vec![
        primary,
        Script::calls(
            vec![("report_save", json!({"name":"研究报告.md","text":body}))],
            "暂存报告",
        ),
        audit,
    ])
    .await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    a.send(&s, "分析客户回款").await?;
    e.until("assistant.draft_delta").await?;
    assert_eq!(
        a.post(
            &format!("/api/sessions/{s}/messages"),
            json!({"text":"同会话第二轮"})
        )
        .await?
        .status(),
        409
    );
    assert_eq!(
        a.post(
            &format!("/api/sessions/{s}/model"),
            json!({"thinkingLevel":"low"})
        )
        .await?
        .status(),
        409
    );
    a.post(&format!("/api/sessions/{s}/abort"), json!({}))
        .await?
        .error_for_status()?;
    let cancelled = e.until("turn.delivered").await?;
    assert_eq!(cancelled["record"]["status"], "cancelled");
    assert_eq!(a.state(&s).await?["messages"][1]["status"], "cancelled");
    gate.notify_one();
    a.send(&s, "请生成并保存正式研究报告到 exports/研究报告.md。")
        .await?;
    e.until("turn.verifying").await?;
    assert!(a
        .get("/api/materials")
        .await?
        .as_array()
        .unwrap()
        .is_empty());
    assert!(a.state(&s).await?["streaming"].as_bool().unwrap());
    release.notify_one();
    let d = e.until("turn.delivered").await?;
    assert_eq!(d["record"]["verificationStatus"], "reviewed", "{d}");
    let rep = &d["record"]["report"];
    let path = rep["path"].as_str().context("没有正式报告")?;
    assert!(path.starts_with("exports/"));
    let bytes = a
        .http
        .get(a.url("/api/file"))
        .query(&[("path", path)])
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    assert_eq!(bytes.as_ref(), body.as_bytes());
    assert_eq!(std::fs::read(a.root().join(path))?, bytes.as_ref());
    assert_eq!(rep["sha256"], sha(&bytes));
    assert_eq!(a.get("/api/materials").await?[0]["relPath"], path);
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn real_frontend_initial_load_submit_revision_and_cited_preview() -> Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let facts="甲公司2024年营业收入100亿元（[甲公司经营简表.xlsx]IS!B2）。见 brief.pdf 物理页1 及[公告](https://www1.hkexnews.hk/listedco/listconews/sehk/2025/0408/2025040800668_c.pdf)。";
    let initial = format!("应核对客户回款。{facts}");
    let corrected = format!("应核对客户回款和存货库龄。{facts}");
    let (audit, gate) = hold(REJECT);
    let a = Server::start(vec![
        Script::calls(
            vec![
                (
                    "pdf_read",
                    json!({"file":"brief.pdf","mode":"page","page":1}),
                ),
                (
                    "workbook_query",
                    json!({"file":"甲公司经营简表.xlsx","mode":"range","address":"IS!B2"}),
                ),
                ("text_read", json!({"file":"来源.txt"})),
            ],
            "读取附件",
        ),
        Script::text(&initial),
        audit,
        Script::text(&corrected),
        Script::text(APPROVE),
    ])
    .await?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/browser.mjs");
    let mut child = tokio::process::Command::new("node")
        .arg(script)
        .arg(&a.base)
        .arg(pdf())
        .arg(support::book())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let mut out = BufReader::new(child.stdout.take().unwrap()).lines();
    let got = timeout(Duration::from_secs(35), out.next_line()).await??;
    anyhow::ensure!(
        got.as_deref() == Some("pending visible"),
        "浏览器未看到待审首稿: {got:?}"
    );
    gate.notify_one();
    let exit = timeout(Duration::from_secs(40), child.wait()).await??;
    anyhow::ensure!(exit.success(), "真实浏览器退出 {exit}");
    Ok(())
}

#[tokio::test]
async fn earlier_audit_update_preserves_an_active_followup_and_its_draft() -> Result<()> {
    let (review, first_gate) = hold(APPROVE);
    let (reply, second_gate) = hold("第二轮继续分析回款。");
    let a = Server::start(vec![
        Script::text("第一轮关注回款。"),
        review,
        reply,
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    let first = a.send(&s, "分析回款风险").await?;
    e.until("turn.delivered").await?;
    timeout(Duration::from_secs(3), async {
        while a.mock.requests().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let second = a.send(&s, "继续上一题").await?;
    e.until("assistant.draft_delta").await?;
    first_gate.notify_one();
    assert_eq!(
        e.until("turn.audit_updated").await?["turnId"],
        first["turnId"]
    );
    let state = a.state(&s).await?;
    assert_eq!(state["activeTurnId"], second["turnId"]);
    assert_eq!(state["messages"][1]["verificationStatus"], "reviewed");
    assert_eq!(state["messages"][3]["draftText"], "第二");
    assert!(a.mock.requests()[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["role"] == "assistant" && m["content"] == "第一轮关注回款。"));
    second_gate.notify_one();
    e.until("turn.delivered").await?;
    assert_eq!(
        e.until("turn.audit_updated").await?["turnId"],
        second["turnId"]
    );
    Ok(())
}
#[tokio::test]
async fn restart_recovers_interrupted_review_as_unavailable_without_model_calls() -> Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let dir = support::root();
    let (review, gate) = hold(APPROVE);
    let mock = Mock::new(vec![Script::text("已核对原始账龄资料。"), review]).await;
    let launch = || async {
        let mut child = tokio::process::Command::new(env!("CARGO_BIN_EXE_pe-server"))
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                "0",
                "--endpoint",
                &mock.endpoint,
                "--enable-web",
                "0",
                "--data-dir",
            ])
            .arg(dir.path())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        let ready = timeout(
            Duration::from_secs(5),
            BufReader::new(child.stdout.take().unwrap())
                .lines()
                .next_line(),
        )
        .await??
        .context("服务启动失败")?;
        Ok::<_, anyhow::Error>((
            child,
            ready
                .strip_prefix("PE Workbench ")
                .context("启动地址无效")?
                .to_owned(),
        ))
    };
    let http = Client::builder().no_proxy().build()?;
    let (mut process, base) = launch().await?;
    let s: Value = http
        .post(format!("{base}/api/sessions"))
        .send()
        .await?
        .json()
        .await?;
    let s = s["id"].as_str().unwrap();
    let response = http
        .get(format!("{base}/api/sessions/{s}/events"))
        .send()
        .await?;
    let mut e = Events {
        response,
        buf: vec![],
    };
    e.until("snapshot").await?;
    http.post(format!("{base}/api/sessions/{s}/messages"))
        .json(&json!({"text":"分析账龄风险"}))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(
        e.until("turn.delivered").await?["verificationStatus"],
        "async_pending"
    );
    timeout(Duration::from_secs(3), async {
        while mock.requests().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    process.kill().await?;
    drop(e);
    gate.notify_one();
    let (mut restored, new_base) = launch().await?;
    let snapshot: Value = http
        .get(format!("{new_base}/api/sessions/{s}/state"))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let final_row = &snapshot["messages"][1];
    assert_eq!(final_row["verificationStatus"], "unavailable");
    assert_eq!(final_row["text"], "已核对原始账龄资料。");
    assert_eq!(final_row["status"], "partial");
    assert!(final_row["reason"].as_str().unwrap().contains("重启"));
    assert_eq!(mock.requests().len(), 2);
    restored.kill().await?;
    Ok(())
}
