use super::*;
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{service::service_fn, Response as HttpResponse};
use serde_json::Value;
use std::convert::Infallible;

async fn write(a: &Server, path: &str, v: Value, status: u16) -> Result<Value> {
    let r = a.post(path, v).await?;
    let actual = r.status().as_u16();
    let value = r.json().await?;
    assert_eq!(actual, status, "{path}: {value}");
    Ok(value)
}
async fn notice_event(
    e: &mut Events,
    kind: &str,
    key: &str,
    field: &str,
    wanted: &Value,
) -> Result<Value> {
    timeout(Duration::from_secs(12), async {
        loop {
            let ev = e.until(kind).await?;
            if ev[key][field] == *wanted {
                return Ok(ev[key].clone());
            }
        }
    })
    .await?
}
#[tokio::test]
async fn material_restore_real_queries_pdf_and_project_isolation() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let one = a.upload("notes.txt", b"first".to_vec()).await?;
    a.upload("notes.txt", b"second".to_vec()).await?;
    let mut events = a.events(None).await?;
    let new = write(
        &a,
        "/api/materials/notes.txt/versions/1/restore",
        json!({}),
        200,
    )
    .await?;
    assert_eq!(new["version"], 3);
    assert_eq!(new["versions"][0]["sha256"], one["versions"][0]["sha256"]);
    assert_eq!(new["versions"].as_array().unwrap().len(), 3);
    assert_eq!(events.until("material.updated").await?["material"], new);
    for (v, expected) in [(1, "first"), (2, "second"), (3, "first")] {
        assert_eq!(
            a.http
                .get(a.url(&format!("/api/materials/notes.txt/versions/{v}/file")))
                .send()
                .await?
                .text()
                .await?,
            expected
        );
    }
    assert_eq!(std::fs::read(a.root().join("uploads/notes.txt"))?, b"first");
    assert_eq!(
        a.upload("notes.txt", b"first".to_vec()).await?["version"],
        3
    );
    a.upload("book.xlsx", std::fs::read(support::book())?)
        .await?;
    let overview = a.get("/api/materials/book.xlsx/workbook").await?;
    assert!(overview["sheets"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s["sheet"] == "IS" && s["rows"].as_u64() >= Some(4)));
    let range = write(
        &a,
        "/api/materials/book.xlsx/query",
        json!({"query":"IS!B2:C2"}),
        200,
    )
    .await?;
    assert_eq!(range["cells"][0]["value"], "100");
    assert_eq!(range["cells"][1]["value"], "120");
    assert_eq!(
        write(
            &a,
            "/api/materials/book.xlsx/query",
            json!({"query":"B2"}),
            200
        )
        .await?["cells"][0]["cell"],
        "IS!B2"
    );
    assert!(
        write(
            &a,
            "/api/materials/book.xlsx/query",
            json!({"query":{"mode":"search","keyword":"营业收入"}}),
            200
        )
        .await?["matches"]
            .as_u64()
            >= Some(2)
    );
    a.upload(
        "formula.xlsx",
        std::fs::read(support::book().with_file_name("星河科技经营模型_虚构演示.xlsx"))?,
    )
    .await?;
    let formula = write(
        &a,
        "/api/materials/formula.xlsx/query",
        json!({"query":"经营模型!D6"}),
        200,
    )
    .await?;
    assert_eq!(formula["cells"][0]["reliable"], true);
    assert!(!formula["cells"][0]["formula"].as_str().unwrap().is_empty());
    assert!(
        formula["cells"][0]["value"]
            .as_str()
            .unwrap()
            .parse::<f64>()?
            > 0.
    );
    a.upload("brief.pdf", std::fs::read(pdf())?).await?;
    let summary = a.get("/api/materials/brief.pdf/pdf").await?;
    assert!(summary["pages"].as_u64() >= Some(1));
    let page = a
        .get("/api/materials/brief.pdf/versions/1/pdf?page=1")
        .await?;
    let keyword = page["text"]
        .as_str()
        .unwrap()
        .split_whitespace()
        .find(|s| s.chars().count() >= 3)
        .unwrap();
    let hits = write(
        &a,
        "/api/materials/brief.pdf/pdf/search",
        json!({"query":keyword}),
        200,
    )
    .await?;
    assert!(hits["hits"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["page"] == 1 && !r["snippet"].as_str().unwrap().is_empty()));
    let historic = a
        .http
        .get(a.url("/api/materials/brief.pdf/versions/1/pdf"))
        .query(&[("query", keyword)])
        .send()
        .await?
        .json::<Value>()
        .await?;
    assert_eq!(historic["hits"], hits["hits"]);
    let other = write(&a, "/api/projects", json!({"name":"隔离项目"}), 200).await?;
    let id = other["id"].as_str().unwrap();
    write(
        &a,
        &format!("/api/materials/notes.txt/versions/1/restore?project={id}"),
        json!({}),
        404,
    )
    .await?;
    assert_eq!(
        a.get(&format!("/api/materials?project={id}")).await?,
        json!([])
    );
    let disabled = write(&a, "/api/materials/m.wav/asr", json!({}), 404).await?;
    assert_eq!(
        disabled,
        json!({"error":"语音转写未启用","code":"disabled"})
    );
    Ok(())
}

