//! HTTP integration against a fresh, isolated local database. No LLM calls.
use anyhow::{Context, Result};
use pe_agent::CancellationToken;
use pe_server::{App, Config};
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tokio::net::TcpListener;

struct Server {
    http: Client,
    url: String,
    stop: CancellationToken,
    _dir: tempfile::TempDir,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}
impl Server {
    async fn start() -> Result<Self> {
        let dir = tempfile::tempdir()?;
        let app = App::open(Config {
            data_dir: dir.path().join("service"),
            endpoint: "http://127.0.0.1:1/chat/completions".into(),
            enable_web: false,
            ..Config::default()
        })?;
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("http://{}/api", listener.local_addr()?);
        let stop = CancellationToken::new();
        tokio::spawn(app.serve(listener, stop.clone()));
        Ok(Self {
            http: Client::builder().no_proxy().build()?,
            url,
            stop,
            _dir: dir,
        })
    }
    async fn get(&self, path: &str) -> Result<Value> {
        Ok(self
            .http
            .get(format!("{}/{path}", self.url))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
    async fn upload(&self, name: &str, bytes: &'static str, desk: bool) -> Result<Value> {
        let mut req = self
            .http
            .post(format!("{}/upload", self.url))
            .header("content-type", "application/octet-stream")
            .header("x-file-name", name);
        if desk {
            req = req.header("x-desk-original", format!("{:x}", Sha256::digest(bytes)));
        }
        Ok(req
            .body(bytes)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }
}
#[tokio::test]
async fn project_snapshot_is_atomic_private_and_conflict_checked() -> Result<()> {
    let s = Server::start().await?;
    let url = format!("{}/desk-store", s.url);
    assert_eq!(
        s.get("desk-store").await?,
        json!({"revision":0,"state":null})
    );
    let state = json!({"schema":1,"settings":{},"projects":[{"notes":["仅个人可见"],"docs":[]}],"loose":[]});
    let payload = json!({"state":state,"revision":0});
    let save = || s.http.put(&url).json(&payload).send();
    let (left, right) = tokio::join!(save(), save());
    let mut statuses = [left?.status().as_u16(), right?.status().as_u16()];
    statuses.sort();
    assert_eq!(statuses, [200, 409]);
    assert_eq!(
        s.get("desk-store").await?,
        json!({"revision":1,"state":state})
    );
    for path in ["materials", "sessions", "desk-store/originals"] {
        assert_eq!(s.get(path).await?, json!([]));
    }
    let p: Value = s
        .http
        .post(format!("{}/projects", s.url))
        .json(&json!({"name":"另一个项目"}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let other = format!(
        "desk-store?project={}",
        p["id"].as_str().context("项目 ID")?
    );
    assert_eq!(s.get(&other).await?, json!({"revision":0,"state":null}));
    assert_eq!(
        s.http
            .put(&url)
            .json(&json!({"state":null,"revision":1}))
            .send()
            .await?
            .status(),
        400
    );
    assert_eq!(
        s.http
            .put(&url)
            .header("origin", "https://other.invalid")
            .json(&payload)
            .send()
            .await?
            .status(),
        403
    );
    let mut second = state;
    second["settings"]["preference"] = json!("a".repeat(1_100_000));
    let saved: Value = s
        .http
        .put(&url)
        .json(&json!({"state":second,"revision":1}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    assert_eq!(saved["revision"], 2);
    assert_eq!(s.get("desk-store").await?["state"], second);
    Ok(())
}
#[tokio::test]
async fn visible_originals_are_deduplicated_but_never_replace_same_named_inputs() -> Result<()> {
    let s = Server::start().await?;
    let invalid = s
        .http
        .post(format!("{}/upload", s.url))
        .header("content-type", "application/octet-stream")
        .header("x-file-name", "invalid.txt")
        .header("x-desk-original", "bad")
        .body("data")
        .send()
        .await?;
    assert_eq!(invalid.status(), 400);
    assert_eq!(s.get("desk-store/originals").await?, json!([]));
    let first = s.upload("report.txt", "first version", false).await?;
    let latest = s.upload("report.txt", "second version", false).await?;
    assert_eq!(latest["version"], 2);
    let list = s.get("desk-store/originals").await?;
    assert_eq!(list[0]["current"], true);
    assert_eq!(list[1]["current"], false);
    assert_eq!(list[1]["id"], first["versions"][0]["sha256"]);
    let url = format!("{}/materials/report.txt/versions/1/file", s.url);
    assert_eq!(s.http.get(url).send().await?.text().await?, "first version");
    let same = s.upload("same.txt", "second version", true).await?;
    assert_eq!(same["id"], latest["id"]);
    let fork = s.upload("report.txt", "different issuer", true).await?;
    assert_ne!(fork["id"], latest["id"]);
    assert_eq!(fork["version"], 1);
    assert_eq!(
        s.upload("report.txt", "different issuer", true).await?["id"],
        fork["id"]
    );
    let pinned = s.upload("report.txt", "first version", true).await?;
    assert_ne!(pinned["id"], latest["id"]);
    assert_eq!(s.get("materials/report.txt").await?["version"], 2);
    assert_eq!(s.get("materials").await?.as_array().unwrap().len(), 3);
    let id = fork["versions"][0]["sha256"].as_str().unwrap();
    let by_hash = format!("desk-store/originals?sha256={id}");
    assert_eq!(s.get(&by_hash).await?[0]["materialId"], fork["id"]);
    let path = format!("{}/materials/{}", s.url, fork["id"].as_str().unwrap());
    s.http.delete(path).send().await?.error_for_status()?;
    assert_eq!(s.get(&by_hash).await?, json!([]));
    Ok(())
}

#[tokio::test]
async fn message_rejects_changed_or_incomplete_attachment_bindings_before_acceptance() -> Result<()>
{
    let s = Server::start().await?;
    let session: Value = s
        .http
        .post(format!("{}/sessions", s.url))
        .json(&json!({}))
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = session["id"].as_str().context("会话 ID")?;
    let path = format!("{}/sessions/{id}/messages", s.url);
    let first = s.upload("research.txt", "original", false).await?;
    let updated = s.upload("research.txt", "changed", false).await?;
    let mut request = json!({
        "text":"核对所附材料", "attachments":["uploads/research.txt"], "requestId":"one-request",
        "attachmentDigests":[first["versions"][0]["sha256"]]
    });
    let send = |body: &Value| s.http.post(&path).json(body).send();
    assert_eq!(send(&request).await?.status(), 409);
    for broken in [json!(["bad"]), json!([]), json!(null)] {
        request["attachmentDigests"] = broken;
        assert_eq!(send(&request).await?.status(), 400);
    }
    let before = s.get(&format!("sessions/{id}/state")).await?;
    assert_eq!(before["messages"], json!([]));
    let valid = &updated["versions"][0]["sha256"];
    request["attachmentDigests"] = json!([valid]);
    let response = send(&request).await?;
    assert_eq!(response.status(), 202);
    let receipt: Value = response.json().await?;
    assert_eq!(receipt["sessionAttachments"][0]["sha256"], *valid);
    assert_eq!(receipt["sessionAttachments"][0]["version"], 2);
    let replay: Value = send(&request).await?.json().await?;
    assert_eq!(replay["turnId"], receipt["turnId"]);
    assert_eq!(replay["replayed"], true);
    Ok(())
}

#[tokio::test]
async fn agent_refuses_material_swapped_after_http_admission() -> Result<()> {
    use pe_agent::{AgentConfig, ResearchAgent, TurnRequest};
    let dir = tempfile::tempdir()?;
    let mut config = AgentConfig::new(dir.path(), "demo", "session");
    config.endpoint = "http://127.0.0.1:1/chat/completions".into();
    config.expected_attachment_hashes.insert(
        "source.txt".into(),
        format!("{:x}", Sha256::digest("before")),
    );
    let mut agent = ResearchAgent::open(config)?;
    let path = dir.path().join("source.txt");
    std::fs::write(&path, "before")?;
    agent.import(&path)?;
    std::fs::write(&path, "after")?;
    let mut request = TurnRequest::new("job", "查看这份材料");
    request.files = vec![agent.import(&path)?];
    let result = agent
        .turn(
            request,
            CancellationToken::new(),
            std::sync::Arc::new(|_| {}),
        )
        .await;
    assert!(result
        .err()
        .context("incorrectly accepted stale material")?
        .to_string()
        .contains("附件已换版"));
    Ok(())
}
