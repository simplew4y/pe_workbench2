mod support;
use pe_agent::{CancellationToken, EventSink, ResearchAgent, Status, StreamEvent, TurnRequest};
use pe_verify::{AuditVerdict, Code, Task};
use serde_json::{json, Value};
use std::{path::Path, sync::Arc, time::Duration};
use support::*;
use tokio::sync::Notify;
const BOOK: &str = "甲公司经营简表.xlsx";
const Q1: &str = "根据附件，甲公司2024年营业收入是多少？请给出金额、单位和对应的单元格出处。";
const A1: &str =
    "甲公司2024年营业收入为 **100亿元**（人民币），对应的单元格出处是 [甲公司经营简表.xlsx]IS!B2。";
const Q2: &str =
    "接着上一问，2025年营业收入同比增长多少？请列出两年的收入、计算过程和对应的单元格。";
const A2:&str="甲公司2025年营业收入同比增长 **20.00%**。\n\n|期间|营业收入|出处|\n|---|---|---|\n|2024年|100亿元|IS!B2|\n|2025年|120亿元|IS!C2|\n\n计算：(120-100)÷100=0.2=20.00%。0.2按小数转百分比为20.00%。";
fn bound(id: &str, q: &str) -> TurnRequest {
    let mut t = TurnRequest::new(id, q);
    t.files.push(BOOK.into());
    t
}
fn range(address: &str) -> (&'static str, Value) {
    (
        "workbook_query",
        json!({"file":BOOK,"mode":"range","address":address}),
    )
}
fn staged(body: &str) -> Script {
    Script::calls(
        vec![("report_save", json!({"name":"测试报告.md","text":body}))],
        "提交草稿",
    )
}
fn assert_low(req: &Value) {
    assert_eq!(req["thinking"]["type"], "enabled");
    assert_eq!(req["reasoning_effort"], "low");
    assert!(req["max_tokens"].as_u64().unwrap() >= 8192);
    assert_eq!(req["stream"], true);
}
fn assert_off(req: &Value) {
    assert_eq!(req["thinking"]["type"], "disabled");
    assert!(req.get("reasoning_effort").is_none());
    assert_eq!(req["max_tokens"], 4096);
}
fn audit(req: &Value) -> bool {
    req["response_format"]["type"] == "json_object"
}

#[tokio::test]
async fn xlsx_followup_parallel_tools_zero_audits_and_live_ttft() {
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "取上年收入"),
        Script::text(A1),
        Script::calls(
            vec![
                range("is!C2"),
                (
                    "calc",
                    json!({"file":BOOK,"sheet":"IS","expression":"(C2-B2)/B2"}),
                ),
            ],
            "同口径计算",
        ),
        Script::text(A2),
    ])
    .await;
    let dir = root();
    let mut agent = mock.agent(dir.path());
    agent.import(book()).unwrap();
    let (sink, log) = events();
    let token = CancellationToken::new();
    let a = agent
        .turn(bound("Q1", Q1), token.clone(), sink.clone())
        .await
        .unwrap();
    let b = agent.turn(bound("Q2", Q2), token, sink).await.unwrap();
    for (out, body) in [(&a, A1), (&b, A2)] {
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        assert_eq!(out.text, body);
        assert!(out.verification.can_skip_llm_audit);
        assert_eq!(out.timing.audit_calls, 0);
        assert_eq!(out.timing.primary_calls, 2);
        let ttft = out.timing.first_token_ms.unwrap();
        assert!(ttft > 0 && ttft < out.timing.total_ms);
        assert_eq!(out.prompt_cache_hit_tokens, 14);
    }
    assert_eq!(b.sources[1].result["value"], "0.2");
    assert_eq!(b.timing.tool_calls, 2);
    let xs = log.lock().unwrap();
    let starts: Vec<_> = xs
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, StreamEvent::ToolStart { .. }))
        .map(|(i, _)| i)
        .collect();
    let ends: Vec<_> = xs
        .iter()
        .enumerate()
        .filter(|(_, e)| matches!(e, StreamEvent::ToolEnd { .. }))
        .map(|(i, _)| i)
        .collect();
    assert!(starts[2] < ends[1]);
    assert!(xs
        .iter()
        .any(|e| matches!(e, StreamEvent::TextDelta { .. })));
    assert_eq!(agent.history().unwrap()[1], json!(b));
    assert_eq!(mock.requests()[0]["thinking"]["type"], "disabled");
    assert!(mock.requests()[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .any(|m| m["content"] == A1 && m.get("reasoning_content").is_none()));
}

#[tokio::test]
async fn first_visible_delta_arrives_before_completion_and_excludes_thinking() {
    let dir = root();
    let thought = Arc::new(Notify::new());
    let text = Arc::new(Notify::new());
    let allow_tools = Arc::new(Notify::new());
    let allow_end = Arc::new(Notify::new());
    let mut tools = Script::calls(vec![("materials", json!({}))], "探索");
    tools.hold = Some(allow_tools.clone());
    let mut draft = Script::text("需要进一步核对。");
    draft.hold = Some(allow_end.clone());
    let server = Mock::new(vec![tools, draft, Script::text(APPROVE)]).await;
    let mut agent = server.agent(dir.path());
    let (seen_thought, seen_text) = (thought.clone(), text.clone());
    let sink: EventSink = Arc::new(move |e| match e {
        StreamEvent::ThinkingDelta { .. } => seen_thought.notify_one(),
        StreamEvent::TextDelta { .. } => seen_text.notify_one(),
        _ => {}
    });
    let task = tokio::spawn(async move {
        agent
            .turn(
                TurnRequest::new("timing", "评价现金风险"),
                CancellationToken::new(),
                sink,
            )
            .await
    });
    tokio::time::timeout(Duration::from_secs(2), thought.notified())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    allow_tools.notify_one();
    tokio::time::timeout(Duration::from_secs(2), text.notified())
        .await
        .unwrap();
    assert!(!task.is_finished());
    tokio::time::sleep(Duration::from_millis(30)).await;
    allow_end.notify_one();
    let a = task.await.unwrap().unwrap();
    let first = a.timing.first_token_ms.unwrap();
    assert!(first >= 30 && a.timing.total_ms >= first + 30);
    assert_eq!(a.status, Status::Completed);
}