#[tokio::test]
async fn asr_loopback_upload_version_scoping_sse_content_and_failure() -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let base = format!("http://{}/v1", listener.local_addr()?);
    let gate = Arc::new(Notify::new());
    let signal = gate.clone();
    let provider = tokio::spawn(async move {
        for i in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            let gate = signal.clone();
            hyper::server::conn::http1::Builder::new().keep_alive(false).serve_connection(hyper_util::rt::TokioIo::new(stream),service_fn(move|req:hyper::Request<hyper::body::Incoming>|{
                let gate=gate.clone();async move{
                    assert_eq!(req.uri().path(),"/v1/audio/transcriptions");
                    assert_eq!(req.headers()["authorization"],"Bearer loopback-test");
                    let bytes=req.into_body().collect().await.unwrap().to_bytes();
                    let body=String::from_utf8_lossy(&bytes);
                    assert!(body.contains("name=\"file\"")&&body.contains(if i==0{"first-audio"}else{"second-audio"}));
                    if i==0{gate.notified().await;}
                    let (code,response)=if i==0{(200,json!({"text":"逐字转写","segments":[{"start":0,"end":1.2,"text":"逐字转写"}]}))}else{(503,json!({}))};
                    Ok::<_,Infallible>(HttpResponse::builder().status(code).header("content-type","application/json").body(Full::new(Bytes::from(response.to_string()))).unwrap())
                }
            })).await.unwrap();
        }
    });
    let a = Server::configured(vec![], |c| {
        c.asr_enabled = true;
        c.asr_api_base = Some(base);
        c.asr_api_key = Some("loopback-test".into());
    })
    .await?;
    let m = a.upload("voice.wav", b"first-audio".to_vec()).await?;
    assert_eq!(m["asr"]["status"], "idle");
    let player = a
        .http
        .get(a.url("/api/materials/voice.wav/versions/1/file"))
        .header("range", "bytes=0-4")
        .send()
        .await?;
    assert_eq!(player.status(), 206);
    assert_eq!(player.headers()["content-type"], "audio/wav");
    assert!(player.headers().get("content-disposition").is_none());
    assert_eq!(player.bytes().await?.as_ref(), b"first");
    let mut e = a.events(None).await?;
    write(&a, "/api/materials/voice.wav/asr", json!({}), 202).await?;
    for status in ["queued", "running"] {
        assert_eq!(
            e.until("material.updated").await?["material"]["asr"]["status"],
            status
        );
    }
    write(&a, "/api/materials/voice.wav/asr", json!({}), 202).await?;
    a.upload("voice.wav", b"second-audio".to_vec()).await?;
    gate.notify_one();
    loop {
        let event = e.until("material.updated").await?;
        if event["version"] == 1 {
            assert_eq!(event["material"]["asr"]["status"], "idle");
            break;
        }
    }
    let text = a.get("/api/materials/voice.wav/versions/1/asr").await?;
    assert_eq!(text["status"], "ready");
    assert_eq!(text["text"], "逐字转写");
    assert!(text["hasSrt"] == true);
    let srt = a
        .http
        .get(a.url("/api/materials/voice.wav/versions/1/asr/content?format=srt"))
        .send()
        .await?
        .text()
        .await?;
    assert!(srt.contains("00:00:01,200") && srt.contains("逐字转写"));
    write(&a, "/api/materials/voice.wav/asr", json!({}), 202).await?;
    loop {
        if e.until("material.updated").await?["material"]["asr"]["status"] == "failed" {
            break;
        }
    }
    assert!(a.get("/api/materials/voice.wav/asr").await?["error"]
        .as_str()
        .unwrap()
        .contains("503"));
    assert_eq!(a.get("/api/materials").await?[0]["asr"]["status"], "failed");
    provider.await?;
    Ok(())
}
#[tokio::test]
async fn plan_thinking_override_is_validated_and_linked_sessions_are_preserved() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let mut v = json!({"title":"检查","prompt":"统计","enabled":false,"thinkingLevel":"bogus"});
    write(&a, "/api/plans", v.clone(), 400).await?;
    v["thinkingLevel"] = json!("off");
    let plan = write(&a, "/api/plans", v.clone(), 201).await?;
    v["sessionId"] = plan["sessionId"].clone();
    v["thinkingLevel"] = json!("high");
    let linked = write(&a, "/api/plans", v, 201).await?;
    assert_eq!(plan["sessionId"], linked["sessionId"]);
    let sessions = a.get("/api/sessions").await?;
    let session = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == plan["sessionId"])
        .unwrap();
    assert_eq!(session["thinkingLevel"], "off");
    Ok(())
}
#[tokio::test]
async fn plans_manual_scheduler_no_overlap_notifications_and_shutdown() -> Result<()> {
    let (held, gate) = hold("本轮计划已经核对。");
    let a = Server::configured(
        vec![
            Script::text("手动计划完成。"),
            Script::text(APPROVE),
            held,
            Script::text(APPROVE),
        ],
        |c| c.scheduler_interval_ms = 10,
    )
    .await?;
    let mut e = a.events(None).await?;
    let plan = write(
        &a,
        "/api/plans",
        json!({"title":"日报","prompt":"核对资料","enabled":false,"intervalMs":80}),
        201,
    )
    .await?;
    let id = plan["id"].as_str().unwrap();
    let path = format!("/api/plans/{id}");
    let sessions = a.get("/api/sessions").await?;
    let session = sessions
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["id"] == plan["sessionId"])
        .unwrap();
    assert_eq!(session["thinkingLevel"], "high");
    assert_eq!(e.until("plan.updated").await?["plan"]["id"], id);
    write(&a, &format!("{path}/run"), json!({}), 202).await?;
    let n = e.until("notification.created").await?["notification"].clone();
    assert_eq!(n["planId"], id);
    assert_eq!(a.get("/api/plans").await?[0]["lastResult"]["ok"], true);
    assert_eq!(
        a.get("/api/notifications?unreadOnly=1&limit=1").await?[0]["id"],
        n["id"]
    );
    assert_eq!(
        a.get("/api/notifications?trackingId=other").await?,
        json!([])
    );
    let nid = n["id"].as_str().unwrap();
    write(
        &a,
        &format!("/api/notifications/{nid}/read"),
        json!({}),
        200,
    )
    .await?;
    assert_eq!(
        e.until("notification.updated").await?["notification"]["read"],
        true
    );
    assert_eq!(a.get("/api/notifications?unreadOnly=1").await?, json!([]));
    let enabled = write(&a, &format!("{path}/toggle"), json!({}), 200).await?;
    assert!(enabled["nextRunAt"].is_string());
    notice_event(&mut e, "plan.updated", "plan", "running", &json!(true)).await?;
    write(&a, &format!("{path}/run"), json!({}), 409).await?;
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(a.mock.requests().len(), 3);
    write(&a, &format!("{path}/toggle"), json!({"enabled":false}), 200).await?;
    gate.notify_one();
    e.until("notification.created").await?;
    let done = a.get("/api/plans").await?;
    assert_eq!(done[0]["history"].as_array().unwrap().len(), 2);
    assert!(done[0]["nextRunAt"].is_null());
    assert_eq!(a.mock.requests().len(), 4);
    assert_eq!(
        a.state(plan["sessionId"].as_str().unwrap()).await?["messages"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    Ok(())
}
#[tokio::test]
async fn approvals_excel_labels_atomic_decision_reject_and_cross_project() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let mut e = a.events(None).await?;
    a.upload("book.xlsx", std::fs::read(support::book())?)
        .await?;
    let input = json!({"title":"调整假设","kind":"model_change","materialId":"book.xlsx","payload":{"edits":[{"sheet":"IS","cell":"B4","value":"=B3/B2"}]}});
    let entry = write(&a, "/api/approvals", input.clone(), 201).await?;
    let item = e.until("approval.created").await?["approval"].clone();
    assert_eq!(item["rowLabels"]["IS!B4"], "毛利率");
    assert_eq!(item["rowLabels"]["IS!B2"], "营业收入");
    assert!(item["columnLabels"]["IS!B4"]
        .as_str()
        .unwrap()
        .contains("2024"));
    assert_eq!(item["percentRefs"][0], "IS!B4");
    let id = entry["id"].as_str().unwrap();
    let path = format!("/api/approvals/{id}");
    assert_eq!(
        a.get(&path).await?,
        a.get("/api/approvals?status=pending").await?[0]
    );
    let approve = format!("{path}/approve");
    let (one, two) = tokio::join!(
        a.post(&approve, json!({"actor":"甲","reason":"同意"})),
        a.post(&approve, json!({}))
    );
    let mut codes = [one?.status().as_u16(), two?.status().as_u16()];
    codes.sort();
    assert_eq!(codes, [200, 409]);
    assert_eq!(
        e.until("approval.updated").await?["approval"]["execution"]["applied"],
        false
    );
    write(&a, &format!("{path}/reject"), json!({}), 409).await?;
    let other = write(&a, "/api/approvals", input, 201).await?;
    let other = other["id"].as_str().unwrap();
    let rejected = write(
        &a,
        &format!("/api/approvals/{other}/reject"),
        json!({"reason":"退回材料"}),
        200,
    )
    .await?;
    assert_eq!(rejected["approval"]["status"], "rejected");
    assert_eq!(rejected["approval"]["decisionNote"], "退回材料");
    let project = write(&a, "/api/projects", json!({"name":"其他"}), 200).await?;
    let p = project["id"].as_str().unwrap();
    assert_eq!(
        a.get(&format!("/api/approvals?project={p}")).await?,
        json!([])
    );
    assert_eq!(
        a.http
            .get(a.url(&format!("{path}?project={p}")))
            .send()
            .await?
            .status(),
        404
    );
    assert_eq!(
        a.http
            .post(a.url("/api/approvals"))
            .header("Origin", "https://outside.invalid")
            .json(&json!({"title":"被阻止"}))
            .send()
            .await?
            .status(),
        403
    );
    Ok(())
}

