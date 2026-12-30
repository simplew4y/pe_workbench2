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
#[path = "cases/models.rs"]
mod model_cases;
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
async fn attachment_first_request_follows_the_web_thinking_selection() -> Result<()> {
    // A pre-read attachment can be answered without calling any of the offered tools.
    let body = "还需要核对客户回款和账龄。";
    let a = Server::start(vec![
        Script::text(body),
        Script::text(APPROVE),
        Script::text(body),
        Script::text(APPROVE),
    ])
    .await?;
    let file = a
        .upload("book.xlsx", std::fs::read(support::book())?)
        .await?;
    let s = a.session().await?;
    let mut stream = a.events(Some(&s)).await?;
    // Use the new session default on upload, then opt out with the file inherited.
    for (level, attachments) in [(None, json!([file["relPath"]])), (Some("off"), json!([]))] {
        if let Some(level) = level {
            a.post(
                &format!("/api/sessions/{s}/model"),
                json!({"thinkingLevel":level}),
            )
            .await?
            .error_for_status()?;
        }
        a.post(
            &format!("/api/sessions/{s}/messages"),
            json!({"text":"概括回款风险。","attachments":attachments}),
        )
        .await?
        .error_for_status()?;
        let delivered = stream.until("turn.delivered").await?;
        assert_eq!(delivered["record"]["text"], body);
        assert_eq!(delivered["record"]["timing"]["primary_calls"], 1);
    }
    let requests = a.mock.requests();
    assert_eq!(requests.len(), 4);
    for [primary, audit] in requests.as_chunks::<2>().0 {
        assert!(primary["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["function"]["name"] == "workbook_query"));
        assert_eq!(audit["reasoning_effort"], "low");
    }
    assert_eq!(requests[0]["thinking"]["type"], "enabled");
    assert_eq!(requests[0]["reasoning_effort"], "high");
    assert_eq!(requests[2]["thinking"]["type"], "disabled");
    assert!(requests[2].get("reasoning_effort").is_none());
    Ok(())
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
    assert_eq!(h["defaultThinkingLevel"], "high");
    assert_eq!(h["asyncChatAudit"], false);
    assert_eq!(h["finalOnly"], true);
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
async fn no_provisional_text_in_events_database_or_snapshots() -> Result<()> {
    let (audit, gate) = hold(APPROVE);
    let a = Server::start(vec![Script::text("研📚应核对回款风险。"), audit]).await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    let ack = a.send(&s, "分析客户回款风险").await?;
    let started = e.until("turn.started").await?;
    assert_eq!(started["turnId"], ack["turnId"]);
    loop {
        let v = e.next().await?;
        assert!(!v.to_string().contains("研📚"));
        assert!(!matches!(
            v["type"].as_str(),
            Some(
                "assistant.draft_delta"
                    | "assistant.delta"
                    | "turn.delivered"
                    | "turn.audit_updated"
            )
        ));
        if v["type"] == "turn.verifying" {
            break;
        }
    }
    let during = a.state(&s).await?;
    assert_eq!(during["activeTurnId"], ack["turnId"]);
    assert_eq!(during["messages"][1]["status"], "pending");
    assert_eq!(during["messages"][1]["text"], "");
    assert!(during["messages"][1].get("draftText").is_none());
    assert!(!during.to_string().contains("研📚"));
    assert!(pe_store::Store::reader(a.root().join("research.sqlite"))?
        .session_deliveries(&"default".into(), &s.as_str().into())?
        .is_empty());
    gate.notify_one();
    let final_event = e.until("turn.delivered").await?;
    assert_eq!(final_event["record"]["text"], "研📚应核对回款风险。");
    assert_eq!(final_event["record"]["verificationStatus"], "reviewed");
    assert!(final_event["record"].get("audit").is_none());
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
async fn full_chat_review_binds_only_the_new_independent_verdict_to_the_repair() -> Result<()> {
    let question = "分析交货情况，说明尚需核实的事项。";
    let draft = "货物已经交付。";
    let revised = "运输记录只能说明已经发货，仍需核对客户签收凭据。";
    let first = r#"{"pass":false,"issues":["原稿混淆交付和发货"]}"#;
    let second = r#"{"pass":false,"issues":["没有提供所称的运输记录，请改写为待核事项"]}"#;
    for (verdict, status, expected) in [
        (Script::text(APPROVE), "reviewed", "Approved"),
        (Script::text(second), "needs_review", "Rejected"),
        (Script::truncated(), "unavailable", "Unavailable"),
    ] {
        let a = Server::start(vec![
            Script::text(draft),
            Script::text(first),
            Script::text(revised),
            verdict,
        ])
        .await?;
        let s = a.session().await?;
        let mut events = a.events(Some(&s)).await?;
        a.send(&s, question).await?;
        let row = &events.until("turn.delivered").await?["record"];
        assert_eq!(&a.state(&s).await?["messages"][1], row);
        assert_eq!(row["text"], revised);
        assert_eq!(row["verificationStatus"], status);
        assert_eq!(row["timing"]["revision_rounds"], 1);
        assert_eq!(row["timing"]["reconcile_calls"], 0);
        assert_eq!(row["timing"]["audit_rounds"], 2);
        let requests = a.mock.requests();
        assert_eq!(requests.len(), 4);
        let packet = |i: usize| {
            serde_json::from_str::<Value>(requests[i]["messages"][1]["content"].as_str().unwrap())
        };
        assert_eq!(packet(1)?["draft"], draft);
        assert_eq!(packet(2)?["draft"], draft);
        assert_eq!(packet(2)?["issues"][0], "原稿混淆交付和发货");
        let review = packet(3)?;
        assert_eq!(review["question"], question);
        assert_eq!(review["draft"], revised);
        assert_eq!(review["protocol"], packet(1)?["protocol"]);
        assert!(review["protocol"].is_string());
        assert!(requests[3]["tools"].is_null());
        assert!(!requests[3].to_string().contains("原稿混淆交付和发货"));
        assert!(!requests[3].to_string().contains(draft));

        let deliveries = pe_store::Store::reader(a.root().join("research.sqlite"))?
            .session_deliveries(&"default".into(), &s.as_str().into())?;
        assert_eq!(deliveries.len(), 1);
        let out = &deliveries[0];
        assert_eq!(out["audit"][0]["status"], "Rejected");
        assert_eq!(out["audit"][1]["status"], expected);
        assert_eq!(out["reviewed_sha256"], sha(revised.as_bytes()));
        assert_eq!(out["reviewed_sha256"], out["verification"]["draft_sha256"]);
        if status == "reviewed" {
            assert_eq!(row["status"], "completed");
            assert_eq!(row["verificationMethod"], "independent");
            assert!(row["reviewNotice"].is_null());
            assert_eq!(pe_agent::released_answer(out), Some(revised));
        } else {
            assert_eq!(row["status"], "partial");
            assert!(row["reviewNotice"].is_object());
            assert!(!row.to_string().contains("原稿混淆交付和发货"));
            if status == "needs_review" {
                assert!(row["reviewNotice"]
                    .to_string()
                    .contains("没有提供所称的运输记录"));
            }
            assert_eq!(pe_agent::released_answer(out), None);
        }
    }
    Ok(())
}

#[tokio::test]
async fn full_chat_review_rejects_a_new_local_error_before_reaudit() -> Result<()> {
    let original = "应核对成本与库存。";
    let erroneous = "推算比率为√0.0075=10%。";
    let a = Server::start(vec![
        Script::text(original),
        Script::text(REJECT),
        Script::text(erroneous),
        // No independent reviewer can override a deterministic arithmetic failure.
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut stream = a.events(Some(&s)).await?;
    a.send(&s, "分析存货风险。").await?;
    let row = &stream.until("turn.delivered").await?["record"];
    assert_eq!(row["status"], "partial");
    assert_eq!(row["verificationStatus"], "needs_review");
    assert_eq!(row["text"], original);
    assert!(!row.to_string().contains(erroneous));
    assert_eq!(row["timing"]["audit_rounds"], 1);
    assert_eq!(a.mock.requests().len(), 3);
    Ok(())
}

#[tokio::test]
async fn compressed_chat_delivers_only_the_audited_text_or_its_qualified_repair() -> Result<()> {
    let long = "原始长文，尚需核对回款。".repeat(8);
    let short = "应收款已经收齐。";
    let revised = "应收款已全额到账。";
    let incomplete =
        r#"{"checks":[{"id":1,"state":"open","quote":"已全额到账","reason":"仍缺少银行回单。"}]}"#;
    for (tail, expected, status) in [
        (vec![Script::text(APPROVE)], short, "reviewed"),
        (vec![Script::truncated()], short, "unavailable"),
        (
            vec![
                Script::text(r#"{"pass":false,"issues":["不能断定回款已收齐"]}"#),
                Script::text(revised),
                Script::text(incomplete),
            ],
            revised,
            "needs_review",
        ),
    ] {
        let mut scripts = vec![Script::text(&long), Script::text(short)];
        scripts.extend(tail);
        let count = scripts.len();
        let a = if status == "needs_review" {
            Server::configured(scripts, |c| c.full_chat_review = false).await?
        } else {
            Server::start(scripts).await?
        };
        let s = a.session().await?;
        let mut events = a.events(Some(&s)).await?;
        a.send(&s, "分析回款，限30字。").await?;
        let event = events.until("turn.delivered").await?;
        let row = &event["record"];
        assert_eq!(row["text"], expected);
        assert_eq!(row["verificationStatus"], status);
        assert_eq!(row["timing"]["compression_calls"], 1);
        assert_eq!(row["timing"]["audit_calls"], 1);
        assert_eq!(row["timing"]["llmCalls"], count);
        assert_eq!(&a.state(&s).await?["messages"][1], row);
        assert!(!row.to_string().contains("原始长文"));
        let requests = a.mock.requests();
        assert_eq!(requests.len(), count);
        let packet: Value =
            serde_json::from_str(requests[2]["messages"][1]["content"].as_str().unwrap())?;
        assert_eq!(packet["draft"], short);
        if status == "reviewed" {
            assert_eq!(row["verificationMethod"], "independent");
            assert_eq!(row["status"], "completed");
            assert!(row.get("reviewNotice").is_none());
        } else {
            assert_eq!(row["status"], "partial");
            let items = row["reviewNotice"]["items"].as_array().unwrap();
            assert_eq!(items.len(), 1);
            if status == "needs_review" {
                assert_eq!(items[0]["quotes"], json!(["已全额到账"]));
                assert_eq!(row["timing"]["repair_calls"], 1);
                assert_eq!(row["timing"]["reconcile_calls"], 1);
            }
        }
    }
    Ok(())
}

#[tokio::test]
async fn background_repair_publishes_one_qualified_answer_without_the_old_draft() -> Result<()> {
    let (check, gate) = hold(
        r#"{"checks":[{"id":1,"state":"fixed","quote":"存货库龄","reason":"已增加库龄核查。"}]}"#,
    );
    let a = Server::configured(
        vec![
            Script::text("应核查回款。"),
            Script::text(r#"{"pass":false,"issues":["遗漏存货核查"]}"#),
            Script::text("应核查回款和存货库龄。"),
            check,
        ],
        |c| c.full_chat_review = false,
    )
    .await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    a.send(&s, "分析风险").await?;
    e.until("turn.verifying").await?;
    timeout(Duration::from_secs(3), async {
        while a.mock.requests().len() < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(!a.state(&s).await?.to_string().contains("存货库龄"));
    assert!(!a.state(&s).await?.to_string().contains("应核查回款。"));
    gate.notify_one();
    let update = loop {
        let frame = e.next().await?;
        assert!(!frame.to_string().contains("应核查回款。"));
        assert!(!matches!(
            frame["type"].as_str(),
            Some("assistant.draft_delta" | "turn.audit_updated")
        ));
        if frame["type"] == "turn.delivered" {
            break frame;
        }
    };
    assert_eq!(update["record"]["text"], "应核查回款和存货库龄。");
    assert_eq!(update["record"]["verificationStatus"], "revision_checked");
    assert_eq!(update["record"]["status"], "revision_checked");
    assert_eq!(update["record"]["verificationMethod"], "targeted");
    assert_eq!(update["record"]["timing"]["llmCalls"], 4);
    assert_eq!(update["record"]["timing"]["reconcile_calls"], 1);
    assert_eq!(update["record"]["timing"]["revision_rounds"], 1);
    assert_eq!(update["record"]["timing"]["audit_rounds"], 1);
    assert!(update["record"].get("reviewNotice").is_none());
    assert_eq!(update["record"]["reason"], "AI 已逐项复核原有 1 项疑点");
    for s in [
        "遗漏存货核查",
        "已增加库龄核查",
        "request_sha256",
        "revision_check\"",
    ] {
        assert!(!update.to_string().contains(s));
    }
    let trace = a.get("/api/trace/current").await?;
    assert_eq!(trace["entries"].as_array().unwrap().len(), 1);
    assert_eq!(trace["entries"][0]["summary"], "");
    let db = rusqlite::Connection::open(a.root().join("research.sqlite"))?;
    assert_eq!(
        db.query_row(
            "SELECT count(*) FROM turn_events WHERE kind='research.delivery'",
            [],
            |r| r.get::<_, usize>(0)
        )?,
        1
    );
    assert_eq!(
        a.http
            .get(a.url(&format!(
                "/api/sessions/{s}/turns/{}/revision",
                update["turnId"].as_str().unwrap()
            )))
            .send()
            .await?
            .status(),
        404
    );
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
async fn unavailable_and_unresolved_revisions_are_durable_non_green() -> Result<()> {
    for (scripts, status, body, finding, legacy_check) in [
        (
            vec![
                Script::text("√0.0075=10%。"),
                Script::text(APPROVE),
                Script::text("核查客户账龄。"),
            ],
            "locally_rechecked",
            "核查客户账龄。",
            "已修正并通过本地复核",
            true,
        ),
        (
            vec![
                Script::text("核查账龄。"),
                Script::text(REJECT),
                Script::text("核查客户账龄。"),
                Script::text(
                    r#"{"checks":[{"id":1,"state":"open","quote":"客户账龄","reason":"仍未列出应收与存货余额。"}]}"#,
                ),
            ],
            "needs_review",
            "核查客户账龄。",
            "仍未列出应收与存货余额",
            true,
        ),
        (
            vec![
                Script::text("核查账龄。"),
                Script::text(REJECT),
                Script::text("核查客户账龄。"),
                Script::text(APPROVE),
            ],
            "unavailable",
            "核查客户账龄。",
            "逐项对应",
            true,
        ),
        (
            vec![Script::text("核查账龄。"), Script::text("无效回执")],
            "unavailable",
            "核查账龄。",
            "未收到有效的审校结果",
            false,
        ),
        (
            vec![
                Script::text("核查账龄。"),
                Script::text(REJECT),
                Script::text("√0.0075=10%。"),
            ],
            "needs_review",
            "核查账龄。",
            "遗漏应收和存货的剩余金额",
            false,
        ),
        (
            vec![
                Script::text("√0.0075=10%。"),
                Script::text(APPROVE),
                Script::truncated(),
            ],
            "needs_review",
            "√0.0075=10%。",
            "0.0075",
            false,
        ),
    ] {
        let count = scripts.len();
        let a = if legacy_check {
            Server::configured(scripts, |c| c.full_chat_review = false).await?
        } else {
            Server::start(scripts).await?
        };
        let s = a.session().await?;
        let mut e = a.events(Some(&s)).await?;
        a.send(&s, "分析风险").await?;
        let u = e.until("turn.delivered").await?;
        let row = &a.state(&s).await?["messages"][1];
        assert_eq!(row, &u["record"]);
        assert_eq!(row["verificationStatus"], status);
        assert_eq!(row["text"], body);
        if status == "locally_rechecked" {
            assert_eq!(row["status"], status);
            assert!(row["reviewNotice"].is_null());
            assert!(row["reason"].as_str().unwrap().contains(finding));
        } else {
            assert_eq!(row["status"], "partial");
            assert_eq!(row["reason"], row["reviewNotice"]["title"]);
            assert!(
                row["reviewNotice"]["items"].to_string().contains(finding),
                "{row}"
            );
        }
        assert_eq!(row["citations"], json!([]));
        assert_eq!(a.mock.requests().len(), count);
        assert!(row["report"].is_null() && row["researchViews"].is_null());
        if body != "核查账龄。" {
            assert!(!u.to_string().contains("核查账龄。"));
        }
        if body.contains('√') {
            assert!(!u.to_string().contains("遗漏应收"));
        }
        let trace = a.get("/api/trace/current").await?;
        assert_eq!(trace["entries"][0]["summary"], "");
        assert!(!trace.to_string().contains(body));
        if status == "locally_rechecked" {
            assert_eq!(trace["entries"][0]["reason"], row["reason"]);
            assert_eq!(trace["entries"][0]["title"], "研究答复已本地复核");
            assert!(!trace.to_string().contains("遗漏应收"));
        } else {
            assert!(!trace.to_string().contains(finding));
        }
        for private in ["无效回执", "issues", "draft_sha256", "reasoning_content"] {
            assert!(!u.to_string().contains(private), "{private} leaked in {u}");
            assert!(!trace.to_string().contains(private));
        }
    }
    Ok(())
}

#[tokio::test]
async fn review_reconnects_in_the_same_turn_and_retains_text_on_exhaustion() -> Result<()> {
    for restored in [true, false] {
        let body = "现金流波动还需要核对回款周期。";
        let a = Server::start(vec![
            Script::text(body),
            Script::disconnected(),
            Script::cut(),
            if restored {
                Script::text(APPROVE)
            } else {
                Script::disconnected()
            },
        ])
        .await?;
        let s = a.session().await?;
        let mut e = a.events(Some(&s)).await?;
        let id = a.send(&s, "分析现金流").await?["turnId"].clone();
        for n in 1..=2 {
            let retry = e.until("turn.retrying").await?;
            assert_eq!(retry["turnId"], id);
            assert_eq!(retry["attempt"], n);
            let state = a.state(&s).await?;
            assert_eq!(state["activeTurnId"], id);
            assert_eq!(state["messages"][1]["retrying"], n);
            assert_eq!(state["messages"][1]["text"], "");
            assert!(!state.to_string().contains("incomplete"));
        }
        let record = e.until("turn.delivered").await?["record"].clone();
        assert_eq!(record, a.state(&s).await?["messages"][1]);
        assert_eq!(record["text"], body);
        assert_eq!(record["timing"]["transport_retries"], 2);
        assert_eq!(record["timing"]["llmCalls"], 4);
        assert_eq!(record["timing"]["primary_calls"], 1);
        assert_eq!(record["timing"]["audit_calls"], 3);
        assert_eq!(a.mock.requests().len(), 4);
        if restored {
            assert_eq!(record["status"], "completed");
            assert!(record.get("reviewNotice").is_none());
        } else {
            assert_eq!(record["status"], "partial");
            assert_eq!(record["verificationStatus"], "unavailable");
            assert!(record["reviewNotice"].to_string().contains("自动重试两次"));
        }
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
    e.until("turn.started").await?;
    timeout(Duration::from_secs(3), async {
        while a.mock.requests().is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(!a.state(&s).await?.to_string().contains("等待取消"));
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
async fn real_frontend_reload_during_review_then_verified_answer_and_citations() -> Result<()> {
    use std::process::Stdio;
    use tokio::io::{AsyncBufReadExt, BufReader};
    let facts="甲公司2024年营业收入100亿元（[甲公司经营简表.xlsx]IS!B2）。见 brief.pdf 物理页1 及[公告](https://www1.hkexnews.hk/listedco/listconews/sehk/2025/0408/2025040800668_c.pdf)。应收口径见《来源.txt》L2–L3。";
    let corrected = format!("应核对客户回款和存货库龄。{facts}");
    let (audit, gate) = hold(
        r#"{"pass":true,"issues":[],"views":[
            {"id":0,"change":"提出","quote":"应核对客户回款和存货库龄"},
            {"id":0,"change":"提出","quote":"只存在于审校中的捏造结论"}
        ]}"#,
    );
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
                ("scenario_calc",json!({"kind":"dcf","fcff":70,"growth_pct":7,"years":4,"discount_pct":9,"terminal_pct":2,"net_debt":40,"shares":20})),
                ("text_read", json!({"file":"来源.txt"})),
            ],
            "读取附件",
        ),
        Script::text(&corrected),
        audit,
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
        got.as_deref() == Some("review hidden"),
        "浏览器未确认审校期间正文隐藏: {got:?}"
    );
    gate.notify_one();
    let exit = timeout(Duration::from_secs(40), child.wait()).await??;
    anyhow::ensure!(exit.success(), "真实浏览器退出 {exit}");
    Ok(())
}

#[tokio::test]
async fn followup_sees_only_the_verified_answer() -> Result<()> {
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
    e.until("turn.verifying").await?;
    assert_eq!(
        a.post(
            &format!("/api/sessions/{s}/messages"),
            json!({"text":"提前追问"})
        )
        .await?
        .status(),
        409
    );
    assert_eq!(a.state(&s).await?["activeTurnId"], first["turnId"]);
    first_gate.notify_one();
    assert_eq!(e.until("turn.delivered").await?["turnId"], first["turnId"]);
    let second = a.send(&s, "继续上一题").await?;
    e.until("turn.started").await?;
    timeout(Duration::from_secs(3), async {
        while a.mock.requests().len() < 3 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    let state = a.state(&s).await?;
    assert_eq!(state["activeTurnId"], second["turnId"]);
    assert_eq!(state["messages"][1]["verificationStatus"], "reviewed");
    assert_eq!(state["messages"][3]["text"], "");
    assert!(!state.to_string().contains("第二轮继续分析"));
    assert!(a.mock.requests()[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["role"] == "assistant" && m["content"] == "第一轮关注回款。"));
    second_gate.notify_one();
    assert_eq!(e.until("turn.delivered").await?["turnId"], second["turnId"]);
    Ok(())
}
#[tokio::test]
async fn cancelling_a_pending_review_never_releases_the_answer_or_reuses_it() -> Result<()> {
    let (review, gate) = hold(APPROVE);
    let private = "已取消的账期判断不可使用。";
    let a = Server::start(vec![
        Script::text(private),
        review,
        Script::text("应先核对收款凭证。"),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut events = a.events(Some(&s)).await?;
    let first = a.send(&s, "先分析回款风险").await?;
    events.until("turn.verifying").await?;
    timeout(Duration::from_secs(3), async {
        while a.mock.requests().len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    a.post(&format!("/api/sessions/{s}/abort"), json!({}))
        .await?
        .error_for_status()?;
    let stopped = events.until("turn.delivered").await?;
    assert_eq!(stopped["turnId"], first["turnId"]);
    assert_eq!(stopped["record"]["status"], "cancelled");
    assert!(!stopped.to_string().contains(private));
    gate.notify_one();

    let next = a.send(&s, "再分析一次回款风险").await?;
    let done = events.until("turn.delivered").await?;
    assert_eq!(done["turnId"], next["turnId"]);
    assert_eq!(done["record"]["text"], "应先核对收款凭证。");
    let state = a.state(&s).await?;
    assert_eq!(state["messages"][1]["status"], "cancelled");
    assert!(!state.to_string().contains(private));
    assert!(!a.mock.requests()[2]["messages"]
        .to_string()
        .contains(private));
    Ok(())
}

#[tokio::test]
async fn restart_after_interrupted_review_has_no_text_or_new_model_calls() -> Result<()> {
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
    e.until("turn.verifying").await?;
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
    assert_eq!(final_row["text"], "");
    assert!(!snapshot.to_string().contains("已核对原始账龄资料"));
    assert_eq!(final_row["status"], "cancelled");
    assert!(final_row["reason"].as_str().unwrap().contains("重启"));
    assert_eq!(mock.requests().len(), 2);
    restored.kill().await?;
    Ok(())
}

#[tokio::test]
async fn followups_inherit_only_current_session_files_and_can_clear_them() -> Result<()> {
    let read = |address: &str| {
        Script::calls(
            vec![(
                "workbook_query",
                json!({"file":"book.xlsx","address":address,"mode":"range"}),
            )],
            "读原表",
        )
    };
    let a = Server::start(vec![
        read("IS!B2"),
        Script::text("2024年营业收入100亿元，见 IS!B2。"),
        read("IS!C2"),
        Script::text("2025年收入120亿元，见 IS!C2。"),
        Script::text(APPROVE),
        Script::text("不再读取附件。"),
        Script::text(APPROVE),
        Script::calls(
            vec![("fact_query", json!({"file":"book.xlsx"}))],
            "找原表位置",
        ),
        Script::text("已有定位线索，请核对原表。"),
        Script::text(APPROVE),
    ])
    .await?;
    a.upload("book.xlsx", std::fs::read(support::book())?)
        .await?;
    let session = a.session().await?;
    let other = a.session().await?;
    let mut stream = a.events(Some(&session)).await?;
    let uri = format!("/api/sessions/{session}/messages");
    for (i, question) in [
        json!({"text":"2024年营业收入是多少？","attachments":["uploads/book.xlsx"]}),
        json!({"text":"再读下一年的收入。","attachments":[]}),
        json!({"text":"本轮移除原表。","attachments":[],"inheritAttachments":false}),
    ]
    .into_iter()
    .enumerate()
    {
        let sent = a.post(&uri, question).await?;
        assert_eq!(sent.status(), 202);
        let delivered = stream.until("turn.delivered").await?;
        if i < 2 {
            assert_eq!(
                delivered["record"]["tools"][0]["status"], "ok",
                "{delivered}"
            );
        }
        if i == 0 {
            assert_eq!(delivered["record"]["timing"]["audit_calls"], 0);
            assert_eq!(delivered["record"]["status"], "completed");
        }
        let snapshot = a.state(&session).await?;
        for prior in 0..=i {
            let q = &snapshot["messages"][2 * prior];
            assert_eq!(
                q["attachmentSource"],
                if prior == 1 { "inherited" } else { "explicit" }
            );
            assert_eq!(
                q["attachments"].as_array().unwrap().len(),
                usize::from(prior < 2)
            );
            if prior < 2 {
                assert_eq!(q["attachments"][0]["id"], "book.xlsx");
                assert_eq!(q["attachments"][0]["version"], 1);
            }
        }
        let scope = snapshot["sessionAttachments"].clone();
        assert_eq!(scope.as_array().unwrap().len(), usize::from(i < 2));
        assert_eq!(a.state(&other).await?["sessionAttachments"], json!([]));
    }
    let reqs = a.mock.requests();
    let has_book = |r: &Value| {
        r["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["function"]["name"] == "workbook_query")
    };
    assert!(has_book(&reqs[2]));
    assert!(!has_book(&reqs[5]));
    let c = rusqlite::Connection::open(a.root().join("research.sqlite"))?;
    let active = || {
        c.query_row(
            "SELECT count(*) FROM facts WHERE material_id='book.xlsx' AND lifecycle='active'",
            [],
            |r| r.get::<_, i64>(0),
        )
    };
    assert!(active()? >= 1);
    let mut second_stream = a.events(Some(&other)).await?;
    let sent = a
        .post(
            &format!("/api/sessions/{other}/messages"),
            json!({"text":"之前核过哪些位置？","attachments":["uploads/book.xlsx"]}),
        )
        .await?;
    assert_eq!(sent.status(), 202);
    let delivered = second_stream.until("turn.delivered").await?;
    assert_eq!(delivered["record"]["tools"][0]["status"], "ok");
    assert_eq!(delivered["record"]["evidenceReads"], json!([]));
    assert!(a
        .mock
        .requests()
        .iter()
        .any(|r| r["messages"].as_array().unwrap().iter().any(|m| {
            let s = m["content"].as_str().unwrap_or_default();
            m["role"] == "tool"
                && s.contains("locator_index")
                && s.contains("IS!B2")
                && !s.contains("value")
                && !s.contains("100亿元")
        })));
    a.upload(
        "book.xlsx",
        std::fs::read(support::book().with_file_name("星河科技经营模型_虚构演示.xlsx"))?,
    )
    .await?;
    assert_eq!(active()?, 0);
    Ok(())
}

#[tokio::test]
async fn published_report_can_be_bound_by_ui_path_without_opening_arbitrary_files() -> Result<()> {
    let body = "本期客户已按时回款。";
    let id = "report:7265706f72742e6d64";
    let a = Server::start(vec![
        Script::calls(
            vec![("report_save", json!({"name":"report.md","text":body}))],
            "保存",
        ),
        Script::text(APPROVE),
        Script::calls(vec![("text_read", json!({"file":id}))], "回读"),
        Script::text(body),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    a.send(&s, "保存为 report.md").await?;
    assert_eq!(
        e.until("turn.delivered").await?["record"]["report"]["path"],
        "exports/report.md"
    );
    let dest = a.session().await?;
    let mut stream = a.events(Some(&dest)).await?;
    let submit = |path: &str| json!({"text":"请阅读这份报告","attachments":[path]});
    let uri = format!("/api/sessions/{dest}/messages");
    for path in [
        "exports/../report.md",
        "exports//report.md",
        "exports/../research.sqlite",
        "../report.md",
    ] {
        assert!(a.post(&uri, submit(path)).await?.status().is_client_error());
    }
    let r = a.post(&uri, submit("exports/report.md")).await?;
    assert_eq!(r.status(), 202);
    let record = stream.until("turn.delivered").await?["record"].clone();
    assert_eq!(record["tools"][0]["status"], "ok");
    assert_eq!(record["evidenceReads"][0]["version"], 1);
    assert!(a.mock.requests()[3]["messages"].to_string().contains(body));
    assert_eq!(
        std::fs::read_to_string(a.root().join("exports/report.md"))?,
        body
    );
    Ok(())
}

#[tokio::test]
async fn scenario_api_reprices_locally_and_validates_boundaries() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let mut req = json!({"kind":"portfolio","weight_a_pct":60,"return_a_pct":10,"return_b_pct":5,"volatility_a_pct":15,"volatility_b_pct":8,"correlation":"-0.4"});
    let mut baseline = req.clone();
    baseline["correlation"] = json!(0);
    req["baseline"] = baseline;
    let response: Value = a
        .post("/api/scenarios", req.clone())
        .await?
        .error_for_status()?
        .json()
        .await?;
    let m = response["metrics"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["key"] == "volatility_pct")
        .unwrap();
    assert_eq!(response["sensitivity"]["values"][2][2], m["value"]);
    assert_eq!(m["delta_unit"], "个百分点");
    assert!(m["delta"].as_str().unwrap().starts_with('-'));
    req["correlation"] = json!(1.001);
    assert_eq!(a.post("/api/scenarios", req).await?.status(), 400);
    assert!(a.mock.requests().is_empty());
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_shows_one_qualified_answer_and_live_retry_without_leaking_deltas() -> Result<()> {
    let long_body = format!(
        "**观察：**客户状态仍待确认。结论是**客户**会按期付款。公司已收齐尾款。\n\n{}",
        "应按合同核对账龄、催收记录和回款安排。\n\n".repeat(24)
    );
    let scripts = vec![
        Script::text(&long_body),
        Script::text(&json!({"pass":false,"issues":[format!(
            "“客户会按期付款”缺少到账凭据，合同仅列明支付日期。{}“公司已收齐尾款”也缺少银行流水。<img src=x>",
            "支付日期不能证明收款。".repeat(12)
        )]}).to_string()),
        Script::text("此前断言不应显示。√0.0075=10%。"),
        Script::text("仍需检查实际还款日期。"),
        Script::disconnected(),
        Script::cut(),
        Script::text(APPROVE),
        Script::text("停止后不应显示。"),
        Script::disconnected(),
        Script::raw(b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n"),
        Script::text("旧的判断没有出现在最终正文。√0.0075=10%。"),
        Script::text(APPROVE),
        Script::text("需要取得客户最新的验收单。"),
        Script::text("旧稿的交付结论。"),
        Script::text(r#"{"pass":false,"issues":["缺少签收凭据"]}"#),
        Script::text("已发货，是否签收仍需客户确认。"),
        Script::checked("是否签收仍需客户确认"),
        Script::text("未给用户看的判断。"),
        Script::text(r#"{"pass":false,"issues":["没有注明期间","缺乏签收的证明"]}"#),
        Script::text("上月已发货。客户已经签收。"),
        Script::text(r#"{"checks":[{"id":2,"state":"open","quote":"客户已经签收","reason":"发货记录不能证明收货。"},{"id":1,"state":"fixed","quote":"上月","reason":"已注明期间。"}]}"#),
        Script::text("无法确认的原稿。"),
        Script::text(REJECT),
        Script::text("需查应收余额与库龄。"),
        Script::text(r#"{"checks":[]}"#),
    ];
    let a = Server::configured(scripts, |c| c.full_chat_review = false).await?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/review.mjs");
    let mut child = tokio::process::Command::new("node")
        .arg(script)
        .arg(&a.base)
        .kill_on_drop(true)
        .spawn()?;
    let exit = timeout(Duration::from_secs(50), child.wait()).await??;
    anyhow::ensure!(exit.success(), "核对提示与自动重试浏览器测试退出 {exit}");
    assert_eq!(a.mock.requests().len(), 25);
    Ok(())
}

#[tokio::test]
async fn unapproved_report_is_a_marked_draft_and_cannot_inform_followups() -> Result<()> {
    let body = "无法证实的回款承诺。";
    let a = Server::start(vec![
        Script::calls(
            vec![(
                "report_save",
                json!({"name":"回款.md","text":"未显示的第一版。"}),
            )],
            "保存",
        ),
        Script::text(REJECT),
        Script::text(body),
        Script::text(REJECT),
        Script::text("请核对银行流水。"),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut e = a.events(Some(&s)).await?;
    a.send(&s, "保存回款风险研究报告。").await?;
    let r = e.until("turn.delivered").await?["record"].clone();
    assert_eq!(r["text"], body);
    assert_eq!(r["status"], "partial");
    assert!(r["reviewNotice"].is_object());
    assert!(r["reviewNotice"].to_string().contains("草稿"));
    assert_eq!(r["report"]["draft"], true);
    assert_eq!(r["report"]["path"], "exports/回款.md");
    let saved = std::fs::read_to_string(a.root().join("exports/回款.md"))?;
    assert!(saved.starts_with("> **待核验草稿**") && saved.ends_with(body));
    assert_eq!(
        a.get("/api/materials").await?[0]["relPath"],
        r["report"]["path"]
    );
    assert_eq!(a.state(&s).await?["messages"][1]["report"], r["report"]);
    assert!(!r.to_string().contains("未显示的第一版"));
    a.send(&s, "接下来应查什么？").await?;
    assert_eq!(
        e.until("turn.delivered").await?["record"]["status"],
        "completed"
    );
    for req in a.mock.requests().iter().skip(4) {
        assert!(!req.to_string().contains(body));
        assert!(!req.to_string().contains("遗漏应收和存货"));
    }
    Ok(())
}

#[tokio::test]
async fn a_named_page_count_report_is_delivered_and_readable_after_reload() -> Result<()> {
    let body = "项目进度总体平稳，交付时间仍待确认。";
    let a = Server::start(vec![
        Script::calls(
            vec![("report_save", json!({"name":"进度简报.md","text":body}))],
            "保存",
        ),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut events = a.events(Some(&s)).await?;
    a.send(&s, "请给组内写两页《进度简报.md》。").await?;
    events.until("turn.delivered").await?;
    let state = a.state(&s).await?;
    let record = &state["messages"][1];
    assert_eq!(record["report"]["path"], "exports/进度简报.md", "{record}");
    let saved = std::fs::read(a.root().join("exports/进度简报.md"))?;
    assert_eq!(record["report"]["sha256"], sha(&saved));
    assert_eq!(std::str::from_utf8(&saved)?.trim(), body);
    Ok(())
}

#[tokio::test]
async fn omitted_report_action_is_rechecked_once_and_only_staged_bytes_are_reviewed() -> Result<()>
{
    let body = "排期仍在确认，回款时间取决于验收结果。";
    let a = Server::start(vec![
        Script::text("未暂存的初稿。"),
        Script::calls(
            vec![("report_save", json!({"name":"项目小结.md","text":body}))],
            "暂存小结",
        ),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut events = a.events(Some(&s)).await?;
    a.send(&s, "整理成《项目小结.md》。").await?;
    events.until("turn.delivered").await?;
    let state = a.state(&s).await?;
    let msg = &state["messages"][1];
    assert_eq!(msg["report"]["path"], "exports/项目小结.md", "{msg}");
    let saved = std::fs::read(a.root().join("exports/项目小结.md"))?;
    assert_eq!(msg["report"]["sha256"], sha(&saved));
    assert_eq!(std::str::from_utf8(&saved)?.trim(), body);
    let requests = a.mock.requests();
    assert_eq!(requests.len(), 3);
    assert!(!requests[1]["messages"].to_string().contains("未暂存的初稿"));
    assert!(requests[2]["messages"].to_string().contains(body));
    assert!(!requests[2]["messages"].to_string().contains("未暂存的初稿"));
    Ok(())
}

#[tokio::test]
async fn omitted_report_does_not_publish_or_replace_the_body_if_no_tool_is_requested() -> Result<()>
{
    let body = "客户回款时间仍未敲定，拟继续跟踪。";
    let a = Server::start(vec![Script::text(body), Script::text("尚未保存。")]).await?;
    let s = a.session().await?;
    let mut events = a.events(Some(&s)).await?;
    a.send(&s, "请保存一份《客户跟踪.md》。").await?;
    events.until("turn.delivered").await?;
    let state = a.state(&s).await?;
    let msg = &state["messages"][1];
    assert!(msg["report"].is_null());
    assert_eq!(msg["reportMissing"], true);
    assert!(
        msg["text"].as_str().unwrap_or_default().contains(body),
        "{msg}"
    );
    assert!(!a.root().join("exports/客户跟踪.md").exists());
    assert_eq!(a.mock.requests().len(), 2);
    Ok(())
}