#[tokio::test]
async fn deepseek_stream_reasoning_round_trip_only_within_turn() {
    let mock = Mock::new(vec![
        Script::calls(vec![("calc", json!({"expression":"1+2"}))], "原样甲"),
        Script::calls(vec![("materials", json!({}))], "原样乙"),
        Script::text("建议先核对回款。"),
        Script::text(APPROVE),
        Script::text("继续观察现金流。"),
        Script::text(APPROVE),
    ])
    .await;
    let dir = root();
    let mut config = mock.config(dir.path());
    config.primary_thinking = pe_agent::ThinkingLevel::Low;
    let mut agent = ResearchAgent::open(config).unwrap();
    let (sink, log) = events();
    for (id, q) in [("a", "评价现金流风险"), ("b", "接着解释原因")] {
        assert_eq!(
            agent
                .turn(
                    TurnRequest::new(id, q),
                    CancellationToken::new(),
                    sink.clone()
                )
                .await
                .unwrap()
                .status,
            Status::Completed
        );
    }
    let r = mock.requests();
    assert_eq!(r.len(), 6);
    for v in &r {
        assert_low(v);
    }
    let messages = r[2]["messages"].as_array().unwrap();
    let reasoning = messages
        .iter()
        .filter_map(|m| m["reasoning_content"].as_str())
        .collect::<Vec<_>>();
    assert_eq!(reasoning, ["原样甲。", "原样乙。"]);
    assert!(audit(&r[3]));
    assert!(r[3].get("tools").is_none());
    assert!(!r[4]["messages"].to_string().contains("原样甲"));
    assert!(!serde_json::to_string(&agent.history().unwrap())
        .unwrap()
        .contains("reasoning_content"));
    let xs = log.lock().unwrap();
    assert!(xs
        .iter()
        .any(|e| matches!(e, StreamEvent::ThinkingDelta { .. })));
    assert_eq!(
        xs.iter()
            .filter(|e| matches!(e, StreamEvent::AuditStarted))
            .count(),
        2
    );
    assert_eq!(
        xs.iter()
            .filter(|e| matches!(e, StreamEvent::AuditCompleted { .. }))
            .count(),
        2
    );
}