const FINDING: &str = r#"{"material":true,"summary":"回款节点已变化，详见绑定的会议记录。"}"#;
const QUIET: &str =
    r#"{"material":false,"evidenceSufficient":true,"summary":"本次没有发现新的回款变化。"}"#;
#[tokio::test]
async fn watch_enabled_check_history_refresh_scheduled_quiet_read_and_delete() -> Result<()> {
    let (held, gate) = hold(QUIET);
    let a = Server::configured(
        vec![
            Script::calls(
                vec![("text_read", json!({"file":"minutes.txt"}))],
                "读取会议记录",
            ),
            Script::text(FINDING),
            Script::text(APPROVE),
            Script::text("应当回访负责人。"),
            Script::text(APPROVE),
            Script::calls(
                vec![("text_read", json!({"file":"minutes.txt"}))],
                "重读会议记录",
            ),
            held,
            Script::text(APPROVE),
        ],
        |c| c.scheduler_interval_ms = 10,
    )
    .await?;
    a.upload(
        "minutes.txt",
        "会议结论：回款节点有变化。".as_bytes().to_vec(),
    )
    .await?;
    assert_eq!(a.get("/api/watch").await?["detection"]["found"], true);
    let mut e = a.events(None).await?;
    let new = write(
        &a,
        "/api/watch",
        json!({"enabled":false,"name":"经营跟踪","intervalMinutes":60,"conditions":["关注回款"]}),
        201,
    )
    .await?;
    let id = new["watch"]["id"].as_str().unwrap();
    let sess = new["watch"]["sessionId"].as_str().unwrap();
    let path = format!("/api/watch/{id}");
    assert_eq!(e.until("watch.updated").await?["watch"]["id"], id);
    assert_eq!(
        write(&a, &format!("{path}/check"), json!({}), 409).await?["error"],
        "请先开启自动盯盘"
    );
    let another = write(&a, "/api/watch", json!({"enabled":true}), 200).await?;
    assert_eq!(another["watch"]["id"], id);
    write(&a, &format!("{path}/check"), json!({}), 202).await?;
    let msg = e.until("watch.message").await?["message"].clone();
    assert_eq!(msg["kind"], "finding");
    let n = e.until("notification.created").await?["notification"].clone();
    assert_eq!(n["trackingId"], id);
    assert_eq!(
        a.get(&format!("/api/notifications?trackingId={id}"))
            .await?[0]["id"],
        n["id"]
    );
    assert_eq!(a.get(&path).await?["watch"]["counts"]["unread"], 1);
    assert_eq!(
        write(&a, &format!("{path}/read"), json!({}), 200).await?["watch"]["counts"]["unread"],
        0
    );
    write(
        &a,
        &format!("{path}/messages"),
        json!({"text":"该问谁？"}),
        202,
    )
    .await?;
    let reply = notice_event(
        &mut e,
        "watch.message",
        "message",
        "role",
        &json!("assistant"),
    )
    .await?;
    assert!(reply["body"].as_str().unwrap().contains("负责人"));
    let history = a.get(&format!("{path}/messages")).await?;
    assert_eq!(history["messages"].as_array().unwrap().len(), 3);
    assert_eq!(
        a.state(sess).await?["messages"].as_array().unwrap().len(),
        4
    );
    let logs = a.get(&format!("{path}/logs?limit=600")).await?;
    let logs = logs["logs"].as_array().unwrap();
    for kind in [
        "source",
        "run_start",
        "tool_end",
        "judgment",
        "assistant",
        "run_end",
    ] {
        assert!(logs.iter().any(|l| l["kind"] == kind), "{kind}: {logs:?}");
    }
    a.upload("minutes.txt", b"changes".to_vec()).await?;
    assert_eq!(
        write(&a, &format!("{path}/refresh"), json!({}), 200).await?["watch"]["brief"]["bindings"]
            [0]["version"],
        2
    );
    let other = write(&a, "/api/projects", json!({"name":"另一项目"}), 200).await?;
    let p = other["id"].as_str().unwrap();
    assert!(a.get(&format!("/api/watch?project={p}")).await?["watch"].is_null());
    assert_eq!(
        a.http
            .get(a.url(&format!("{path}/logs?project={p}")))
            .send()
            .await?
            .status(),
        404
    );
    // Move the persisted schedule into the past, without changing the production clock.
    rusqlite::Connection::open(a.root().join("research.sqlite"))?.execute(
        "UPDATE watches SET next_scan_at='2000-01-01T00:00:00.000Z' WHERE id=?",
        [id],
    )?;
    notice_event(
        &mut e,
        "watch.updated",
        "watch",
        "status",
        &json!("checking"),
    )
    .await?;
    write(&a, &format!("{path}/check"), json!({}), 409).await?;
    gate.notify_one();
    notice_event(&mut e, "watch.updated", "watch", "status", &json!("idle")).await?;
    let final_view = a.get(&path).await?;
    assert_eq!(final_view["watch"]["lastCheck"]["status"], "quiet");
    assert!(final_view["watch"]["nextDeepAt"].is_string());
    assert_eq!(
        final_view["watch"]["counts"],
        json!({"unread":0,"findings":1})
    );
    assert_eq!(a.mock.requests().len(), 8);
    assert_eq!(a.http.delete(a.url(&path)).send().await?.status(), 200);
    assert_eq!(e.until("watch.deleted").await?["id"], id);
    assert!(a.get("/api/watch").await?["watch"].is_null());
    Ok(())
}
#[tokio::test]
async fn trace_real_delivery_and_review_judge_confirm_cancel_archive_isolation() -> Result<()> {
    let (audit, gate) = hold(APPROVE);
    let a = Server::start(vec![Script::text("应留意合同回款。"), audit]).await?;
    let s = a.session().await?;
    let mut session = a.events(Some(&s)).await?;
    let mut global = a.events(None).await?;
    let turn = a.send(&s, "如何判断回款？").await?;
    session.until("turn.verifying").await?;
    assert_eq!(a.get("/api/trace/current").await?["entries"], json!([]));
    gate.notify_one();
    session.until("turn.delivered").await?;
    let complete = a.get("/api/trace/current").await?;
    assert_eq!(complete["summary"]["total"], 1);
    assert_eq!(complete["entries"][0]["stage"], "delivery");
    assert_eq!(complete["entries"][0]["runId"], turn["turnId"]);
    assert_eq!(complete["entries"][0]["summary"], "应留意合同回款。");
    let record = write(
        &a,
        "/api/trace/record",
        json!({"title":"现金流","text":"核对合同收款条件","sessionId":s}),
        200,
    )
    .await?;
    let id = record["entry"]["id"].as_str().unwrap();
    let route = format!("/api/trace/entries/{id}/judge");
    let j = write(&a, &route, json!({"verdict":"low","note":"复核账期"}), 200).await?;
    assert_eq!(j["judgment"]["state"], "pending");
    let confirm = format!(
        "/api/trace/judgments/{}/confirm",
        j["judgment"]["id"].as_str().unwrap()
    );
    assert_eq!(
        write(&a, &confirm, json!({"action":"cancel"}), 200).await?["judgment"]["state"],
        "cancelled"
    );
    let j = write(&a, &route, json!({"verdict":"fair"}), 200).await?;
    let confirm = format!(
        "/api/trace/judgments/{}/confirm",
        j["judgment"]["id"].as_str().unwrap()
    );
    let done = write(&a, &confirm, json!({"action":"confirm"}), 200).await?;
    assert_eq!(done["judgment"]["state"], "confirmed");
    write(&a, &confirm, json!({"action":"cancel"}), 409).await?;
    let other = write(&a, "/api/projects", json!({"name":"隔离溯源"}), 200).await?;
    let p = other["id"].as_str().unwrap();
    assert_eq!(
        a.get(&format!("/api/trace/current?project={p}")).await?["entries"],
        json!([])
    );
    write(
        &a,
        &format!("{route}?project={p}"),
        json!({"verdict":"high"}),
        404,
    )
    .await?;
    let cleared = write(&a, "/api/trace/current/reset", json!({}), 200).await?;
    assert_eq!(cleared["entries"], json!([]));
    assert_eq!(cleared["judgments"], json!([]));
    assert_eq!(
        global.until("trace.updated").await?["type"],
        "trace.updated"
    );
    assert_eq!(
        rusqlite::Connection::open(a.root().join("research.sqlite"))?.query_row(
            "SELECT count(*) FROM trace_entries WHERE archived=1",
            [],
            |r| r.get::<_, usize>(0)
        )?,
        2
    );
    Ok(())
}
#[tokio::test]
async fn shutdown_cancels_claimed_plan_before_return_and_reopens_cleanly() -> Result<()> {
    let (held, _gate) = hold("不应交付");
    let a = Server::configured(vec![held], |c| c.scheduler_interval_ms = 10).await?;
    let mut events = a.events(None).await?;
    write(
        &a,
        "/api/plans",
        json!({"title":"暂停验收","prompt":"等待输入","intervalMs":40}),
        201,
    )
    .await?;
    notice_event(&mut events, "plan.updated", "plan", "running", &json!(true)).await?;
    timeout(Duration::from_secs(3), async {
        while a.mock.requests().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await?;
    a.stop.cancel();
    drop(events);
    let data = a.root().parent().unwrap().parent().unwrap().to_owned();
    let reopened = timeout(Duration::from_secs(4), async {
        loop {
            let config = Config {
                data_dir: data.clone(),
                endpoint: a.mock.endpoint.clone(),
                enable_web: false,
                ..Default::default()
            };
            match App::open(config) {
                Ok(app) => break Ok::<_, anyhow::Error>(app),
                Err(err) if err.to_string().contains("数据目录") => {
                    tokio::time::sleep(Duration::from_millis(10)).await
                }
                Err(err) => break Err(err),
            }
        }
    })
    .await??;
    let db = rusqlite::Connection::open(a.root().join("research.sqlite"))?;
    let row: (String, Option<String>) =
        db.query_row("SELECT status,run_id FROM plans", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
    assert_ne!(row.0, "running");
    assert!(row.1.is_none());
    assert_eq!(a.mock.requests().len(), 1);
    drop(reopened);
    Ok(())
}

#[tokio::test]
async fn real_chrome_interacts_with_all_five_business_panels() -> Result<()> {
    let a = Server::start(vec![
        Script::text("浏览器计划已核对。"),
        Script::text(APPROVE),
        Script::calls(
            vec![("text_read", json!({"file":"notes.txt"}))],
            "读取会议记录",
        ),
        Script::text(FINDING),
        Script::text(APPROVE),
        Script::text("建议回访经办人。"),
        Script::text(APPROVE),
        Script::text("人工复核已完成。"),
        Script::text(APPROVE),
    ])
    .await?;
    a.upload("notes.txt", "第一版会议记录".as_bytes().to_vec())
        .await?;
    a.upload("notes.txt", "第二版会议记录".as_bytes().to_vec())
        .await?;
    let one = write(&a, "/api/approvals", json!({"title":"核对账期"}), 201).await?;
    let two = write(&a, "/api/approvals", json!({"title":"复核估值"}), 201).await?;
    let mut child = tokio::process::Command::new("node")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/panels.mjs"))
        .arg(&a.base)
        .arg(one["id"].as_str().unwrap())
        .arg(two["id"].as_str().unwrap())
        .kill_on_drop(true)
        .spawn()?;
    let status = timeout(Duration::from_secs(100), child.wait()).await??;
    anyhow::ensure!(status.success(), "Chrome 面板冒烟退出 {status}");
    assert_eq!(a.mock.requests().len(), 9);
    Ok(())
}

#[tokio::test]
async fn restore_archived_report_records_version_without_rewriting_delivered_file() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let report = a.root().join("exports/sealed.md");
    std::fs::write(&report, b"# sealed receipt")?;
    let attrs = std::fs::metadata(&report)?.modified()?;
    let original = a.get("/api/materials").await?;
    let id = original[0]["id"].as_str().unwrap();
    let new = write(
        &a,
        &format!("/api/materials/{id}/versions/1/restore"),
        json!({}),
        200,
    )
    .await?;
    assert_eq!(new["kind"], "output");
    assert_eq!(new["version"], 2);
    assert_eq!(new["versions"][0]["sha256"], sha(b"# sealed receipt"));
    let download = a
        .http
        .get(a.url(&format!("/api/materials/{id}/versions/2/file")))
        .send()
        .await?
        .error_for_status()?
        .bytes()
        .await?;
    assert_eq!(download.as_ref(), b"# sealed receipt");
    assert_eq!(std::fs::metadata(report)?.modified()?, attrs);
    assert_eq!(a.get("/api/materials").await?.as_array().unwrap().len(), 1);
    Ok(())
}

#[tokio::test]
async fn watch_requires_new_evidence_and_rebuilds_valuation_focus() -> Result<()> {
    let a = Server::start(vec![
        Script::text(r#"{"material":false,"summary":"资料不足，暂无法判断。"}"#),
        Script::text(APPROVE),
        Script::text(QUIET),
        Script::text(APPROVE),
    ])
    .await?;
    let mut st = json!({"subject":{"company":"星河科技"},"valuations":[{"scenario":"base","value":12}],
        "sensitivities":[{"driver":"回款率","impact_percent":3},{"driver":"毛利率","impact_percent":-12}],
        "falsifiers":[{"id":"F1","metric":"回款率","threshold":"75"}]});
    a.upload("analysis-state.json", serde_json::to_vec(&st)?)
        .await?;
    let view = a.get("/api/watch").await?;
    assert_eq!(view["detection"]["company"], "星河科技");
    assert_eq!(
        view["detection"]["focus"]["sensitivities"][0]["driver"],
        "毛利率"
    );
    let watch = write(&a, "/api/watch", json!({"enabled":true}), 201).await?;
    assert_eq!(watch["watch"]["brief"]["valuation"]["base"]["value"], 12);
    assert_eq!(watch["watch"]["brief"]["falsifiers"][0]["id"], "F1");
    let path = format!("/api/watch/{}", watch["watch"]["id"].as_str().unwrap());
    st["valuations"][0]["value"] = json!(15);
    a.upload("analysis-state.json", serde_json::to_vec(&st)?)
        .await?;
    let refreshed = write(&a, &format!("{path}/refresh"), json!({}), 200).await?;
    assert_eq!(
        refreshed["watch"]["brief"]["valuation"]["base"]["value"],
        15
    );
    let mut events = a.events(None).await?;
    for _ in 0..2 {
        write(&a, &format!("{path}/check"), json!({}), 202).await?;
        notice_event(
            &mut events,
            "watch.updated",
            "watch",
            "status",
            &json!("checking"),
        )
        .await?;
        let end = notice_event(
            &mut events,
            "watch.updated",
            "watch",
            "status",
            &json!("idle"),
        )
        .await?;
        assert_eq!(end["lastCheck"]["status"], "insufficient", "{end}");
        assert!(end["lastCheck"]["result"]["material"].is_null());
        assert_eq!(end["lastCheck"]["result"]["evidenceSufficient"], false);
    }
    Ok(())
}

#[tokio::test]
async fn daily_watch_requires_read_evidence_for_findings_and_moves_next_deep_time() -> Result<()> {
    let a = Server::configured(
        vec![
            Script::text(FINDING),
            Script::text(APPROVE),
            Script::text(FINDING),
            Script::text(APPROVE),
        ],
        |c| c.scheduler_interval_ms = 15,
    )
    .await?;
    let mut events = a.events(None).await?;
    let watch = write(
        &a,
        "/api/watch",
        json!({"name":"合同进度","enabled":true,"deepCheckTime":"17:30"}),
        201,
    )
    .await?;
    let id = watch["watch"]["id"].as_str().unwrap();
    write(&a, &format!("/api/watch/{id}/check"), json!({}), 202).await?;
    notice_event(
        &mut events,
        "watch.updated",
        "watch",
        "status",
        &json!("checking"),
    )
    .await?;
    let end = notice_event(
        &mut events,
        "watch.updated",
        "watch",
        "status",
        &json!("idle"),
    )
    .await?;
    assert_eq!(end["lastCheck"]["status"], "failed");
    assert_eq!(end["counts"]["unread"], 0);
    assert!(end["lastCheck"]["error"]
        .as_str()
        .unwrap()
        .contains("读取凭证"));
    assert_eq!(a.get("/api/notifications").await?, json!([]));
    std::fs::write(
        a.root().join("exports/contract.md"),
        "会议记录：合同回款节点已变化。",
    )?;
    rusqlite::Connection::open(a.root().join("research.sqlite"))?.execute(
        "UPDATE watches SET next_deep_at='2000-01-01T00:00:00.000Z' WHERE id=?",
        [id],
    )?;
    let note = events.until("notification.created").await?;
    assert_eq!(note["notification"]["trackingId"], id);
    let w = &a.get("/api/watch").await?["watch"];
    assert_eq!(w["lastCheck"]["trigger"], "deep");
    assert!(w["nextDeepAt"].as_str().unwrap().contains("T09:30:00"));
    assert_eq!(w["counts"]["unread"], 1);
    assert!(a
        .mock
        .requests()
        .iter()
        .any(|r| r.to_string().contains("会议记录：合同回款节点已变化")));
    Ok(())
}
#[tokio::test]
async fn reset_during_background_review_keeps_archived_turn_archived() -> Result<()> {
    let (audit, gate) = hold(APPROVE);
    let a = Server::start(vec![Script::text("请检查账期。"), audit]).await?;
    let s = a.session().await?;
    let mut events = a.events(Some(&s)).await?;
    a.send(&s, "如何检查？").await?;
    events.until("turn.verifying").await?;
    write(&a, "/api/trace/current/reset", json!({}), 200).await?;
    gate.notify_one();
    events.until("turn.delivered").await?;
    assert_eq!(a.get("/api/trace/current").await?["entries"], json!([]));
    Ok(())
}

#[tokio::test]
async fn approval_labels_follow_the_proposed_base_hash_after_new_upload() -> Result<()> {
    let a = Server::start(vec![]).await?;
    let first = a
        .upload("model.xlsx", std::fs::read(support::book())?)
        .await?;
    a.upload(
        "model.xlsx",
        std::fs::read(support::book().with_file_name("星河科技经营模型_虚构演示.xlsx"))?,
    )
    .await?;
    let proposal = json!({"title":"核对历史基准","payload":{"workingModel":{"baseSha256":first["versions"][0]["sha256"]},"edits":[{"sheet":"IS","cell":"B4","value":"=B3/B2"}]}});
    let row = write(&a, "/api/approvals", proposal, 201).await?;
    assert_eq!(row["materialId"], "model.xlsx");
    assert_eq!(row["baseVersion"], 1);
    assert_eq!(row["rowLabels"]["IS!B2"], "营业收入");
    Ok(())
}

#[tokio::test]
async fn full_chat_review_publishes_only_the_independently_approved_plan_revision() -> Result<()> {
    let original = "客户会按时付款。";
    let revision = "合同约定了账期，尚需核对期后收款流水。";
    for (verdict, verification) in [
        (Script::text(APPROVE), "reviewed"),
        (Script::text(REJECT), "needs_review"),
        (Script::truncated(), "unavailable"),
    ] {
        let a = Server::start(vec![
            Script::text(original),
            Script::text(r#"{"pass":false,"issues":["合同账期不能证明付款"]}"#),
            Script::text(revision),
            verdict,
        ])
        .await?;
        let mut events = a.events(None).await?;
        let plan = write(
            &a,
            "/api/plans",
            json!({"title":"回款复核","prompt":"分析合同账期和回款风险","enabled":false,"intervalMs":60000}),
            201,
        )
        .await?;
        let id = plan["id"].as_str().unwrap();
        write(&a, &format!("/api/plans/{id}/run"), json!({}), 202).await?;
        let notice = &events.until("notification.created").await?["notification"];
        let saved = &a.get("/api/plans").await?[0];
        let result = &saved["lastResult"];
        let msg = &a.state(plan["sessionId"].as_str().unwrap()).await?["messages"][1];
        assert_eq!(msg["text"], revision);
        assert_eq!(msg["verificationStatus"], verification);
        assert_eq!(msg["timing"]["audit_rounds"], 2);
        assert_eq!(msg["timing"]["revision_rounds"], 1);
        assert_eq!(msg["timing"]["reconcile_calls"], 0);
        assert_eq!(a.mock.requests().len(), 4);
        assert_eq!(result["turnId"], msg["turnId"]);
        assert_eq!(result["status"], msg["status"]);
        assert_eq!(saved["history"], json!([result]));
        assert_eq!(saved["enabled"], false);
        assert!(saved["nextRunAt"].is_null());
        assert_eq!(notice["planId"], id);
        assert_eq!(notice["body"], result["message"]);
        assert!(!notice.to_string().contains(original));
        assert!(!saved.to_string().contains(original));
        if verification == "reviewed" {
            assert_eq!(result["ok"], true);
            assert_eq!(result["message"], revision);
            assert_eq!(notice["level"], "info");
        } else {
            assert_eq!(result["ok"], false);
            assert_eq!(result["message"], msg["reason"]);
            assert_eq!(notice["level"], "warning");
            assert!(!notice.to_string().contains(revision));
            assert!(!saved.to_string().contains(revision));
        }
    }
    Ok(())
}

#[tokio::test]
async fn locally_rechecked_plan_text_stays_in_chat_only() -> Result<()> {
    let body = "计划中的未确认判断。";
    let a = Server::configured(
        vec![
            Script::text("最初的判断。"),
            Script::text(REJECT),
            Script::text(body),
        ],
        |c| c.full_chat_review = false,
    )
    .await?;
    let mut e = a.events(None).await?;
    let plan = write(
        &a,
        "/api/plans",
        json!({"title":"调查","prompt":"分析回款情况","enabled":false,"intervalMs":60000}),
        201,
    )
    .await?;
    let id = plan["id"].as_str().unwrap();
    write(&a, &format!("/api/plans/{id}/run"), json!({}), 202).await?;
    let notice = e.until("notification.created").await?;
    let result = &a.get("/api/plans").await?[0]["lastResult"];
    assert_eq!(result["ok"], false);
    assert_eq!(result["status"], "locally_rechecked");
    assert!(!notice.to_string().contains(body) && !result.to_string().contains(body));
    let m = &a.state(plan["sessionId"].as_str().unwrap()).await?["messages"][1];
    assert_eq!(m["text"], body);
    assert_eq!(result["message"], m["reason"]);
    assert!(m["reviewNotice"].is_null());
    assert_eq!(m["verificationStatus"], "locally_rechecked");
    assert_eq!(m["timing"]["reconcile_calls"], 0);
    assert_eq!(a.mock.requests().len(), 3);
    Ok(())
}
