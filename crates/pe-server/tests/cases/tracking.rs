use super::*;
use pe_core::CellRef;
use pe_excel::Workbook;
use rusqlite::Connection;
fn fixture() -> Result<Vec<u8>> {
    Ok(std::fs::read(
        support::book().with_file_name("星河科技经营模型_虚构演示.xlsx"),
    )?)
}
fn input() -> Value {
    json!({"metric":"收入","sheet":"经营模型","cell":"C6","verified":true,"unit":"万元","period":"2025"})
}
fn output() -> Value {
    json!({"label":"毛利","sheet":"经营模型","cell":"C8"})
}
fn mappings() -> Value {
    json!({"bindings":[input()],"outputs":[output()],"writeEnabled":true})
}
fn state() -> Value {
    json!({"subject":{"company":"星河科技","currency":"CNY","model_file":"uploads/book.xlsx"},"market":{"current_price":10,"price_unit":"元/股"},"valuations":[{"scenario":"base","method":"收益法","value":12,"unit":"元/股","as_of":"2025-12-31"},{"scenario":"bear","method":"收益法","value":8,"unit":"元/股"}],"theses":[{"id":"T1","statement":"需求稳定"}],"falsifiers":[{"id":"F1","thesis_id":"T1","metric":"回款率","operator":"<","threshold":"75","warning":"80","action":"复核合同","source":"已核实的经营记录","frequency":"daily","observed":"72"}]})
}
async fn setup(a: &Server) -> Result<()> {
    a.upload("book.xlsx", fixture()?).await?;
    let mut st = state();
    st["falsifiers"][0]["observed_at"] = json!(chrono::DateTime::<chrono::Utc>::from(
        std::time::SystemTime::now()
    )
    .to_rfc3339_opts(chrono::SecondsFormat::Millis, true));
    a.upload("analysis-state.json", serde_json::to_vec(&st)?)
        .await?;
    a.upload(
        "disclosure.csv",
        "metric,value,unit,period\n收入,1250,万元,2025\n"
            .as_bytes()
            .to_vec(),
    )
    .await?;
    Ok(())
}
async fn post(a: &Server, path: &str, body: Value, code: u16) -> Result<Value> {
    let r = a.post(path, body).await?;
    let status = r.status().as_u16();
    let row: Value = r.json().await?;
    assert_eq!(status, code, "{path} {row}");
    Ok(row)
}
async fn create(a: &Server) -> Result<(String, String)> {
    let t=post(a,"/api/trackings",json!({"targetId":"book.xlsx","templateId":"model","time":"14:34","freq":"monthly","day":6}),201).await?;
    let id = t["id"].as_str().unwrap().to_owned();
    Ok((id.clone(), format!("/api/trackings/{id}")))
}
async fn idle(a: &Server, path: &str) -> Result<Value> {
    timeout(Duration::from_secs(20), async {
        loop {
            let row = a.get(path).await?;
            if row["running"] == false {
                return Ok(row);
            }
            tokio::time::sleep(Duration::from_millis(15)).await
        }
    })
    .await?
}
fn db(a: &Server) -> Result<Connection> {
    Ok(Connection::open(a.root().join("research.sqlite"))?)
}
fn scripts() -> Vec<Script> {
    vec![
        Script::text("经营数据已核对，建议关注后续回款。"),
        Script::text(APPROVE),
    ]
}
#[tokio::test]
async fn tracking_crud_review_reentry_dashboard_and_local_events() -> Result<()> {
    let (review, release) = hold(APPROVE);
    let a = Server::start(vec![
        Script::text("需复核需求和回款。"),
        review,
        Script::text("第二次已复核。"),
        Script::text(APPROVE),
    ])
    .await?;
    setup(&a).await?;
    post(
        &a,
        "/api/trackings",
        json!({"targetId":"book.xlsx","templateId":"bad"}),
        400,
    )
    .await?;
    post(
        &a,
        "/api/trackings",
        json!({"targetId":"missing.xlsx"}),
        404,
    )
    .await?;
    post(
        &a,
        "/api/trackings",
        json!({"targetId":"book.xlsx","freq":"yearly"}),
        400,
    )
    .await?;
    let mut stream = a.events(None).await?;
    let (id, path) = create(&a).await?;
    assert_eq!(
        stream.until("tracking.updated").await?["tracking"]["id"],
        id
    );
    post(&a, "/api/trackings", json!({"targetId":"book.xlsx"}), 409).await?;
    assert_eq!(
        post(&a, &format!("{path}/toggle"), json!({}), 200).await?["enabled"],
        false
    );
    assert!(post(&a, &format!("{path}/toggle"), json!({}), 200).await?["nextRunAt"].is_string());
    let schedule = a
        .http
        .patch(a.url(&format!("{path}/schedule")))
        .json(&json!({"freq":"weekly","weekday":4}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(schedule["schedule"]["weekday"], 4);
    let ev = format!("{path}/events");
    post(&a, &ev, json!({"title":"  "}), 400).await?;
    let manual = post(
        &a,
        &ev,
        json!({"title":"收到账期公告","url":"ftp://example.invalid/file"}),
        201,
    )
    .await?;
    assert!(manual["url"].is_null());
    assert_eq!(stream.until("event.created").await?["event"], manual);
    a.upload("notice.txt", b"local".to_vec()).await?;
    let first = post(&a, &format!("{ev}/refresh"), json!({}), 200).await?;
    let binding = a.get(&ev).await?["bindings"][0].clone();
    assert!(binding["lastPolledAt"].is_string() && binding["nextPollAt"].is_string());
    assert!(first["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["title"] == "notice.txt"));
    assert_eq!(
        post(&a, &format!("{ev}/refresh"), json!({}), 200).await?["results"][0]["added"],
        0
    );
    let run = post(&a, &format!("{path}/run"), json!({}), 202).await?;
    post(&a, &format!("{path}/run"), json!({}), 409).await?;
    release.notify_one();
    let ended = idle(&a, &path).await?;
    assert_eq!(
        ended["lastRun"]["verificationStatus"], "reviewed",
        "{ended}"
    );
    assert!(ended["notifications"]
        .as_array()
        .unwrap()
        .iter()
        .any(|n| n["runId"] == run["runId"]));
    let rid = run["runId"].as_str().unwrap();
    let latest = a.get(&format!("{path}/dashboard")).await?;
    assert_eq!(latest["valuationSummary"]["targetPrice"], 12.0);
    assert_eq!(latest["sections"].as_array().unwrap().len(), 4);
    let sp = a.root().join(ended["statePath"].as_str().unwrap());
    let mut st: Value = serde_json::from_slice(&std::fs::read(&sp)?)?;
    st["valuations"][0]["value"] = json!(18);
    std::fs::write(sp, serde_json::to_vec(&st)?)?;
    post(&a, &format!("{path}/run"), json!({}), 202).await?;
    idle(&a, &path).await?;
    let second = a.get(&path).await?;
    assert_eq!(second["lastRun"]["status"], "changed");
    assert_eq!(second["lastRun"]["localInputsChanged"], true);
    let old = a.get(&format!("{path}/runs/{rid}/dashboard")).await?;
    assert_eq!(old["valuationSummary"]["targetPrice"], 12.0);
    assert_eq!(
        a.get(&format!("{path}/dashboard")).await?["valuationSummary"]["targetPrice"],
        18.0
    );
    assert_eq!(old["runOptions"].as_array().unwrap().len(), 2);
    assert_eq!(old["sections"][2]["data"], old["sensitivityMatrix"]);
    assert_eq!(old["refs"], latest["refs"]);
    assert_eq!(
        post(&a, &format!("/api/runs/{rid}/undo"), json!({}), 409).await?["error"],
        "这次运行没有可撤销的文件变更"
    );
    let other = post(&a, "/api/projects", json!({"name":"另一项目"}), 200).await?;
    assert_eq!(
        a.http
            .get(a.url(&format!(
                "{path}/dashboard?project={}",
                other["id"].as_str().unwrap()
            )))
            .send()
            .await?
            .status(),
        404
    );
    a.http
        .delete(a.url(&path))
        .send()
        .await?
        .error_for_status()?;
    assert_eq!(stream.until("tracking.deleted").await?["id"], id);
    assert_eq!(a.get("/api/trackings").await?, json!([]));
    Ok(())
}
async fn bind(a: &Server, path: &str) -> Result<Value> {
    let info = post(
        a,
        &format!("{path}/model/disclosure"),
        json!({"disclosureFile":"disclosure.csv"}),
        200,
    )
    .await?;
    let mut body = mappings();
    body["disclosureFile"] = info["inventory"]["source"].clone();
    body["disclosureSha256"] = info["inventory"]["sha256"].clone();
    body["disclosureVersion"] = info["inventory"]["version"].clone();
    body["actuals"] = json!([{"sheet":"经营模型","cell":"C6","factId":info["inventory"]["facts"][0]["factId"],"value":"999999"}]);
    post(a, &format!("{path}/model/bindings"), body, 200).await
}
#[tokio::test]
async fn tracking_approval_recalculates_conflicts_and_undo_is_atomic() -> Result<()> {
    let a = Server::start(scripts()).await?;
    setup(&a).await?;
    let (id, path) = create(&a).await?;
    let model = format!("{path}/model");
    let bindings = format!("{model}/bindings");
    post(&a, &bindings, mappings(), 409).await?;
    let prepared = post(&a, &format!("{model}/prepare"), json!({}), 200).await?;
    assert_eq!(prepared["material"]["version"], 1);
    let rel = prepared["model"]["working_file"].as_str().unwrap();
    let working = a.root().join(rel);
    let original = std::fs::read(&working)?;
    assert_eq!(original, fixture()?);
    let mut invalid = mappings();
    invalid["bindings"][0]["cell"] = json!("D6");
    post(&a, &bindings, invalid, 400).await?;
    let mut invalid = mappings();
    invalid["outputs"][0]["cell"] = json!("Z123");
    post(&a, &bindings, invalid, 400).await?;
    let mut invalid = mappings();
    invalid["disclosureFile"] = json!("disclosure.csv");
    invalid["disclosureSha256"] = json!("bad");
    post(&a, &bindings, invalid, 409).await?;
    let confirmed = bind(&a, &path).await?;
    assert_eq!(confirmed["model"]["actuals"][0]["value"], "1250");
    let mut stream = a.events(None).await?;
    let r = post(&a, &format!("{path}/run"), json!({}), 202).await?;
    let rid = r["runId"].as_str().unwrap();
    let finished = idle(&a, &path).await?;
    assert_eq!(
        finished["approvals"].as_array().unwrap().len(),
        1,
        "{finished}"
    );
    let proposal = stream.until("approval.created").await?["approval"].clone();
    let aid = proposal["id"].as_str().unwrap();
    let approve = format!("/api/approvals/{aid}/approve");
    assert_eq!(proposal["payload"]["baseSha256"], sha(&original));
    std::fs::write(&working, b"changed outside")?;
    post(&a, &approve, json!({}), 409).await?;
    assert_eq!(
        a.get(&format!("/api/approvals/{aid}")).await?["status"],
        "pending"
    );
    assert_eq!(std::fs::read(&working)?, b"changed outside");
    assert_eq!(
        db(&a)?.query_row("SELECT count(*) FROM tracking_run_changes", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    std::fs::write(&working, &original)?;
    let accepted = post(&a, &approve, json!({}), 200).await?;
    assert_eq!(accepted["approval"]["execution"]["applied"], true);
    assert_eq!(
        accepted["approval"]["execution"]["outputs"][0]["value"],
        "475"
    );
    assert_eq!(
        stream.until("approval.updated").await?["approval"]["status"],
        "approved"
    );
    post(&a, &approve, json!({}), 409).await?;
    let updated = std::fs::read(&working)?;
    assert_ne!(updated, original);
    let book = Workbook::open(&working)?;
    let cell: CellRef = "经营模型!C8".parse().unwrap();
    assert_eq!(book.cell(&cell).unwrap().value.text(), "475");
    assert_eq!(
        book.cell(&cell).unwrap().formula.as_ref().unwrap().text,
        "C6*C7"
    );
    assert_eq!(
        book.calculate(&[cell]).targets[0]
            .after
            .unwrap()
            .normalize()
            .to_string(),
        "475"
    );
    assert_eq!(
        db(&a)?.query_row(
            "SELECT count(*) FROM tracking_run_changes WHERE run_id=?",
            [rid],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    let statepath = a.root().join(finished["statePath"].as_str().unwrap());
    let saved = std::fs::read(&statepath)?;
    std::fs::write(&statepath, b"changed")?;
    let undo = format!("/api/runs/{rid}/undo");
    post(&a, &undo, json!({}), 409).await?;
    assert_eq!(std::fs::read(&working)?, updated);
    std::fs::write(&statepath, &saved)?;
    let change = post(&a, &undo, json!({}), 200).await?;
    assert_eq!(change["reverted"].as_array().unwrap().len(), 2);
    assert_eq!(std::fs::read(&working)?, original);
    assert_eq!(std::fs::read(a.root().join("uploads/book.xlsx"))?, original);
    let record = a.get(&format!("/api/materials/working%3A{id}")).await?;
    assert_eq!(record["version"], 3);
    assert_eq!(record["versions"][0]["sha256"], sha(&original));
    assert_eq!(record["versions"][0]["restoredFrom"], 1);
    post(&a, &undo, json!({}), 409).await?;
    Ok(())
}
#[tokio::test]
async fn tracking_read_only_reports_require_evidence_for_an_unchanged_verdict() -> Result<()> {
    let a = Server::start(vec![
        Script::text(r#"{"status":"no_change","summary":"未发现变化。"}"#),
        Script::text(APPROVE),
    ])
    .await?;
    let path = a.root().join("exports/investment.md");
    let original = "保存这份报告需要复核依据。";
    std::fs::write(&path, original)?;
    let id = a.get("/api/materials").await?[0]["id"].clone();
    let tracking = post(
        &a,
        "/api/trackings",
        json!({"targetId":id,"templateId":"framework"}),
        201,
    )
    .await?;
    let base = format!("/api/trackings/{}", tracking["id"].as_str().unwrap());
    post(&a, &format!("{base}/run"), json!({}), 202).await?;
    let row = idle(&a, &base).await?;
    assert_eq!(row["lastRun"]["status"], "needs_review");
    assert_eq!(row["lastRun"]["conclusion"], "未发现变化。");
    assert_eq!(std::fs::read_to_string(path)?, original);
    assert!(a.mock.requests().iter().all(|request| !request["tools"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|t| t["function"]["name"] == "report_save")));
    Ok(())
}

#[tokio::test]
async fn tracking_monitors_derive_validate_observe_and_prevent_double_check() -> Result<()> {
    let (audit, release) = hold(APPROVE);
    let a = Server::start(vec![
        Script::text("需跟进回款。"),
        audit,
        Script::text("无新记录。"),
        Script::text(APPROVE),
    ])
    .await?;
    setup(&a).await?;
    let (_, path) = create(&a).await?;
    let mon = format!("{path}/monitors");
    let plan = post(&a, &format!("{mon}/plan"), json!({}), 200).await?;
    let mut rule = plan["items"][0].clone();
    assert_eq!(rule["metric"], "回款率");
    rule["frequency"] = json!("bad");
    let invalid = post(&a, &format!("{mon}/activate"), json!({"items":[rule]}), 400).await?;
    assert_eq!(invalid["error"], "监测方案校验失败");
    assert!(!invalid["errors"].as_array().unwrap().is_empty());
    let mut stream = a.events(None).await?;
    let active = post(&a, &format!("{mon}/activate"), json!({}), 200).await?;
    assert_eq!(
        stream.until("monitor.updated").await?["items"],
        active["items"]
    );
    let mid = active["items"][0]["id"].as_str().unwrap();
    let patch = a
        .http
        .patch(a.url(&format!("/api/monitors/{mid}")))
        .json(&json!({"threshold":"73","frequency":"weekly"}))
        .send()
        .await?
        .error_for_status()?
        .json::<Value>()
        .await?;
    assert_eq!(patch["item"]["threshold"], "73");
    post(&a, &format!("{mon}/check"), json!({}), 202).await?;
    post(&a, &format!("{mon}/check"), json!({}), 409).await?;
    release.notify_one();
    idle(&a, &path).await?;
    let end = a.get(&mon).await?;
    assert_eq!(end["items"][0]["status"], "triggered");
    assert_eq!(end["items"][0]["last_observed"], "72");
    assert_eq!(end["runs"][0]["status"], "completed");
    assert_eq!(
        a.get(&format!("{path}/dashboard")).await?["falsificationPanel"]["counts"]["triggered"],
        1
    );
    post(&a, &format!("{mon}/check"), json!({}), 202).await?;
    idle(&a, &path).await?;
    let again = a.get(&mon).await?;
    assert_eq!(again["items"][0]["status"], "unknown");
    assert_eq!(again["items"][0]["localValue"], "72");
    assert!(again["items"][0]["last_observed"].is_null());
    assert_eq!(again["runs"][0]["status"], "needs_review");
    Ok(())
}
#[tokio::test]
async fn tracking_shared_scheduler_polls_sources_runs_checks_and_recovers_claims() -> Result<()> {
    let (audit, release) = hold(APPROVE);
    let a = Server::configured(
        vec![
            Script::text("周期检查。"),
            audit,
            Script::text("监测已检查。"),
            Script::text(APPROVE),
        ],
        |c| c.scheduler_interval_ms = 25,
    )
    .await?;
    setup(&a).await?;
    let (id, path) = create(&a).await?;
    let mon = format!("{path}/monitors");
    post(&a, &format!("{mon}/activate"), json!({}), 200).await?;
    let c = db(&a)?;
    c.execute(
        "UPDATE trackings SET next_poll_at='2000',next_run_at='2000' WHERE id=?",
        [&id],
    )?;
    c.execute("UPDATE monitor_items SET next_at='2000'", [])?;
    timeout(Duration::from_secs(6), async {
        while a.mock.requests().len() < 2 {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await?;
    assert!(a.get(&format!("{path}/events")).await?["events"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["title"] == "disclosure.csv"));
    post(&a, &format!("{path}/run"), json!({}), 409).await?;
    release.notify_one();
    timeout(Duration::from_secs(8), async {
        loop {
            let checked = a.get(&mon).await?;
            if checked["runs"][0]["status"] == "completed" {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(25)).await
        }
    })
    .await??;
    assert_eq!(a.get(&path).await?["runs"][0]["trigger"], "schedule");
    a.stop.cancel();
    let project_dir = a.dir.path().join("service");
    let config = || Config {
        data_dir: project_dir.clone(),
        endpoint: a.mock.endpoint.clone(),
        enable_web: false,
        ..Config::default()
    };
    let reopened = timeout(Duration::from_secs(5), async {
        loop {
            if let Ok(app) = App::open(config()) {
                break app;
            }
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await?;
    drop(reopened);
    c.execute(
        "UPDATE trackings SET run_id='interrupted',monitor_run_id='check-interrupted' WHERE id=?",
        [&id],
    )?;
    c.execute(
        "INSERT INTO tracking_runs VALUES('interrupted',?,'at','{}','{}',NULL)",
        [&id],
    )?;
    c.execute(
        "INSERT INTO monitor_runs VALUES('check-interrupted',?,'{}','at')",
        [&id],
    )?;
    let _app = App::open(config())?;
    assert!(c.query_row(
        "SELECT run_id IS NULL AND monitor_run_id IS NULL FROM trackings WHERE id=?",
        [&id],
        |r| r.get::<_, bool>(0)
    )?);
    for (table, rid) in [
        ("tracking_runs", "interrupted"),
        ("monitor_runs", "check-interrupted"),
    ] {
        assert_eq!(
            c.query_row(
                &format!("SELECT json_extract(result,'$.status') FROM {table} WHERE id=?"),
                [rid],
                |r| r.get::<_, String>(0)
            )?,
            "failed"
        );
    }
    Ok(())
}

#[tokio::test]
async fn real_chrome_interacts_with_tracking_dashboard_and_model_undo() -> Result<()> {
    let mut replies = scripts();
    replies.extend(scripts());
    let a = Server::start(replies).await?;
    setup(&a).await?;
    let mut child = tokio::process::Command::new("node")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/tracking.mjs"))
        .arg(&a.base)
        .kill_on_drop(true)
        .spawn()?;
    anyhow::ensure!(
        timeout(Duration::from_secs(90), child.wait())
            .await??
            .success(),
        "Chrome 跟踪流程失败"
    );
    let c = db(&a)?;
    assert_eq!(
        c.query_row(
            "SELECT count(*) FROM tracking_run_changes WHERE restored_version IS NOT NULL",
            [],
            |r| r.get::<_, i64>(0)
        )?,
        2
    );
    assert_eq!(a.mock.requests().len(), 4);
    Ok(())
}

#[tokio::test]
async fn tracking_historical_views_handle_missing_state_and_currency_boundaries() -> Result<()> {
    let a = Server::start(vec![]).await?;
    setup(&a).await?;
    let (_, path) = create(&a).await?;
    let t = a.get(&path).await?;
    let file = a.root().join(t["statePath"].as_str().unwrap());
    let mut st = state();
    st["valuations"][0]["unit"] = json!("美元/股");
    st["market"]["price_unit"] = json!("美元/股");
    std::fs::write(&file, serde_json::to_vec(&st)?)?;
    let dash = a.get(&format!("{path}/dashboard")).await?;
    assert!(dash["valuationSummary"]["upsidePercent"].is_null());
    st["valuations"][0]["unit"] = json!("百万元");
    st["market"]["price_unit"] = json!("百万元");
    std::fs::write(&file, serde_json::to_vec(&st)?)?;
    assert!(
        a.get(&format!("{path}/dashboard")).await?["valuationSummary"]["upsidePercent"].is_null()
    );
    std::fs::remove_file(&file)?;
    let absent = a.get(&format!("{path}/dashboard")).await?;
    assert_eq!(absent["dataState"], "empty");
    assert!(absent["warnings"].as_array().unwrap().len() >= 3);
    assert_eq!(absent["refs"][1]["status"], "broken");
    db(&a)?.execute(
        "INSERT INTO tracking_sync VALUES(?)",
        [format!("state:{}", t["id"].as_str().unwrap())],
    )?;
    let recovered = a.get(&format!("{path}/dashboard")).await?;
    assert_eq!(recovered["valuationSummary"]["targetPrice"], 12.0);
    assert!(!file.exists(), "只读仪表盘不得写入文件镜像");
    Ok(())
}
#[tokio::test]
async fn tracking_replaced_disclosure_and_same_hash_later_version_refuse_approval() -> Result<()> {
    let mut calls = scripts();
    calls.extend(scripts());
    let a = Server::start(calls).await?;
    setup(&a).await?;
    let (id, path) = create(&a).await?;
    post(&a, &format!("{path}/model/prepare"), json!({}), 200).await?;
    let confirmed = bind(&a, &path).await?;
    let run = post(&a, &format!("{path}/run"), json!({}), 202).await?;
    let one = idle(&a, &path).await?;
    assert_eq!(one["lastRun"]["status"], "pending_approval");
    let aid = one["approvals"][0]["id"].as_str().unwrap();
    post(&a, &format!("{path}/run"), json!({}), 202).await?;
    let two = idle(&a, &path).await?;
    let other = two["approvals"][0]["id"].as_str().unwrap();
    assert_ne!(other, aid);
    post(&a, &format!("/api/approvals/{aid}/approve"), json!({}), 200).await?;
    post(
        &a,
        &format!("/api/approvals/{other}/approve"),
        json!({}),
        409,
    )
    .await?;
    post(
        &a,
        &format!("/api/runs/{}/undo", run["runId"].as_str().unwrap()),
        json!({}),
        200,
    )
    .await?;
    let record = a.get(&format!("/api/materials/working%3A{id}")).await?;
    assert_eq!(
        record["versions"][0]["sha256"],
        record["versions"][2]["sha256"]
    );
    assert!(post(
        &a,
        &format!("/api/approvals/{other}/approve"),
        json!({}),
        409
    )
    .await?["error"]
        .as_str()
        .unwrap()
        .contains("基线"));
    a.upload("disclosure.csv", b"metric,value\nrevised,5".to_vec())
        .await?;
    let mut stale = mappings();
    stale["disclosureFile"] = json!("disclosure.csv");
    stale["disclosureSha256"] = confirmed["model"]["disclosure_sha256"].clone();
    stale["disclosureVersion"] = confirmed["model"]["disclosure_version"].clone();
    assert!(stale["disclosureSha256"].is_string());
    post(&a, &format!("{path}/model/bindings"), stale, 409).await?;
    assert_eq!(
        a.get(&format!("/api/approvals/{other}")).await?["status"],
        "pending"
    );
    post(
        &a,
        &format!("/api/approvals/{other}/reject"),
        json!({}),
        200,
    )
    .await?;
    assert_eq!(a.get(&path).await?["lastRun"]["status"], "rejected");
    assert_eq!(
        a.get(&format!("{path}/dashboard")).await?["versionChange"]["statusLabel"],
        "审批已拒绝，未写回"
    );
    Ok(())
}

#[tokio::test]
async fn tracking_shutdown_while_running_releases_lock_and_replays_committed_mirror() -> Result<()>
{
    let (draft, _gate) = hold("本轮草稿");
    let a = Server::start(vec![draft]).await?;
    setup(&a).await?;
    let (id, path) = create(&a).await?;
    let prepared = post(&a, &format!("{path}/model/prepare"), json!({}), 200).await?;
    post(&a, &format!("{path}/run"), json!({}), 202).await?;
    timeout(Duration::from_secs(5), async {
        while a.mock.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await
        }
    })
    .await?;
    a.stop.cancel();
    let c = db(&a)?;
    timeout(Duration::from_secs(5), async {
        loop {
            let n: i64 = c.query_row(
                "SELECT count(*) FROM trackings WHERE run_id IS NOT NULL",
                [],
                |r| r.get(0),
            )?;
            if n == 0 {
                break Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await??;
    let working = a
        .root()
        .join(prepared["model"]["working_file"].as_str().unwrap());
    std::fs::remove_file(&working)?;
    c.execute(
        "INSERT INTO tracking_sync VALUES(?)",
        [format!("working:{id}")],
    )?;
    let reopened = timeout(Duration::from_secs(5), async {
        loop {
            let cfg = Config {
                data_dir: a.dir.path().join("service"),
                endpoint: a.mock.endpoint.clone(),
                enable_web: false,
                ..Config::default()
            };
            if let Ok(app) = App::open(cfg) {
                break app;
            }
            tokio::time::sleep(Duration::from_millis(15)).await
        }
    })
    .await?;
    assert_eq!(std::fs::read(&working)?, fixture()?);
    assert_eq!(
        c.query_row("SELECT count(*) FROM tracking_sync", [], |r| r
            .get::<_, i64>(0))?,
        0
    );
    drop(reopened);
    Ok(())
}

#[tokio::test]
async fn tracking_pdf_disclosure_provenance_and_deleted_tracking_closes_pending_approval(
) -> Result<()> {
    let a = Server::start(scripts()).await?;
    setup(&a).await?;
    let pdf_file = a.upload("announcement.pdf", std::fs::read(pdf())?).await?;
    let (_, path) = create(&a).await?;
    let pdf = post(
        &a,
        &format!("{path}/model/disclosure"),
        json!({"disclosureFile":"announcement.pdf"}),
        200,
    )
    .await?;
    let facts = pdf["inventory"]["facts"].as_array().unwrap();
    assert!(
        facts.iter().any(|f| f["metric"] == "Revenue"
            && f["value"] == "100"
            && f["locator"].as_str().unwrap().starts_with("page=1:")),
        "{facts:?}"
    );
    assert_eq!(
        pdf["inventory"]["sha256"],
        pdf_file["versions"][0]["sha256"]
    );
    post(&a, &format!("{path}/model/prepare"), json!({}), 200).await?;
    bind(&a, &path).await?;
    post(&a, &format!("{path}/run"), json!({}), 202).await?;
    let t = idle(&a, &path).await?;
    let aid = t["approvals"][0]["id"].as_str().unwrap();
    let inv = a.get(&format!("{path}/dashboard")).await?;
    assert!(inv["refs"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["materialId"] == "disclosure.csv" && r["materialVersion"] == 1));
    a.http
        .delete(a.url(&path))
        .send()
        .await?
        .error_for_status()?;
    let rejected = a.get(&format!("/api/approvals/{aid}")).await?;
    assert_eq!(rejected["status"], "rejected");
    assert_eq!(rejected["execution"]["applied"], false);
    post(&a, &format!("/api/approvals/{aid}/approve"), json!({}), 409).await?;
    Ok(())
}

#[tokio::test]
async fn tracking_disclosure_preserves_xlsx_currency_and_rejects_wrong_basis() -> Result<()> {
    let a = Server::start(vec![]).await?;
    a.upload("book.xlsx", fixture()?).await?;
    a.upload("source.xlsx", std::fs::read(support::book())?)
        .await?;
    a.upload("forecast.xlsx", fixture()?).await?;
    let (_, path) = create(&a).await?;
    let model = format!("{path}/model");
    post(&a, &format!("{model}/prepare"), json!({}), 200).await?;
    let mut body = mappings();
    body["bindings"][0]["metric"] = json!("营业收入");
    body["bindings"][0]["currency"] = json!("USD");
    post(&a, &format!("{model}/bindings"), body.clone(), 200).await?;
    let inv = post(
        &a,
        &format!("{model}/disclosure"),
        json!({"disclosureFile":"source.xlsx"}),
        200,
    )
    .await?;
    let revenue = inv["inventory"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["factId"] == "IS!C2")
        .unwrap();
    assert_eq!(revenue["currency"], "CNY");
    assert_eq!(inv["actuals"], json!([]));
    body["disclosureFile"] = inv["inventory"]["source"].clone();
    body["disclosureSha256"] = inv["inventory"]["sha256"].clone();
    body["actuals"] = json!([{"sheet":"经营模型","cell":"C6","factId":"IS!C2"}]);
    post(&a, &format!("{model}/bindings"), body.clone(), 400).await?;
    body["bindings"][0]["currency"] = json!("CNY");
    assert_eq!(revenue["entity"], "甲公司");
    post(&a, &format!("{model}/bindings"), body, 400).await?;
    post(&a, &format!("{model}/bindings"), mappings(), 200).await?;
    let inv = post(
        &a,
        &format!("{model}/disclosure"),
        json!({"disclosureFile":"forecast.xlsx"}),
        200,
    )
    .await?;
    let forecast = inv["inventory"]["facts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["factId"] == "经营模型!D7")
        .unwrap();
    assert_eq!(forecast["basis_type"], "Forecast");
    assert_eq!(inv["actuals"][0]["entity"], "星河科技");
    assert_eq!(inv["actuals"][0]["value"], "1200");
    Ok(())
}

#[tokio::test]
async fn tracking_does_not_promote_a_rejected_conclusion_or_propose_a_write() -> Result<()> {
    let disputed = r#"{"status":"changed","summary":"未经证实的业绩翻倍"}"#;
    let a = Server::start(vec![
        Script::text(disputed),
        Script::text(REJECT),
        Script::text(disputed),
        Script::text(REJECT),
    ])
    .await?;
    setup(&a).await?;
    let (_, path) = create(&a).await?;
    let original = std::fs::read(a.root().join("uploads/book.xlsx"))?;
    post(&a, &format!("{path}/run"), json!({}), 202).await?;
    let ended = idle(&a, &path).await?;
    let run = &ended["lastRun"];
    assert_eq!(run["ok"], false, "{run}");
    assert_eq!(run["status"], "needs_review");
    assert!(!run.to_string().contains("未经证实的业绩翻倍"));
    assert!(run["writeback"].is_null());
    assert_eq!(std::fs::read(a.root().join("uploads/book.xlsx"))?, original);
    Ok(())
}

#[tokio::test]
async fn approved_copy_is_single_use_and_restores_only_an_unchanged_version() -> Result<()> {
    exercise_approved_copy(false).await
}

#[tokio::test]
async fn approved_copy_can_recover_from_a_text_only_restore_without_replaying_edits() -> Result<()>
{
    exercise_approved_copy(true).await
}

async fn exercise_approved_copy(skip_first_restore: bool) -> Result<()> {
    let mut scripts = vec![];
    for target in ["model-v2.xlsx", "restored.xlsx"] {
        if skip_first_restore && target == "restored.xlsx" {
            scripts.push(Script::text("我核对了原件。"));
        }
        scripts.push(Script::calls(
            vec![(
                "workbook_copy",
                json!({"file":"model.xlsx","target":target}),
            )],
            "交付副本",
        ));
        let mut queries = vec![
            (
                "workbook_query",
                json!({"file":format!("exports/{target}"),"mode":"range","address":"经营模型!C6"}),
            ),
            (
                "workbook_query",
                json!({"file":"other.xlsx","mode":"range","address":"经营模型!C6"}),
            ),
        ];
        if target == "restored.xlsx" {
            queries.push((
                "workbook_query",
                json!({"file":"model-v2.xlsx","mode":"range","address":"经营模型!C6"}),
            ));
        }
        scripts.push(Script::calls(queries, "回读副本"));
        scripts.push(Script::text(if target == "restored.xlsx" {
            "已另存《restored.xlsx》，调整版《model-v2.xlsx》保留。"
        } else {
            "请核对文件中的经营假设。"
        }));
        scripts.push(Script::text(APPROVE));
    }
    let a = Server::start(scripts).await?;
    let source = fixture()?;
    let file = a.upload("model.xlsx", source.clone()).await?;
    // Even a valid existing workbook must stay invisible without a receipt.
    std::fs::write(a.root().join("exports/other.xlsx"), &source)?;
    let s = a.session().await?;
    let other = a.session().await?;
    let mut stream = a.events(Some(&s)).await?;
    let mut prev = Value::Null;
    for (index, target) in ["model-v2.xlsx", "restored.xlsx"].iter().enumerate() {
        let mut pay = json!({"baseSha256":sha(&source),"target":target,"edits":[{"sheet":"经营模型","cell":"C6","value":1250}]});
        if index > 0 {
            pay["restoreOf"] = prev["id"].clone();
            pay["expectedEditedSha256"] = prev["execution"]["sha256"].clone();
            pay["edits"] = json!([]);
        }
        let row=post(&a,"/api/approvals",json!({"title":"授权副本","kind":"workbook_copy","materialId":"model.xlsx","threadId":s,"payload":pay}),201).await?;
        let id = row["id"].as_str().unwrap();
        let req = json!({"text":"把授权的变更另存一份","workbookApprovalId":id,"attachments":[file["relPath"]]});
        let ask = format!("/api/sessions/{s}/messages");
        assert!(a.post(&ask, req.clone()).await?.status().is_client_error());
        a.post(&format!("/api/approvals/{id}/approve"), json!({}))
            .await?
            .error_for_status()?;
        assert!(a
            .post(&format!("/api/sessions/{other}/messages"), req.clone())
            .await?
            .status()
            .is_client_error());
        if index > 0 {
            let v = a.root().join("exports/model-v2.xlsx");
            let original = std::fs::read(&v)?;
            std::fs::write(&v, b"changed")?;
            assert!(a.post(&ask, req.clone()).await?.status().is_client_error());
            std::fs::write(&v, original)?;
        }
        post(&a, &ask, req.clone(), 202).await?;
        stream.until("turn.delivered").await?;
        let prior = prev;
        prev = a.get(&format!("/api/approvals/{id}")).await?;
        let receipt = &prev["execution"];
        if index == 0 {
            assert_eq!(receipt["verifiedInputsAfterReopen"], true);
            assert!(receipt.get("priorCopy").is_none());
        } else {
            assert_eq!(receipt["restoredFromBase"], true);
            assert_eq!(receipt["priorCopy"]["approvalId"], prior["id"]);
            assert_eq!(receipt["priorCopy"]["target"], "model-v2.xlsx");
            assert_eq!(receipt["priorCopy"]["sha256"], prior["execution"]["sha256"]);
            assert_eq!(receipt["priorCopy"]["edits"], prior["execution"]["edits"]);
            assert_eq!(receipt["priorCopy"]["matchesReceipt"], true);
        }
        let snapshot = a.state(&s).await?;
        let requests = a.mock.requests();
        let recovered = skip_first_restore && index == 1;
        if recovered {
            let check = &requests[5]["messages"];
            assert!(check[0]["content"]
                .as_str()
                .unwrap()
                .contains("尚未请求生成副本"));
            assert!(!check.to_string().contains("我核对了原件。"));
        }
        let transcript = &requests[index * 4 + 2 + usize::from(recovered)]["messages"];
        let tools = transcript
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["role"] == "tool")
            .filter_map(|m| serde_json::from_str::<Value>(m["content"].as_str()?).ok())
            .collect::<Vec<_>>();
        let read = &tools[1];
        assert_eq!(read["kind"], "export_readback", "{tools:?}");
        assert_eq!(read["sha256"], receipt["sha256"]);
        assert_eq!(read["file"], *target);
        assert!(read.get("version").is_none());
        assert!(tools[2]["error"].is_string());
        if index == 0 {
            assert_eq!(read["cells"][0]["value"], "1250");
        } else {
            assert_ne!(read["cells"][0]["value"], "1250");
            assert_eq!(tools[3]["cells"][0]["value"], "1250");
            assert_eq!(tools[3]["sha256"], prior["execution"]["sha256"]);
        }
        if index > 0 {
            let msg = &snapshot["messages"][index * 2 + 1];
            assert_eq!(msg["status"], "completed");
            assert_eq!(
                msg["text"],
                "已另存《restored.xlsx》，调整版《model-v2.xlsx》保留。"
            );
        }
        assert_eq!(
            snapshot["messages"][index * 2 + 1]["workbookCopy"]["target"],
            *target
        );
        assert_eq!(prev["execution"]["applied"], true, "{}", prev["execution"]);
        let bytes = std::fs::read(a.root().join("exports").join(target))?;
        assert_eq!(sha(&bytes), prev["execution"]["sha256"]);
        assert_eq!(bytes == source, index > 0);
        assert_eq!(std::fs::read(a.root().join("uploads/model.xlsx"))?, source);
        assert!(a.post(&ask, req).await?.status().is_client_error());
        assert!(a
            .get("/api/materials")
            .await?
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["name"] == *target));
    }
    Ok(())
}

#[tokio::test]
async fn approved_copy_without_a_tool_request_does_not_write_or_expose_a_download() -> Result<()> {
    let a = Server::start(vec![
        Script::text("请确认要不要保存。"),
        Script::text("按要求只讨论假设，未生成副本。"),
        Script::text(APPROVE),
    ])
    .await?;
    let original = fixture()?;
    let file = a.upload("model.xlsx", original.clone()).await?;
    let session = a.session().await?;
    let mut events = a.events(Some(&session)).await?;
    let row = post(&a,"/api/approvals",json!({
        "title":"已批准的调整","kind":"workbook_copy","threadId":session,"materialId":"model.xlsx",
        "payload":{"baseSha256":sha(&original),"target":"unrequested.xlsx",
                   "edits":[{"sheet":"经营模型","cell":"C6","value":1250}]}
    }),201).await?;
    let id = row["id"].as_str().unwrap();
    a.post(&format!("/api/approvals/{id}/approve"), json!({}))
        .await?
        .error_for_status()?;
    post(&a, &format!("/api/sessions/{session}/messages"),json!({
        "text":"先讨论一下调整理由，先别保存。","attachments":[file["relPath"]],"workbookApprovalId":id
    }),202).await?;
    events.until("turn.delivered").await?;
    let state = a.state(&session).await?;
    let msg = &state["messages"][1];
    assert_eq!(msg["workbookCopyMissing"], true, "{msg}");
    assert!(msg.get("workbookCopy").is_none());
    assert_eq!(a.mock.requests().len(), 3);
    assert!(!a.root().join("exports/unrequested.xlsx").exists());
    assert_eq!(
        std::fs::read(a.root().join("uploads/model.xlsx"))?,
        original
    );
    Ok(())
}