#[tokio::test]
async fn l0_repairs_dividend_and_root_then_independent_review_can_return_once() {
    let dir = root();
    let f = dir.path().join("五粮液.txt");
    std::fs::write(&f, "2024年度每10股派发现金红利31.69元（含税）。").unwrap();
    let repaired = "每10股派31.69元，折合每股3.169元。波动率 √0.0075 ≈ 8.66%。";
    let mock = Mock::new(vec![
        Script::calls(vec![("text_read", json!({"file":"五粮液.txt"}))], "读原件"),
        Script::text("五粮液每股31.69元。波动率 √0.0075=10%。"),
        Script::text(repaired),
        Script::text(REJECT),
        Script::text(&format!("{repaired}剩余应收及存货须分别核对。")),
        Script::text(APPROVE),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    agent.import(f).unwrap();
    let mut t = TurnRequest::new("a", "评价五粮液分红，按题设 0.0075 计算波动率。");
    t.files.push("五粮液.txt".into());
    let a = agent
        .turn(t, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(a.status, Status::Completed, "{}", a.reason);
    assert_eq!((a.timing.repair_calls, a.timing.audit_calls), (2, 2));
    assert!(a.verification.blocking_issues.is_empty());
    let r = mock.requests();
    let packet = r[2]["messages"].to_string();
    for code in [Code::DividendScaleMismatch, Code::ArithmeticMismatch] {
        assert!(packet.contains(&format!("{code:?}")), "{packet}");
    }
    assert_eq!(a.audit.len(), 2);
    assert!(matches!(a.audit[0], AuditVerdict::Rejected(_)));
    assert_eq!(a.audit[1], AuditVerdict::Approved);
}

#[tokio::test]
async fn approved_answer_keeps_once_shortened_text_and_exact_overage() {
    let dir = root();
    let base = A1;
    let visible = pe_verify::markdown::visible_char_count(base);
    let long = format!("{base}{}", "研".repeat(650 - visible));
    let next = format!("{base}{}", "研".repeat(465 - visible));
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "查数"),
        Script::text(&long),
        Script::text(APPROVE),
        Script::text(&next),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    agent.import(book()).unwrap();
    let mut t = bound("len", "回答并解释收入，最多400字。");
    t.task = Task::Open;
    let out = agent
        .turn(t, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.verification.visible_chars, 465);
    assert_eq!(out.verification.over_limit_by, 65);
    assert!(out.reason.contains("超 65 字") && out.verification.blocking_issues.is_empty());
    assert_eq!(out.text, next);
    assert_eq!(out.timing.compression_calls, 1);
    assert!(out
        .verification
        .content_anchors
        .iter()
        .any(|x| x.contains("IS!B2")));
    let r = mock.requests();
    assert!(r[0]["messages"].to_string().contains("320 字"));
    assert!(r[0]["messages"].to_string().contains("禁止宽"));
    assert_eq!(r.len(), 4);
    let prompt = r[3]["messages"][0]["content"].as_str().unwrap();
    assert!(
        prompt.contains("当前 650 字") && prompt.contains("目标 340 字") && prompt.contains("48%")
    );
    assert_off(&r[3]);
    assert!(r[3].get("tools").is_none());
    assert!(r[3]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .ends_with(&long));
}

#[tokio::test]
async fn arithmetic_or_source_loss_in_compression_preserves_best_full_markdown() {
    for bad in [
        format!("{A1}\n\n√0.0075=10%。"),
        "甲公司2024年营业收入为100亿元。".into(),
    ] {
        let dir = root();
        let long = format!("{A1}{}", "背景".repeat(340));
        let mock = Mock::new(vec![
            Script::calls(vec![range("IS!B2")], "查数"),
            Script::text(&long),
            Script::text(APPROVE),
            Script::text(&bad),
        ])
        .await;
        let mut agent = mock.agent(dir.path());
        agent.import(book()).unwrap();
        let mut t = bound("x", "解释收入，400字以内");
        t.task = Task::Open;
        let a = agent
            .turn(t, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(a.status, Status::Completed);
        assert_eq!(a.text, long);
        assert_eq!(a.timing.compression_calls, 1);
        assert!(a.verification.blocking_issues.is_empty());
        assert!(a.verification.over_limit_by > 0);
        assert!(
            a.reason.contains("硬错") || a.reason.contains("出处"),
            "{}",
            a.reason
        );
    }
}

#[tokio::test]
async fn atomic_report_matches_only_approved_bytes_and_is_audited_once() {
    let dir = root();
    let body = "# 经营分析\n\n先复核回款，再判断现金流。";
    let mock = Mock::new(vec![staged(body), Script::text(APPROVE)]).await;
    let mut cfg = mock.config(dir.path());
    cfg.async_chat_audit = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    let out = agent
        .turn(
            TurnRequest::new("r", "保存经营分析报告"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    let rec = out.report.as_ref().unwrap();
    let bytes = std::fs::read(dir.path().join(&rec.path)).unwrap();
    assert_eq!(bytes, body.as_bytes());
    assert_eq!(rec.sha256, pe_verify::publish::hash(&bytes));
    assert_eq!(out.timing.audit_calls, 1);
    let packet: Value = serde_json::from_str(
        mock.requests()[1]["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(packet["report_draft"], body);
    assert_eq!(packet["draft"], out.text);
    assert_eq!(agent.history().unwrap()[0], json!(out));
}

#[tokio::test]
async fn reading_a_markdown_attachment_does_not_authorize_publishing() {
    let dir = root();
    let mock = Mock::new(vec![
        Script::calls(
            vec![("report_save", json!({"name":"surprise.md","text":"全文"}))],
            "尝试",
        ),
        Script::text("需要核对材料。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    let a = agent
        .turn(
            TurnRequest::new("r", "阅读说明.md并评价风险，这轮不要保存。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert!(a.report.is_none() && !dir.path().join("exports").exists());
    let r = mock.requests();
    assert!(r[0]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .all(|v| v["function"]["name"] != "report_save"));
    assert_eq!(a.status, Status::Completed);
}

#[tokio::test]
async fn unavailable_rejected_and_unresolved_hard_errors_never_publish() {
    for review in [
        vec![Script::truncated(), Script::truncated()],
        vec![Script::cut()],
        vec![Script::text("无效"), Script::text("仍然无效")],
        vec![
            Script::text(REJECT),
            Script::text("修订后完整报告"),
            Script::text(REJECT),
        ],
    ] {
        let dir = root();
        let mut seq = vec![staged("正式报告正文")];
        seq.extend(review);
        let mock = Mock::new(seq).await;
        let mut agent = mock.agent(dir.path());
        let a = agent
            .turn(
                TurnRequest::new("r", "保存报告"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(a.status, Status::Partial);
        assert!(a.report.is_none());
        assert!(!dir.path().join("exports").exists());
    }
    let dir = root();
    let mock = Mock::new(vec![staged("√0.0075=10%"), Script::text("√0.0075=10%")]).await;
    let a = mock
        .agent(dir.path())
        .turn(
            TurnRequest::new("r", "保存波动率报告"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(a.status, Status::Partial);
    assert_eq!(a.timing.repair_calls, 1);
    assert_eq!(a.timing.audit_calls, 0);
    assert!(!dir.path().join("exports").exists());
}

#[tokio::test]
async fn pending_is_durable_before_background_verdict() {
    for (verdict, status) in [
        (APPROVE, Status::Completed),
        (REJECT, Status::ReviewedWithIssues),
    ] {
        let dir = root();
        let gate = Arc::new(Notify::new());
        let mut review = Script::text(verdict);
        review.hold = Some(gate.clone());
        let mut scripts = vec![Script::text("须核查应收周转。"), review];
        if verdict == REJECT {
            scripts.extend([Script::text("须核查应收周转和账龄。"), Script::text(REJECT)]);
        }
        let mock = Mock::new(scripts).await;
        let mut cfg = mock.config(dir.path());
        cfg.async_chat_audit = true;
        let mut agent = ResearchAgent::open(cfg).unwrap();
        let a = agent
            .turn(
                TurnRequest::new("p", "评价经营风险"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(a.status, Status::Pending);
        assert_eq!(agent.history().unwrap()[0], json!(a));
        assert_eq!(a.timing.audit_calls, 0);
        gate.notify_one();
        agent.finish_background().await.unwrap();
        let h = agent.history().unwrap();
        assert_eq!(h[0]["status"], json!(status));
        assert_eq!(
            h[0]["timing"]["audit_calls"],
            if verdict == REJECT { 2 } else { 1 }
        );
        assert_eq!(h[0]["text"], a.text);
        assert_eq!(h[0]["pending_delivery_ms"], a.timing.total_ms);
    }
}

#[tokio::test]
async fn cancellation_during_audit_leaves_no_report_or_dirty_delivery() {
    let dir = root();
    let mut audit = Script::text(APPROVE);
    audit.hold = Some(Arc::new(Notify::new()));
    let mock = Mock::new(vec![staged("完整报告"), audit]).await;
    let mut agent = mock.agent(dir.path());
    let cancel = CancellationToken::new();
    let notify = Arc::new(Notify::new());
    let n = notify.clone();
    let sink: EventSink = Arc::new(move |event| {
        if matches!(event, StreamEvent::AuditStarted) {
            n.notify_one();
        }
    });
    let token = cancel.clone();
    let cancel_job = tokio::spawn(async move {
        notify.notified().await;
        tokio::time::sleep(Duration::from_millis(15)).await;
        token.cancel();
    });
    let job = agent.turn(TurnRequest::new("x", "保存报告"), cancel, sink);
    let e = tokio::time::timeout(Duration::from_secs(1), job)
        .await
        .unwrap()
        .unwrap_err();
    assert!(e.to_string().contains("取消"));
    cancel_job.await.unwrap();
    assert!(agent.history().unwrap().is_empty());
    assert!(!dir.path().join("exports").exists());
}

#[tokio::test]
async fn tools_enforce_bindings_and_retain_native_receipts() {
    let dir = root();
    let mock = Mock::new(vec![
        Script::calls(
            vec![
                ("workbook_trace", json!({"file":BOOK,"address":"IS!C4"})),
                (
                    "model_whatif",
                    json!({"file":BOOK,"changes":{"IS!C2":"140"},"targets":["IS!C4"]}),
                ),
                (
                    "unit_convert",
                    json!({"value":"1","from":"亿元","to":"万元"}),
                ),
                (
                    "pdf_read",
                    json!({"file":"brief.pdf","mode":"page","page":1}),
                ),
                ("text_read", json!({"file":"../outside.txt"})),
                (
                    "workbook_query",
                    json!({"file":"../../other.xlsx","mode":"overview"}),
                ),
                ("web_fetch", json!({"url":"https://example.org"})),
                ("report_save", json!({"name":"../invalid.md","text":"正文"})),
            ],
            "取证",
        ),
        Script::text("需要继续核对。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    agent.import(book()).unwrap();
    agent
        .import(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brief.pdf"))
        .unwrap();
    let mut t = bound("tools", "评价当前材料，禁止联网");
    t.files.push("brief.pdf".into());
    let a = agent
        .turn(t, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(a.timing.tool_calls, 8);
    assert!(a.sources[..4].iter().all(|s| s.ok), "{:?}", a.sources);
    assert!(!a.sources[0].result["cells"].as_array().unwrap().is_empty());
    assert!(a.sources[1].result["scenario_targets"][0]["reliable"] == true);
    assert_eq!(a.sources[2].result["value"], "10000");
    assert!(a.sources[3].result["text"]
        .as_str()
        .unwrap()
        .contains("Revenue 100"));
    assert!(a.sources[4..].iter().all(|r| !r.ok));
    assert!(!dir.path().join("exports").exists());
    let msgs = mock.requests()[1]["messages"].clone();
    assert!(
        msgs.as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap()
            .contains("未")
            || msgs.as_array().unwrap().last().unwrap()["content"]
                .as_str()
                .unwrap()
                .contains("没有启用")
    );
}

#[tokio::test]
async fn report_checks_latest_version_after_audit_before_publishing() {
    let dir = root();
    let f = dir.path().join("source.txt");
    std::fs::write(&f, "原始材料").unwrap();
    let mock = Mock::new(vec![staged("报告结论。"), Script::text(APPROVE)]).await;
    let mut agent = mock.agent(dir.path());
    agent.import(&f).unwrap();
    let db = dir.path().join("research.sqlite");
    let sink: EventSink = Arc::new(move |ev| {
        if matches!(ev, StreamEvent::AuditStarted) {
            std::fs::write(&f, "更新后的原始资料").unwrap();
            let mut store = pe_store::Store::open(&db).unwrap();
            store
                .import_material(
                    &pe_core::ProjectId("test".into()),
                    &pe_core::MaterialId("source.txt".into()),
                    "source.txt",
                    "txt",
                    &f,
                )
                .unwrap();
        }
    });
    let mut t = TurnRequest::new("version", "保存报告");
    t.files.push("source.txt".into());
    let a = agent.turn(t, CancellationToken::new(), sink).await.unwrap();
    assert_eq!(a.status, Status::Partial);
    assert!(a.reason.contains("版本"));
    assert!(a.report.is_none() && !dir.path().join("exports").exists());
}

#[tokio::test]
async fn concurrent_duplicate_turn_cannot_create_a_second_report() {
    let dir = root();
    let gate = Arc::new(Notify::new());
    let entered = Arc::new(Notify::new());
    let mut review = Script::text(APPROVE);
    review.hold = Some(gate.clone());
    let one = Mock::new(vec![staged("旧结果"), review]).await;
    let two = Mock::new(vec![
        Script::calls(
            vec![(
                "report_save",
                json!({"name":"另一份.md","text":"先完成的结果"}),
            )],
            "提交",
        ),
        Script::text(APPROVE),
    ])
    .await;
    let mut slow = one.agent(dir.path());
    let mut fast = two.agent(dir.path());
    let e = entered.clone();
    let sink: EventSink = Arc::new(move |ev| {
        if matches!(ev, StreamEvent::AuditStarted) {
            e.notify_one();
        }
    });
    let first = tokio::spawn(async move {
        slow.turn(
            TurnRequest::new("same", "保存报告"),
            CancellationToken::new(),
            sink,
        )
        .await
    });
    entered.notified().await;
    let ok = fast
        .turn(
            TurnRequest::new("same", "保存报告"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    gate.notify_one();
    assert!(first.await.unwrap().is_err());
    assert_eq!(ok.status, Status::Completed);
    assert_eq!(
        std::fs::read_dir(dir.path().join("exports"))
            .unwrap()
            .count(),
        1
    );
    assert_eq!(fast.history().unwrap(), vec![json!(ok)]);
}

#[tokio::test]
async fn configured_high_and_report_compression_review_the_exact_saved_bytes() {
    let dir = root();
    let short = "# 正式报告\n\n关注回款。";
    let long = format!("{short}{}", "原始背景".repeat(80));
    let mock = Mock::new(vec![
        staged(&long),
        Script::text(short),
        Script::text(APPROVE),
    ])
    .await;
    let mut c = mock.config(dir.path());
    c.primary_thinking = pe_agent::ThinkingLevel::High;
    c.audit_thinking = pe_agent::ThinkingLevel::High;
    let mut agent = ResearchAgent::open(c).unwrap();
    let out = agent
        .turn(
            TurnRequest::new("x", "保存正式报告，最多100字"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.timing.compression_calls, 1);
    assert_eq!(out.timing.audit_calls, 1);
    assert_eq!(
        std::fs::read_to_string(dir.path().join(out.report.as_ref().unwrap().path.clone()))
            .unwrap(),
        short
    );
    let reqs = mock.requests();
    for i in [0, 2] {
        assert_eq!(reqs[i]["reasoning_effort"], "high");
        assert_eq!(reqs[i]["max_tokens"], 16000);
    }
    assert_off(&reqs[1]);
    let packet: Value =
        serde_json::from_str(reqs[2]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(packet["report_draft"], short);
    assert!(!packet.to_string().contains("原始背景"));
}

#[tokio::test]
async fn cli_manifest_emits_deltas_and_readable_per_turn_telemetry() {
    let dir = root();
    let mock = Mock::new(vec![
        Script::text("需要回款证据。"),
        Script::text(APPROVE),
        Script::text("继续核对应收。"),
        Script::text(APPROVE),
    ])
    .await;
    let file = dir.path().join("manifest.json");
    std::fs::write(
        &file,
        json!({"directory":"run","project":"test","session":"cli","endpoint":mock.endpoint,
        "turns":[{"id":"a","question":"评价风险"},{"id":"b","question":"接着评价原因"}]})
        .to_string(),
    )
    .unwrap();
    let result = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env!("CARGO_BIN_EXE_pe-cli"))
            .arg(file)
            .env_remove("DEEPSEEK_API_KEY")
            .env("PE_PRIMARY_THINKING", "high")
            .env("PE_AUDIT_THINKING", "low")
            .env("PE_ENABLE_WEB", "0")
            .env("PE_ASYNC_CHAT_AUDIT", "0")
            .output()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let lines = String::from_utf8(result.stdout).unwrap();
    let rows = lines
        .lines()
        .map(|s| serde_json::from_str::<Value>(s).unwrap())
        .collect::<Vec<_>>();
    assert!(rows.iter().any(|r| r["event"] == "text_delta"));
    let logs = rows
        .iter()
        .filter(|r| r["event"] == "telemetry")
        .collect::<Vec<_>>();
    assert_eq!(logs.len(), 2);
    assert_eq!(mock.requests()[0]["reasoning_effort"], "high");
    assert_low(&mock.requests()[1]);
    for r in logs {
        let p = Path::new(r["path"].as_str().unwrap());
        assert!(p.starts_with(dir.path().join("run/telemetry")));
        let v: Value = serde_json::from_slice(&std::fs::read(p).unwrap()).unwrap();
        assert_eq!(v["status"], "completed");
        assert_eq!(v["prompt_cache_hit_tokens"], 14);
    }
}

#[tokio::test]
async fn m31_a_repair_packet_and_single_retry_protect_delivery_and_history() {
    let original = "结论暂缓，先核对回款。";
    let good = "应收回款风险待核。";
    let malformed = "{ \"issues\" : [\"残缺的审稿意见\"";
    for succeeds in [true, false] {
        let mut scripts = vec![
            Script::text(original),
            Script::text(REJECT),
            Script::text(&format!("\x60\x60\x60json\n{REJECT}\n\x60\x60\x60")),
            Script::text(if succeeds { good } else { malformed }),
        ];
        if succeeds {
            scripts.push(Script::text(APPROVE));
        }
        let mock = Mock::new(scripts).await;
        let dir = root();
        let mut agent = mock.agent(dir.path());
        let (sink, events) = events();
        let out = agent
            .turn(
                TurnRequest::new("repair", "评价投资风险"),
                CancellationToken::new(),
                sink,
            )
            .await
            .unwrap();
        assert_eq!(out.timing.repair_calls, 2);
        let want = if succeeds { good } else { original };
        assert_eq!(out.text, want);
        assert_eq!(
            out.status,
            if succeeds {
                Status::Completed
            } else {
                Status::Partial
            },
            "{}",
            out.reason
        );
        if !succeeds {
            assert!(out.reason.contains("连续两次"));
        }
        assert_eq!(agent.history().unwrap()[0]["text"], want);
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e,StreamEvent::TurnDelivered{text,..} if text==want)));
        let reqs = mock.requests();
        let audit_packet = reqs[1]["messages"][1]["content"].as_str().unwrap();
        let prefix = audit_packet.split_once(",\"protocol\":").unwrap().0;
        for j in [2, 3] {
            assert_low(&reqs[j]);
            assert!(reqs[j].get("response_format").is_none());
            let raw = reqs[j]["messages"][1]["content"].as_str().unwrap();
            assert_eq!(raw.split_once(",\"question\":").unwrap().0, prefix);
            let packet: Value = serde_json::from_str(raw).unwrap();
            assert!(packet.get("protocol").is_none() && !raw.contains("只输出 JSON"));
            for name in [
                "evidence",
                "previous_evidence",
                "materials",
                "disclosure_index",
                "prior_answers",
                "domain_rules",
                "local_findings",
            ] {
                assert!(packet.get(name).is_some(), "{name}");
            }
            assert_eq!(packet["draft"], original);
            assert_eq!(packet["issues"][0], "遗漏应收和存货的剩余金额，请补全");
        }
        assert!(reqs[3]["messages"][2]["content"]
            .as_str()
            .unwrap()
            .contains("直接回答原题"));
    }
}

#[tokio::test]
async fn m31_a_protects_history_when_no_clean_draft_exists() {
    let original = "回款情况有待核实。";
    let process_note = "核验结论：台账有 5 条 calc 记录。";
    for (replies, expected, status) in [
        (vec![process_note, REJECT, REJECT], "", Status::Failed),
        (vec![REJECT], "", Status::Failed),
        (
            vec![original, REJECT, process_note],
            original,
            Status::Partial,
        ),
    ] {
        let mock = Mock::new(replies.into_iter().map(Script::text).collect()).await;
        let dir = root();
        let mut agent = mock.agent(dir.path());
        let (sink, events) = events();
        let out = agent
            .turn(
                TurnRequest::new("fallback", "评价投资风险"),
                CancellationToken::new(),
                sink,
            )
            .await
            .unwrap();
        assert_eq!(out.status, status, "{}", out.reason);
        assert_eq!(out.text, expected);
        assert_eq!(agent.history().unwrap()[0]["text"], expected);
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, StreamEvent::TurnDelivered { text, .. } if text == expected)));
    }
}

#[tokio::test]
async fn m31_b_default_stage_settings_reach_the_wire() {
    let long = format!("{A1}{}", "背景".repeat(180));
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "查表"),
        Script::text(&long),
        Script::text(REJECT),
        Script::text(&long),
        Script::text(APPROVE),
        Script::text(A1),
    ])
    .await;
    let dir = root();
    let mut agent = mock.agent(dir.path());
    agent.import(book()).unwrap();
    let out = agent
        .turn(
            bound("settings", "根据附件评价营业收入，限150字"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 6);
    for i in [0, 1, 5] {
        assert_off(&reqs[i]);
    }
    for i in [2, 3, 4] {
        assert_low(&reqs[i]);
        assert_eq!(reqs[i]["max_tokens"], 8192);
    }
    assert!(audit(&reqs[2]) && !audit(&reqs[3]) && audit(&reqs[4]));
}

#[tokio::test]
async fn m31_c_compression_keeps_core_evidence_and_blocks_hard_errors() {
    const LINK: &str = "https://www.hkexnews.hk/";
    let core = format!("{A1} [官方入口]({LINK})。");
    let padding = |text: &str, count: usize| {
        format!(
            "{text}{}",
            "研".repeat(count - pe_verify::markdown::visible_char_count(text))
        )
    };
    let original=padding(&format!("{core}\n\n2025年营业收入为120亿元（[甲公司经营简表.xlsx]IS!C2）。\n\n附件 brief.pdf 物理页1，另见 brief.pdf 物理页1。"),620);
    let good = padding(&core, 380);
    for (candidate, accepted) in [
        (good.as_str(), true),
        (A1, false),
        (&format!("{core}\n\n√0.0075=10%。"), false),
        (&format!("{core}\n\n未披露的获客成本为98765元。"), true),
    ] {
        let dir = root();
        let source = dir.path().join("链接.txt");
        std::fs::write(&source, format!("官方入口 {LINK}")).unwrap();
        let scripts = vec![
            Script::calls(
                vec![
                    range("IS!B2:C2"),
                    ("text_read", json!({"file":"链接.txt"})),
                    (
                        "pdf_read",
                        json!({"file":"brief.pdf","mode":"page","page":1}),
                    ),
                ],
                "查证",
            ),
            Script::text(&original),
            Script::text(APPROVE),
            Script::text(candidate),
        ];
        let mock = Mock::new(scripts).await;
        let mut agent = mock.agent(dir.path());
        agent.import(book()).unwrap();
        agent.import(source).unwrap();
        agent
            .import(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brief.pdf"))
            .unwrap();
        let mut t = bound("compress", "按原件给出2024年收入及官方入口，限400字");
        t.task = Task::Open;
        t.files.extend(["链接.txt".into(), "brief.pdf".into()]);
        let out = agent
            .turn(t, CancellationToken::new(), events().0)
            .await
            .unwrap();
        let want = if accepted { candidate } else { &original };
        let check: Value = serde_json::from_str(
            mock.requests()[2]["messages"][1]["content"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            out.timing.repair_calls, 0,
            "原稿必须具备有效出处：{}",
            check["local_findings"]
        );
        assert_eq!(out.timing.audit_calls, 1, "{}", out.reason);
        assert_eq!(out.timing.compression_calls, 1, "{}", out.reason);
        assert_eq!(out.text, want, "{}", out.reason);
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        if accepted {
            assert_eq!(
                out.verification.visible_chars,
                pe_verify::markdown::visible_char_count(candidate)
            );
            if candidate.contains("98765") {
                assert!(out
                    .verification
                    .warnings
                    .iter()
                    .any(|f| f.code == Code::UnsupportedValue && f.claim.contains("98765")));
            }
            assert_eq!(out.verification.over_limit_by, 0);
            assert!(out
                .verification
                .content_anchors
                .contains(&format!("url:{LINK}")));
            assert!(out
                .verification
                .content_anchors
                .iter()
                .any(|x| x.contains("IS!B2")));
        }
        assert_eq!(agent.history().unwrap()[0]["text"], want);
    }
}

#[tokio::test]
async fn m31_d_archived_final_answer_repaired_in_five_turn_session() {
    const ORIGINAL: &str = include_str!("fixtures/t09-r05-m3.md");
    const FINAL: &str = "已核实：应收中15已于期后收回，滞销品减值4，调整净利15。待核实：剩余应收25、其余存货15的质量。减值为非现金项目，实际缴税时点仍待核实，尚不能确认经营现金流增加。";
    let questions = [
        r#"虚构公司两年：收入100→130，归母净利10→18，经营现金流12→6，应收20→40，存货15→25，资本开支均5。评价盈利质量，算现金转化、简化自由现金流，区分风险与舞弊结论。不联网。限450字。"#,
        r#"应收增100%就意味着至少一半收入是假收入吗？审查推理，列3项必要证据，不把相关性当因果。限300字。"#,
        r#"新增：应收中15来自12月真实交付大客户，次年1月全额到账。哪些风险缓解、哪些无法排除？不直接宣称财报完全可靠。限350字。"#,
        r#"存货中10属于滞销品，可变现净值仅6。计提4减值，税率25%，税务当期可扣除，原净利18。算调整净利；能否据此推断当期经营现金流减少4？解释口径。限350字。"#,
        r#"给审计委员会最终结论：已核实、待核实、不能推出的事项，纠正被新证据改变的判断。限400字。"#,
    ];
    const FILE: &str = "两年财务数据_首轮虚构题设.xlsx";
    let read_sheet = || {
        Script::calls(
            vec![(
                "workbook_query",
                json!({"file":FILE,"mode":"range","address":"题设数据!B5:C10"}),
            )],
            "读取题设",
        )
    };
    let mut scripts = vec![read_sheet()];
    for _ in &questions[..4] {
        scripts.extend([
            Script::text("回款和库存风险有待后续证据。"),
            Script::text(APPROVE),
        ]);
    }
    scripts.extend([
        read_sheet(),
        Script::text(ORIGINAL),
        Script::text(FINAL),
        Script::text(APPROVE),
    ]);
    let mock = Mock::new(scripts).await;
    let dir = root();
    let mut agent = mock.agent(dir.path());
    agent
        .import(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures")
                .join(FILE),
        )
        .unwrap();
    for (i, q) in questions.into_iter().enumerate() {
        let mut turn = TurnRequest::new(format!("R{i}"), q);
        turn.files.push(FILE.into());
        let out = agent
            .turn(turn, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        if i == 4 {
            assert_eq!(out.text, FINAL);
            assert_eq!((out.timing.repair_calls, out.timing.audit_calls), (1, 1));
        }
    }
    let reqs = mock.requests();
    let packet: Value =
        serde_json::from_str(reqs[11]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(packet["draft"], ORIGINAL);
    assert_eq!(packet["evidence"][0]["ok"], true);
    assert_eq!(
        packet["materials"][FILE]["sha256"],
        "2874a00db23ec75cab8827679dc1e7c107b84750d8fdcc5931cfbcde06195b58"
    );
    assert_eq!(packet["prior_questions"].as_array().unwrap().len(), 4);
    let findings = packet["local_findings"].as_array().unwrap();
    assert!(findings.iter().any(|f| f["code"] == "TaxCashTiming"));
    assert!(findings
        .iter()
        .any(|f| f["code"] == "AccountingError" && f["claim"] == "存货"));
    let history = agent.history().unwrap();
    assert_eq!(history.len(), 5);
    assert_eq!(history[4]["text"], FINAL);
}

#[tokio::test]
async fn m32_a_format_retry_preserves_audit_context_and_durable_diagnostics() {
    let invalid = format!("{}不可进入摘要", "坏".repeat(200));
    for (last, expected, finish) in [
        (Script::text(APPROVE), Status::Completed, "stop"),
        (Script::text(&invalid), Status::Partial, "stop"),
        (Script::truncated(), Status::Partial, "length"),
    ] {
        let dir = root();
        let mock = Mock::new(vec![
            Script::text("应核对客户回款与账龄。"),
            Script::text("第一份无效 JSON"),
            last,
        ])
        .await;
        let mut agent = mock.agent(dir.path());
        let (sink, events) = events();
        let mut t = TurnRequest::new("format", "分析客户回款风险。");
        t.task = Task::Open;
        let out = agent.turn(t, CancellationToken::new(), sink).await.unwrap();
        assert_eq!(out.status, expected, "{}", out.reason);
        assert_eq!(out.timing.audit_calls, 2);
        assert_eq!(out.audit.len(), 1);
        let req = mock.requests();
        assert_eq!(req.len(), 3);
        assert!(audit(&req[1]) && audit(&req[2]));
        assert_eq!(req[1]["messages"][1], req[2]["messages"][1]);
        assert_eq!(req[2]["thinking"]["type"], "disabled");
        assert!(req[2]["messages"][2]["content"]
            .as_str()
            .unwrap()
            .contains("严格 JSON"));
        if expected == Status::Partial {
            let preview = if finish == "length" {
                APPROVE.to_owned()
            } else {
                "坏".repeat(200)
            };
            assert!(
                out.reason.contains(&format!("finish_reason={finish}"))
                    && out.reason.ends_with(&preview)
            );
            assert!(events.lock().unwrap().iter().any(|event| matches!(event,StreamEvent::AuditCompleted{verdict:AuditVerdict::Unavailable,reason:Some(s)} if s.ends_with(&preview))));
            let db = pe_store::Store::open(dir.path().join("research.sqlite")).unwrap();
            let log = db
                .entries(&"test".into(), &"format".into(), pe_store::Stream::Audit)
                .unwrap();
            assert_eq!(log.last().unwrap().payload[0]["reason"], out.reason);
            assert_eq!(agent.history().unwrap()[0]["reason"], out.reason);
        } else {
            assert_eq!(out.audit, [AuditVerdict::Approved]);
            assert!(out.reason.is_empty());
        }
    }
}

#[tokio::test]
async fn compression_spends_one_call_and_preserves_rounded_amount_page_and_url() {
    const LINK: &str = "https://www.hkexnews.hk/";
    let short = format!("营业收入约3,492亿元。[官方公告]({LINK})。另见 brief.pdf 物理页1。");
    let long = format!(
        "营业收入349,246百万元。[官方公告]({LINK})。另见 brief.pdf 物理页1。{}",
        "背景".repeat(140)
    );
    for (first, feedback) in [
        (
            "营业收入约3,492亿元。另见 brief.pdf 物理页1。".to_owned(),
            "官方链接",
        ),
        (format!("{short}√0.0075=10%。"), "硬错"),
        (long.clone(), "没有缩短"),
        (short.clone(), ""),
    ] {
        let dir = root();
        let file = dir.path().join("公告.txt");
        std::fs::write(&file, format!("营业收入349,246百万元。官方公告 {LINK}")).unwrap();
        let mock = Mock::new(vec![
            Script::calls(
                vec![
                    ("text_read", json!({"file":"公告.txt"})),
                    (
                        "pdf_read",
                        json!({"file":"brief.pdf","mode":"page","page":1}),
                    ),
                ],
                "同时查证",
            ),
            Script::text(&long),
            Script::text(APPROVE),
            Script::text(&first),
        ])
        .await;
        let mut agent = mock.agent(dir.path());
        agent.import(file).unwrap();
        agent
            .import(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brief.pdf"))
            .unwrap();
        let mut t = TurnRequest::new("short", "查证营业收入，保留官方链接和原页，限100字。");
        t.files = vec!["公告.txt".into(), "brief.pdf".into()];
        t.task = Task::Open;
        let out = agent
            .turn(t, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(
            (out.status, out.timing.compression_calls),
            (Status::Completed, 1),
            "{}",
            out.reason
        );
        assert_eq!(
            out.text,
            if feedback.is_empty() { &short } else { &long }.as_str()
        );
        assert_eq!(out.verification.over_limit_by == 0, feedback.is_empty());
        assert!(out
            .verification
            .verified_facts
            .iter()
            .any(|f| f.value.to_string() == "349246"));
        let req = mock.requests();
        assert_eq!(req.len(), 4);
        assert!(out.reason.contains(feedback), "{}", out.reason);
        let user = req[3]["messages"][1]["content"].as_str().unwrap();
        assert!(
            user.ends_with(&long)
                && user.contains(&format!("url:{LINK}"))
                && user.contains("page:brief.pdf#1")
        );
        assert!(req[0]["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("同一轮并行"));
    }
}

#[tokio::test]
async fn official_link_prompt_exposes_real_search_and_fetch_and_delivers_the_verified_url() {
    const URL: &str =
        "https://www1.hkexnews.hk/listedco/listconews/sehk/2025/0408/2025040800668_c.pdf";
    let dir = root();
    let answer = format!("请查阅[腾讯控股2024年年报]({URL})。");
    let mock=Mock::new(vec![
        Script::calls(vec![("deepseek_search",json!({"query":"腾讯控股 2024 年报 港交所"}))],"查找原件"),
        Script::endpoint("/v1/tools/search",json!({"results":[{"title":"腾讯控股年报","url":URL,"snippet":"2024"}]})),
        Script::calls(vec![("deepseek_fetch",json!({"url":URL}))],"核对发行人"),
        Script::endpoint("/v1/tools/fetch",json!({"title":"腾讯控股 2024 年报","content":"腾讯控股有限公司，股份代号 00700，2024 年年度报告。"})),
        Script::text(&answer),Script::text(APPROVE)
    ]).await;
    let mut cfg = mock.config(dir.path());
    cfg.enable_web = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    let mut req = TurnRequest::new("official", "请附腾讯控股2024年报的官方链接。");
    req.task = Task::Open;
    let out = agent
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    let requests = mock.requests();
    let primary = &requests[0];
    let system = primary["messages"][0]["content"].as_str().unwrap();
    let offered = primary["tools"].as_array().unwrap();
    for name in [
        "deepseek_search",
        "anysearch_search",
        "web_fetch",
        "deepseek_fetch",
    ] {
        assert!(system.contains(name) && offered.iter().any(|t| t["function"]["name"] == name));
    }
    assert!(system.contains("核对发行人、年份"));
    assert_eq!(
        out.sources
            .iter()
            .map(|s| (&*s.name, s.ok))
            .collect::<Vec<_>>(),
        [("deepseek_search", true), ("deepseek_fetch", true)]
    );
    assert_eq!(out.text, answer);
    assert!(out
        .verification
        .content_anchors
        .contains(&format!("url:{URL}")));
    assert_eq!(requests.len(), 6);
}
