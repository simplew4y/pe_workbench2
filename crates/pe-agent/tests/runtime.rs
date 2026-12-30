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
    assert_eq!(req["max_tokens"], 16_384);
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
fn audited_text(req: &Value) -> String {
    assert!(audit(req));
    let packet: Value =
        serde_json::from_str(req["messages"][1]["content"].as_str().unwrap()).unwrap();
    packet["draft"].as_str().unwrap().into()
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
        assert_eq!(
            out.status,
            Status::Completed,
            "{} {:?}",
            out.reason,
            out.verification
        );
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
async fn l0_and_review_issues_share_one_targeted_revision() {
    let dir = root();
    let f = dir.path().join("五粮液.txt");
    std::fs::write(&f, "2024年度每10股派发现金红利31.69元（含税）。").unwrap();
    let repaired = "每10股派31.69元，折合每股3.169元。波动率 √0.0075 ≈ 8.66%。";
    let mock = Mock::new(vec![
        Script::calls(vec![("text_read", json!({"file":"五粮液.txt"}))], "读原件"),
        Script::text("五粮液每股31.69元。波动率 √0.0075=10%。"),
        Script::text(REJECT),
        Script::text(&format!("{repaired}剩余应收及存货须分别核对。")),
        Script::checked("剩余应收及存货须分别核对"),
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
    assert_eq!(a.status, Status::RevisionChecked, "{}", a.reason);
    assert_eq!((a.timing.repair_calls, a.timing.audit_calls), (1, 1));
    assert!(a.verification.blocking_issues.is_empty());
    let r = mock.requests();
    let packet = r[2]["messages"].to_string();
    for code in [Code::DividendScaleMismatch, Code::ArithmeticMismatch] {
        assert!(packet.contains(&format!("{code:?}")), "{packet}");
    }
    assert_eq!(a.audit.len(), 1);
    assert!(matches!(a.audit[0], AuditVerdict::Rejected(_)));
    assert!(r[3]["messages"]
        .to_string()
        .contains("DividendScaleMismatch"));
    assert!(r[3]["messages"].to_string().contains("剩余金额"));
    assert!(a.text.contains(repaired));
    assert!(pe_agent::released_answer(&json!(a)).is_none());
}

#[tokio::test]
async fn once_shortened_chat_is_audited_on_its_exact_bytes_even_when_still_over_limit() {
    let dir = root();
    let base = A1;
    let visible = pe_verify::markdown::visible_char_count(base);
    let long = format!("{base}{}", "研".repeat(650 - visible));
    let next = format!("{base}{}", "研".repeat(465 - visible));
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "查数"),
        Script::text(&long),
        Script::text(&next),
        Script::text(APPROVE),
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
    assert!(r[0]["messages"].to_string().contains("按 240 字"));
    assert!(r[0]["messages"].to_string().contains("避免宽"));
    assert_eq!(r.len(), 4);
    assert_eq!(audited_text(&r[3]), next);
    assert_eq!(
        out.reviewed_sha256.as_ref(),
        Some(&out.verification.draft_sha256)
    );
    assert_eq!(pe_agent::released_answer(&json!(out)), Some(next.as_str()));
    assert_eq!(out.timing.repair_calls, 0);
    assert_eq!(out.timing.reconcile_calls, 0);
    let prompt = r[2]["messages"][0]["content"].as_str().unwrap();
    assert!(
        prompt.contains("当前 650 字") && prompt.contains("目标 272 字") && prompt.contains("59%")
    );
    assert_off(&r[2]);
    assert!(r[2].get("tools").is_none());
    assert!(r[2]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .ends_with(&long));
}

#[tokio::test]
async fn requested_sentence_is_rewritten_before_audit_and_cannot_lose_its_source() {
    for (short, accepted) in [(A1, true), ("甲公司收入为100亿元。", false)] {
        let dir = root();
        let long = format!("以下是简报。\n\n{A1}\n\n以上为本次结果。");
        let mock = Mock::new(vec![
            Script::calls(vec![range("IS!B2")], "读取"),
            Script::text(&long),
            Script::text(short),
            Script::text(APPROVE),
        ])
        .await;
        let mut agent = mock.agent(dir.path());
        agent.import(book()).unwrap();
        let mut turn = bound("one-sentence", &format!("{Q1}请用一句话回答。"));
        // Even when comfortably below an explicit maximum the shape matters.
        if accepted {
            turn.limit = Some(500);
        }
        let out = agent
            .turn(turn, CancellationToken::new(), events().0)
            .await
            .unwrap();
        let expected = if accepted { short } else { &long };
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        assert_eq!(out.text, expected);
        assert_eq!(out.timing.compression_calls, 1);
        let requests = mock.requests();
        assert_eq!(audited_text(&requests[3]), expected);
        assert_eq!(
            requests[3]["messages"][0]["content"]
                .as_str()
                .unwrap()
                .contains("核对整段而非首句"),
            !accepted
        );
        for i in [0, 2, 3] {
            assert!(requests[i]["messages"]
                .to_string()
                .contains("比较数值只说一次方向"));
            assert!(requests[i]["messages"]
                .to_string()
                .contains("只写可原样引用的一句话"));
        }
    }
}

#[tokio::test]
async fn compression_must_not_relabel_a_difference_as_available_funds() {
    let dir = root();
    let body = "目前无法判断。预算50万元，已付40万元，另有安装费金额待定。两数相差10万元。缺少安装费就无法核对总额。";
    let short = "预算50万元，已付40万元，剩余10万元，另有安装费金额待定。";
    let mock = Mock::new(vec![
        Script::text(body),
        Script::text(short),
        Script::text(APPROVE),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    let turn = TurnRequest::new(
        "balance",
        "预算50万元，已付40万元，另有安装费金额待定。能确认是否超支吗？",
    );
    let out = agent
        .turn(turn, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.timing.compression_calls, 1);
    assert_eq!(out.text, body);
    assert!(out.reason.contains("数值的含义"), "{}", out.reason);
    let requests = mock.requests();
    // Test the premise and outcome, not a required phrase in the system prompt.
    let input = requests[1]["messages"][1]["content"].as_str().unwrap();
    assert!(input.contains(&out.question) && input.contains(body));
    assert_eq!(audited_text(&requests[2]), body);
    assert!(!requests[2]["messages"].to_string().contains(short));
    assert_eq!(pe_agent::released_answer(&json!(out)), Some(body));
}

#[tokio::test]
async fn unsupported_side_claim_repair_keeps_the_requested_brief_form() {
    let dir = root();
    let fixed = "尚不能判定，登记日不能证明实际签收日。";
    let mock = Mock::new(vec![
        Script::text("尚不能判定，登记日不能证明实际签收日，承运商正在核查。"),
        Script::text(r#"{"pass":false,"issues":["承运商正在核查没有依据，删除该进展"]}"#),
        Script::text(fixed),
        Script::checked("登记日不能证明实际签收日"),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.require_chat_review = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    let turn = TurnRequest::new(
        "brief",
        "现有资料只记了登记日。是否准时签收？请给简短结论。",
    );
    let out = agent
        .turn(turn, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::RevisionChecked, "{}", out.reason);
    assert_eq!(out.text, fixed);
    assert_eq!(out.timing.compression_calls, 0);
    let requests = mock.requests();
    for request in &requests[..3] {
        let messages = request["messages"].to_string();
        assert!(messages.contains("正文中每个事实") && messages.contains("只写可原样引用的一小段"));
        assert!(messages.contains("面向收件人直接写成稿"));
    }
    assert!(requests[1]["messages"]
        .to_string()
        .contains("无依据的附带断言"));
}

#[tokio::test]
async fn compression_cannot_turn_a_draft_into_an_unaudited_lookup() {
    let dir = root();
    let long = format!("{A1}{}", "背景".repeat(100));
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "查数"),
        Script::text(&long),
        Script::text(A1),
        Script::text(APPROVE),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    agent.import(book()).unwrap();
    let mut turn = bound("short-lookup", Q1);
    turn.limit = Some(100);
    let out = agent
        .turn(turn, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert!(out.verification.can_skip_llm_audit);
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.timing.audit_calls, 1);
    assert_eq!(out.timing.compression_calls, 1);
    assert_eq!(out.timing.revision_rounds, 0);
    assert_eq!(audited_text(&mock.requests()[3]), A1);
    let saved = &agent.history().unwrap()[0];
    assert_eq!(pe_agent::released_answer(saved), Some(A1));
    assert_eq!(
        saved["reviewed_sha256"],
        pe_verify::publish::hash(A1.as_bytes())
    );
    for (key, value) in [
        ("reviewed_sha256", Value::Null),
        (
            "reviewed_sha256",
            json!(pe_verify::publish::hash(long.as_bytes())),
        ),
        ("audit", json!([])),
    ] {
        let mut stale = saved.clone();
        stale[key] = value;
        assert!(pe_agent::released_answer(&stale).is_none());
    }
}

#[tokio::test]
async fn revision_does_not_acquire_a_lookup_skip_even_when_short_candidate_could_skip() {
    for asynchronous in [false, true] {
        let dir = root();
        let long = format!("{A1}{}", "背景".repeat(100));
        let flipped = format!("{long} 公司已盈利。");
        let short = format!("{A1} 公司已盈利。");
        let mock = Mock::new(vec![
            Script::calls(vec![range("IS!B2")], "查数"),
            Script::text(&flipped),
            Script::text(&short),
            Script::text(r#"{"pass":false,"issues":["收入不能证明盈利"]}"#),
            Script::text(A1),
            Script::checked("甲公司2024年营业收入"),
        ])
        .await;
        let mut cfg = mock.config(dir.path());
        cfg.async_chat_audit = asynchronous;
        let mut agent = ResearchAgent::open(cfg).unwrap();
        agent.import(book()).unwrap();
        let mut turn = bound("short", Q1);
        turn.limit = Some(100);
        let out = agent
            .turn(turn, CancellationToken::new(), events().0)
            .await
            .unwrap();
        agent.finish_background().await.unwrap();
        assert_eq!(out.status, Status::RevisionChecked);
        let requests = mock.requests();
        assert_eq!(requests.len(), 6);
        assert_eq!(audited_text(&requests[3]), short);
        let h = agent.history().unwrap();
        assert_eq!(h[0]["text"], A1);
        assert_eq!(h[0]["status"], "revision_checked");
        assert_eq!(h[0]["timing"]["compression_calls"], 1);
        assert_eq!(h[0]["timing"]["repair_calls"], 1);
        assert_eq!(h[0]["timing"]["reconcile_calls"], 1);
        assert_eq!(
            h[0]["reviewed_sha256"],
            pe_verify::publish::hash(short.as_bytes())
        );
        assert_eq!(h[0]["timing"]["revision_rounds"], 1);
        assert_eq!(h[0]["verification"]["can_skip_llm_audit"], true);
        assert_eq!(pe_agent::released_answer(&h[0]), None);
        assert_eq!(pe_agent::qualified_answer(&h[0]).unwrap().0, A1);
    }
}

#[tokio::test]
async fn overlong_draft_with_a_known_error_goes_directly_to_review_and_one_repair() {
    let dir = root();
    let bad = format!("√0.0075=10%。{}", "需要注意。".repeat(20));
    let fixed = "√0.0075 约为 8.66%。";
    let mock = Mock::new(vec![
        Script::text(&bad),
        Script::text(r#"{"pass":false,"issues":["平方根计算有误"]}"#),
        Script::text(fixed),
        Script::checked("8.66%"),
    ])
    .await;
    let out = mock
        .agent(dir.path())
        .turn(
            TurnRequest::new("hard", "复算波动率并解释结果，限30字。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::RevisionChecked, "{}", out.reason);
    assert_eq!(out.text, fixed);
    assert_eq!(audited_text(&mock.requests()[1]), bad);
    assert_eq!(out.timing.compression_calls, 0);
    assert_eq!(
        (out.timing.repair_calls, out.timing.reconcile_calls),
        (1, 1)
    );
    assert_eq!(mock.requests().len(), 4);
}

#[tokio::test]
async fn unavailable_review_or_failed_edit_never_replaces_the_readable_answer() {
    for tail in [
        vec![Script::truncated()],
        vec![Script::text(REJECT), Script::truncated()],
        vec![Script::text(REJECT), Script::text("正在生成...")],
        vec![Script::text(REJECT), Script::text(REJECT)],
    ] {
        let dir = root();
        let long = "缺少成本数据，不能判断是否盈利。";
        let mut scripts = vec![Script::text(long), Script::truncated()];
        let count = scripts.len() + tail.len();
        scripts.extend(tail);
        let mock = Mock::new(scripts).await;
        let mut cfg = mock.config(dir.path());
        cfg.async_chat_audit = true;
        let mut agent = ResearchAgent::open(cfg).unwrap();
        let (sink, log) = events();
        let out = agent
            .turn(
                TurnRequest::new("p", "能否判断盈利？限8字"),
                CancellationToken::new(),
                sink,
            )
            .await
            .unwrap();
        assert_eq!(out.status, Status::Partial);
        assert_eq!(mock.requests().len(), count);
        assert_eq!(out.timing.compression_calls, 1);
        assert_eq!(audited_text(&mock.requests()[2]), long);
        let h = agent.history().unwrap();
        assert_eq!(h[0]["text"], long);
        assert_eq!(h[0]["verification"], json!(out.verification));
        assert_ne!(h[0]["status"], "completed");
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, StreamEvent::TurnDelivered { .. }))
                .count(),
            1
        );
    }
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
            Script::text(&bad),
            Script::text(APPROVE),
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
        assert_eq!(audited_text(&mock.requests()[3]), long);
        assert_eq!(pe_agent::released_answer(&json!(a)), Some(long.as_str()));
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
    let mock = Mock::new(vec![
        staged("√0.0075=10%"),
        Script::text(APPROVE),
        Script::text("√0.0075=10%"),
    ])
    .await;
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
    assert_eq!(a.timing.audit_calls, 1);
    assert!(!dir.path().join("exports").exists());
}

#[tokio::test]
async fn only_terminal_answer_is_committed_even_for_legacy_async_hosts() {
    for (verdict, status) in [
        (APPROVE, Status::Completed),
        (REJECT, Status::RevisionChecked),
    ] {
        let dir = root();
        let gate = Arc::new(Notify::new());
        let mut review = Script::text(verdict);
        review.hold = Some(gate.clone());
        let mut scripts = vec![Script::text("须核查应收周转。"), review];
        if verdict == REJECT {
            scripts.push(Script::text("应收和存货分别剩余25、15，须核查账龄和库龄。"));
            scripts.push(Script::checked("应收和存货分别剩余25、15"));
        }
        let mock = Mock::new(scripts).await;
        let mut cfg = mock.config(dir.path());
        cfg.async_chat_audit = true;
        let mut agent = ResearchAgent::open(cfg.clone()).unwrap();
        let (sink, log) = events();
        let handle = tokio::spawn(async move {
            agent
                .turn(
                    TurnRequest::new("p", "评价经营风险"),
                    CancellationToken::new(),
                    sink,
                )
                .await
                .unwrap()
        });
        tokio::time::timeout(Duration::from_secs(3), async {
            while mock.requests().len() < 2 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let reopened = ResearchAgent::open(cfg).unwrap();
        assert!(reopened.history().unwrap().is_empty());
        assert!(!log
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e, StreamEvent::TurnDelivered { .. })));
        gate.notify_one();
        let out = handle.await.unwrap();
        assert_eq!(out.status, status);
        assert_eq!(out.timing.audit_calls, 1);
        assert_eq!(out.timing.revision_rounds, u32::from(verdict == REJECT));
        assert_eq!(out.timing.reconcile_calls, u32::from(verdict == REJECT));
        assert_eq!(reopened.history().unwrap(), [json!(out)]);
        assert!(out.pending_delivery_ms.is_none());
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, StreamEvent::TurnDelivered { .. }))
                .count(),
            1
        );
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
    // The host now reads the attached document before asking the model.
    assert_eq!(a.timing.tool_calls, 10);
    assert_eq!(a.sources[0].args["mode"], "locate");
    assert_eq!(a.sources[1].args["mode"], "page");
    assert!(mock.requests()[0]["messages"]
        .to_string()
        .contains("Revenue 100"));
    let requested = &a.sources[2..];
    // The rejected report_save call counts as a tool call, never as evidence.
    assert_eq!(requested.len(), 7);
    assert!(requested[..4].iter().all(|s| s.ok), "{:?}", requested);
    assert!(!requested[0].result["cells"].as_array().unwrap().is_empty());
    assert!(requested[1].result["scenario_targets"][0]["reliable"] == true);
    assert_eq!(requested[2].result["value"], "10000");
    assert!(requested[3].result["text"]
        .as_str()
        .unwrap()
        .contains("Revenue 100"));
    assert!(requested[4..].iter().all(|r| !r.ok));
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
        assert_eq!(reqs[i]["max_tokens"], 16_384);
    }
    assert_off(&reqs[1]);
    let packet: Value =
        serde_json::from_str(reqs[2]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(packet["report_draft"], short);
    assert!(!packet.to_string().contains("原始背景"));
}

#[tokio::test]
async fn rejected_compressed_report_is_never_saved_or_rewritten() {
    let dir = root();
    let short = "# 正式报告\n\n需核对销售回款。";
    let long = format!("{short}{}", "原始背景".repeat(80));
    let mock = Mock::new(vec![
        staged(&long),
        Script::text(short),
        Script::text(REJECT),
    ])
    .await;
    let out = mock
        .agent(dir.path())
        .turn(
            TurnRequest::new("report", "保存正式报告，最多100字"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial);
    assert!(out.report.is_none());
    assert_eq!(out.text, short);
    assert_eq!(
        out.reviewed_sha256,
        Some(pe_verify::publish::hash(short.as_bytes()))
    );
    assert_eq!(mock.requests().len(), 3);
    assert_eq!(
        (out.timing.repair_calls, out.timing.reconcile_calls),
        (0, 0)
    );
    assert!(pe_agent::released_answer(&json!(out)).is_none());
}

#[tokio::test]
async fn cli_manifest_emits_only_final_answers_and_readable_per_turn_telemetry() {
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
    assert!(rows
        .iter()
        .all(|r| matches!(r["event"].as_str(), Some("turn_delivered" | "telemetry"))));
    assert_eq!(rows[0]["text"], "需要回款证据。");
    assert_eq!(rows[2]["text"], "继续核对应收。");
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
async fn m31_a_repair_packet_and_single_attempt_protect_delivery_and_history() {
    let original = "结论暂缓，先核对回款。";
    let good = "应收剩余25、存货剩余15，回款风险待核。";
    let malformed = "{ \"issues\" : [\"残缺的审稿意见\"";
    for candidate in [
        good,
        malformed,
        &format!("\x60\x60\x60json\n{REJECT}\n\x60\x60\x60"),
    ] {
        let succeeds = candidate == good;
        let scripts = vec![
            Script::text(original),
            Script::text(REJECT),
            Script::text(candidate),
            Script::checked("应收剩余25、存货剩余15"),
        ];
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
        assert_eq!(out.timing.repair_calls, 1);
        let want = if succeeds { good } else { original };
        assert_eq!(out.text, want);
        assert_eq!(
            out.status,
            if succeeds {
                Status::RevisionChecked
            } else {
                Status::Partial
            },
            "{}",
            out.reason
        );
        if !succeeds {
            assert!(out.reason.contains("修订未取得"));
        }
        assert!(pe_agent::qualified_answer(&json!(out)).is_some());
        assert_eq!(agent.history().unwrap()[0]["text"], want);
        assert!(events
            .lock()
            .unwrap()
            .iter()
            .any(|e| matches!(e,StreamEvent::TurnDelivered{text,..} if text==want)));
        let reqs = mock.requests();
        let audit_packet = reqs[1]["messages"][1]["content"].as_str().unwrap();
        let prefix = audit_packet.split_once(",\"protocol\":").unwrap().0;
        {
            let j = 2;
            assert_off(&reqs[j]);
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
                "local_findings",
            ] {
                assert!(packet.get(name).is_some(), "{name}");
            }
            assert!(packet.get("domain_rules").is_none());
            assert_eq!(packet["draft"], original);
            assert_eq!(packet["issues"][0], "遗漏应收和存货的剩余金额，请补全");
        }
        assert_eq!(reqs.len(), if succeeds { 4 } else { 3 });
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
        Script::text(A1),
        Script::text(REJECT),
        Script::text(&long),
        Script::checked("甲公司2024年营业收入"),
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
    assert_eq!(out.status, Status::RevisionChecked, "{}", out.reason);
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 5);
    for i in [0, 1] {
        assert_off(&reqs[i]);
    }
    assert_low(&reqs[2]);
    assert_off(&reqs[3]);
    assert!(audit(&reqs[4]));
    assert_eq!(reqs[4]["max_tokens"], 1536);
    assert_eq!(reqs[4]["thinking"]["type"], "disabled");
    assert!(audit(&reqs[2]) && !audit(&reqs[3]));
    assert_eq!(audited_text(&reqs[2]), A1);
    assert_eq!(out.text, long);
    assert_eq!(out.timing.compression_calls, 0);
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
        (&format!("{core}\n\n未披露的获客成本为98765元。"), false),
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
            Script::text(candidate),
            Script::text(APPROVE),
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
            mock.requests()[3]["messages"][1]["content"]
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
        assert_eq!(check["draft"], want);
        if candidate.contains("98765") {
            assert!(out.reason.contains("缺少依据"));
            assert!(out
                .verification
                .warnings
                .iter()
                .all(|f| !f.claim.contains("98765")));
        }
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        assert_eq!(pe_agent::released_answer(&json!(out)), Some(want));
        if accepted {
            assert_eq!(
                out.verification.visible_chars,
                pe_verify::markdown::visible_char_count(candidate)
            );
            assert_eq!(out.verification.over_limit_by, 0);
            assert!(out
                .verification
                .content_anchors
                .contains(&format!("printed-link:{LINK}")));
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
        // Reject a no-op shortening and send the exact archived draft for review.
        Script::text(ORIGINAL),
        Script::text(r#"{"pass":false,"issues":["扣除资格不足以确认实际缴税时点。"]}"#),
        Script::text(FINAL),
        Script::checked("实际缴税时点仍待核实"),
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
        assert_eq!(
            out.status,
            if i == 4 {
                Status::RevisionChecked
            } else {
                Status::Completed
            },
            "{}",
            out.reason
        );
        if i == 4 {
            assert_eq!(out.text, FINAL);
            assert_eq!(out.timing.compression_calls, 1);
            assert_eq!(out.timing.reconcile_calls, 1);
            assert_eq!((out.timing.repair_calls, out.timing.audit_calls), (1, 1));
        }
    }
    let reqs = mock.requests();
    let packet: Value =
        serde_json::from_str(reqs[12]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(packet["draft"], ORIGINAL);
    assert_eq!(packet["evidence"][0]["ok"], true);
    assert_eq!(
        packet["materials"][FILE]["sha256"],
        "2874a00db23ec75cab8827679dc1e7c107b84750d8fdcc5931cfbcde06195b58"
    );
    assert_eq!(packet["prior_questions"].as_array().unwrap().len(), 4);
    let findings = packet["local_findings"].as_array().unwrap();
    assert!(findings.iter().all(|f| f["code"] != "TaxCashTiming"));
    assert!(!packet["prior_questions"].as_array().unwrap().is_empty());
    let repair: Value =
        serde_json::from_str(reqs[13]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(repair["issues"][0].as_str().unwrap().contains("缴税时点"));
    assert_eq!(repair["draft"], ORIGINAL);
    let history = agent.history().unwrap();
    assert_eq!(history.len(), 5);
    assert_eq!(history[4]["text"], FINAL);
}

#[tokio::test]
async fn m32_a_format_only_request_excludes_draft_evidence_and_cannot_reverse_a_vote() {
    for (invalid, last, expected) in [
        (
            r#"{"pass":"true","issues":[]}"#,
            Script::text(APPROVE),
            Status::Completed,
        ),
        (
            r#"{"pass":"false","issues":["判断错误"]}"#,
            Script::text(APPROVE),
            Status::Partial,
        ),
        (
            r#"{"pass":"true","issues":[]}"#,
            Script::text("仍不合法"),
            Status::Partial,
        ),
        (
            r#"{"pass":"true","issues":[]}"#,
            Script::truncated(),
            Status::Partial,
        ),
    ] {
        let dir = root();
        let body = "应核对客户回款与账龄。";
        let mock = Mock::new(vec![Script::text(body), Script::text(invalid), last]).await;
        let mut agent = mock.agent(dir.path());
        let (sink, events) = events();
        let mut t = TurnRequest::new("format", "分析客户回款风险。");
        t.task = Task::Open;
        let out = agent.turn(t, CancellationToken::new(), sink).await.unwrap();
        assert_eq!(out.status, expected, "{}", out.reason);
        assert_eq!(
            (
                out.timing.audit_calls,
                out.timing.audit_format_calls,
                out.timing.revision_rounds
            ),
            (1, 1, 0)
        );
        assert!(out.timing.stage_tokens.audit_format.input > 0);
        assert_eq!(out.audit.len(), 1);
        assert_eq!(out.text, body);
        let req = mock.requests();
        assert_eq!(req.len(), 3);
        assert!(audit(&req[1]) && audit(&req[2]));
        assert!(!req[2]["messages"].to_string().contains("客户"));
        assert_eq!(req[2]["messages"].as_array().unwrap().len(), 2);
        assert_eq!(req[2]["thinking"]["type"], "disabled");
        assert!(req[2]["max_tokens"].as_i64().unwrap() < 1000);
        assert_eq!(req[2]["messages"][1]["content"], invalid);
        if expected == Status::Partial {
            assert!(!out.reason.contains(invalid));
            assert!(events.lock().unwrap().iter().any(|event| matches!(
                event,
                StreamEvent::AuditCompleted {
                    verdict: AuditVerdict::Unavailable,
                    reason: Some(_)
                }
            )));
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
    let short = format!(
        "营业收入约3,492亿元（《公告.txt》L1）。[官方公告]({LINK})。另见 brief.pdf 物理页1。"
    );
    let long = format!(
        "营业收入349,246百万元（《公告.txt》L1）。[官方公告]({LINK})。另见 brief.pdf 物理页1。{}",
        "背景".repeat(140)
    );
    for (first, feedback) in [
        (
            "营业收入约3,492亿元（《公告.txt》L1）。另见 brief.pdf 物理页1。".to_owned(),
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
            Script::text(&first),
            Script::text(APPROVE),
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
            .matched_anchors
            .iter()
            .any(|f| f.value.to_string() == "349246"));
        let req = mock.requests();
        assert_eq!(req.len(), 4);
        assert_eq!(audited_text(&req[3]), out.text);
        assert_eq!(
            pe_agent::released_answer(&json!(out)),
            Some(out.text.as_str())
        );
        assert!(out.reason.contains(feedback), "{}", out.reason);
        let user = req[2]["messages"][1]["content"].as_str().unwrap();
        assert!(
            user.ends_with(&long)
                && user.contains(&format!("printed-link:{LINK}"))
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

#[tokio::test]
async fn scenarios_run_locally_before_writing_and_are_reviewable() {
    let dir = root();
    let args = json!({"kind":"margin","price":10,"unit_cost":6,"volume_change_pct":20,"price_change_pct":-10,"cost_change_pct":0});
    let body = "收入增长8.00%，毛利额下降10.00%，新毛利率33.33%。";
    let mock = Mock::new(vec![
        Script::text(&args.to_string()),
        Script::text(body),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    let mut r = TurnRequest::new(
        "margin",
        "计算售价从10降至9、单位成本维持6、销量增20%后的收入及毛利变化。",
    );
    r.task = Task::Open;
    let out = a
        .turn(r, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.timing.intent_calls, 1);
    assert_eq!(out.timing.tool_calls, 1);
    assert_eq!(out.sources[0].name, "scenario_calc");
    let wire = mock.requests();
    assert_eq!(wire[0]["response_format"]["type"], "json_object");
    assert!(wire[1]["messages"].to_string().contains("gross_change_pct"));
    let packet: Value =
        serde_json::from_str(wire[2]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(packet["evidence"][0]["result"], out.sources[0].result);
    assert_eq!(out.text, body);
}

#[tokio::test]
async fn unreadable_attachment_cannot_pass_by_plausible_text() {
    let dir = root();
    let f = dir.path().join("damaged.pdf");
    std::fs::write(&f, "not a pdf file").unwrap();
    let m = Mock::new(vec![Script::text("该企业盈利稳定。")]).await;
    let mut a = m.agent(dir.path());
    a.import(&f).unwrap();
    let mut q = TurnRequest::new("broken", "根据附件年报，分析业绩。");
    q.files.push("damaged.pdf".into());
    let v = a
        .turn(q, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(v.status, Status::Partial);
    assert!(v
        .verification
        .blocking_issues
        .iter()
        .any(|f| f.code == Code::MissingPrimarySource));
    assert_eq!(m.requests().len(), 1);
}

#[tokio::test]
async fn revised_files_cannot_reappear_via_history_or_audit() {
    let dir = root();
    let f = dir.path().join("财务摘要.txt");
    std::fs::write(&f, "obsolete_unreadable_version").unwrap();
    let m = Mock::new(vec![
        Script::text("初稿需补充口径，旧项目的回款风险偏高。"),
        Script::text(APPROVE),
        Script::calls(vec![("history_search", json!({}))], "回看历史"),
        Script::text("新版仍需核对口径。"),
        Script::text(APPROVE),
        Script::text("只讨论题设。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut c = m.config(dir.path());
    c.enable_web = true;
    let mut a = ResearchAgent::open(c).unwrap();
    for (id, question) in [
        ("old", "根据材料分析风险。"),
        ("new", "回查原件，再分析风险。"),
        ("isolated", "仅用题设，说明高毛利是否意味着有护城河。"),
    ] {
        if id == "new" {
            std::fs::write(&f, "latest_source_is_current").unwrap();
        }
        a.import(&f).unwrap();
        let mut q = TurnRequest::new(id, question);
        q.task = Task::Open;
        q.files.push("财务摘要.txt".into());
        let out = a
            .turn(q, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        if id == "isolated" {
            assert!(out.sources.is_empty());
        }
    }
    let req = m.requests();
    assert!(req[0]["messages"]
        .to_string()
        .contains("obsolete_unreadable_version"));
    for msg in &req[2..] {
        assert!(!msg["messages"].to_string().contains("旧项目的回款风险偏高"));
        assert!(!msg["messages"]
            .to_string()
            .contains("obsolete_unreadable_version"));
    }
    for msg in &req[2..5] {
        assert!(msg["messages"]
            .to_string()
            .contains("latest_source_is_current"));
    }
    for msg in &req[5..] {
        assert!(!msg["messages"]
            .to_string()
            .contains("latest_source_is_current"));
        assert!(!msg["messages"].to_string().contains("新版仍需核对口径"));
        assert!(!msg["tools"].to_string().contains("web_fetch"));
        assert!(!msg["tools"].to_string().contains("text_read"));
    }
}

#[tokio::test]
async fn workbook_overview_reads_cells_not_just_metadata() {
    let dir = root();
    let mock = Mock::new(vec![Script::text("请先核对口径。"), Script::text(APPROVE)]).await;
    let mut a = mock.agent(dir.path());
    a.import(book()).unwrap();
    let mut q = bound("sheet", "看一下附件，梳理业务。");
    q.task = Task::Open;
    let out = a
        .turn(q, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert!(out
        .sources
        .iter()
        .any(|r| r.args["mode"] == "range" && pe_agent::has_source_content(&r.name, &r.result)));
    assert!(mock.requests()[0]["messages"].to_string().contains("IS!B2"));
}

#[tokio::test]
async fn automatic_filing_search_is_opt_in_and_never_uses_private_file_names() {
    let dir = root();
    let file = dir.path().join("远洋科技_2022年报_内部甲组.pdf");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/brief.pdf"),
        &file,
    )
    .unwrap();
    let mock = Mock::new(vec![
        Script::endpoint("/v1/tools/search", json!({"results":[]})),
        Script::text("未核到原始链接。"),
        Script::text(APPROVE),
        Script::text("已只查附件。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.enable_web = true;
    let mut a = ResearchAgent::open(cfg).unwrap();
    a.import(&file).unwrap();
    for (id, question, allow) in [
        (
            "allowed",
            "请根据附件核对远洋科技2022年度报告并附官方链接。",
            true,
        ),
        (
            "offline",
            "请根据附件核对远洋科技2022年度报告并附官方链接。不要联网。",
            false,
        ),
    ] {
        let mut t = TurnRequest::new(id, question);
        t.task = Task::Open;
        t.files = vec![file.file_name().unwrap().to_str().unwrap().to_owned()];
        let out = a
            .turn(t, CancellationToken::new(), events().0)
            .await
            .unwrap();
        let query = out.sources.iter().find(|s| s.name == "deepseek_search");
        assert_eq!(query.is_some(), allow, "{} {:?}", out.reason, out.status);
        if let Some(s) = query {
            assert_eq!(s.args["query"], "远洋科技 2022年 年度报告 全文 官方 PDF");
        }
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
    }
    let requests = mock.requests();
    assert_eq!(requests.len(), 5);
    assert!(!requests[0].to_string().contains("内部甲组"));
}

#[tokio::test]
async fn fictional_pair_stays_separate_until_explicit_return_to_filing() {
    let dir = root();
    let f = dir.path().join("南海实业_摘要.txt");
    std::fs::write(&f, "issuer_only_durable_evidence").unwrap();
    let mock = Mock::new(vec![
        Script::text("南海实业回款情况需要继续跟踪。"),
        Script::text(APPROVE),
        Script::text("虚构两者的现金可以覆盖分红。"),
        Script::text(APPROVE),
        Script::calls(vec![("history_search", json!({}))], "对照"),
        Script::text("现金期限相同且估值可比时再看负债。"),
        Script::text(APPROVE),
        Script::text("回到实际资料核对。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut config = mock.config(dir.path());
    config.enable_web = true;
    let mut agent = ResearchAgent::open(config).unwrap();
    let name = agent.import(&f).unwrap();
    for (id, q) in [
        ("issuer", "根据附件分析南海实业。"),
        (
            "pair",
            "虚构案例，A现金65，B现金28，均分红8。讨论现金约束。",
        ),
        (
            "choice",
            "什么条件偏好A类现金特征，什么条件下B更优？结合估值和负债。",
        ),
        ("return", "回到真实公司，核对原件。"),
    ] {
        let mut req = TurnRequest::new(id, q);
        req.task = Task::Open;
        req.files.push(name.clone());
        let out = agent
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
    }
    let sent = mock.requests();
    assert_eq!(sent.len(), 9);
    for request in &sent[2..7] {
        let msgs = request["messages"].to_string();
        assert!(msgs.contains("A现金65"), "{msgs}");
        assert!(!msgs.contains("南海实业") && !msgs.contains("issuer_only_durable_evidence"));
        assert!(!request["tools"].to_string().contains("web_fetch"));
    }
    assert!(sent[7]["messages"]
        .to_string()
        .contains("issuer_only_durable_evidence"));
    assert_eq!(agent.history().unwrap().len(), 4);
}

#[tokio::test]
async fn original_risk_baseline_precedes_publication_and_repair_has_full_precision() {
    let dir = root();
    let orig = json!({"kind":"portfolio","correlation":1,"return_a_pct":6,"return_b_pct":5,"weight_a_pct":50,
        "volatility_a_pct":10,"volatility_b_pct":20});
    let mut alt = orig.clone();
    alt["correlation"] = json!(-1);
    alt["baseline"] = orig.clone();
    let mut stress = orig.clone();
    stress["volatility_a_pct"] = json!(60);
    let right = "组合波动率40%，较原始情景升高25个百分点。";
    let wrong = "组合波动率40%，较原始情景升高35个百分点。";
    let mock = Mock::new(vec![
        Script::text(&orig.to_string()),
        Script::text("组合波动率15%。"),
        Script::text(APPROVE),
        Script::text(&alt.to_string()),
        Script::text("组合波动率5%。"),
        Script::text(APPROVE),
        Script::text(&stress.to_string()),
        Script::text(wrong),
        Script::text(APPROVE),
        Script::text(right),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.async_chat_audit = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    for (id, q) in [
        (
            "original",
            "A和B各一半，收益6%、5%，波动率10%、20%，相关系数1，计算组合波动率。",
        ),
        ("alternative", "改相关系数为−1，重算波动率。"),
        (
            "comparison",
            "相关系数回到1，A的波动率改为60%，重算组合波动率并与原始情景比较。",
        ),
    ] {
        let mut req = TurnRequest::new(id, q);
        req.task = Task::Open;
        let out = agent
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        if id == "comparison" {
            assert_eq!(out.text, right, "{}", out.reason);
            assert_eq!(out.sources[0].result["baseline"]["correlation"], "1");
            assert_eq!(out.timing.repair_calls, 1);
        }
        agent.finish_background().await.unwrap();
    }
    let stored = agent.history().unwrap();
    assert_eq!(stored[2]["text"], right);
    assert_eq!(stored[2]["status"], "locally_rechecked");
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 10);
    assert!(reqs[8]["messages"].to_string().contains("25.00"));
    assert_eq!(audited_text(&reqs[8]), wrong);
    assert!(reqs[9]["messages"].to_string().contains("25.00"));
}

#[tokio::test]
async fn explicit_margin_reprices_before_writing_and_rejects_bad_headlines() {
    let dir = root();
    let body = "收入+4.00%，毛利额−56.67%，新毛利率12.50%，毛利率下降17.50个百分点。";
    let mock = Mock::new(vec![
        Script::text("毛利额增长20%。"),
        Script::text(APPROVE),
        Script::text(body),
    ])
    .await;
    let mut agent = mock.agent(dir.path());
    let mut req = TurnRequest::new(
        "changes",
        "销量增30%、单价降20%，单位成本不变，原毛利率30%。计算收入、毛利额及毛利率变化。",
    );
    req.task = Task::Open;
    let out = agent
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::LocallyRechecked, "{}", out.reason);
    assert_eq!(out.text, body);
    assert_eq!(out.timing.intent_calls, 0);
    assert_eq!(out.timing.repair_calls, 1);
    assert_eq!(out.sources[0].result["inputs"]["kind"], "margin");
    assert!(mock.requests()[1]["messages"]
        .to_string()
        .contains("-56.67"));
    assert_eq!(audited_text(&mock.requests()[1]), "毛利额增长20%。");
    assert!(mock.requests()[2]["messages"]
        .to_string()
        .contains("-56.67"));
}

#[tokio::test]
async fn no_rebuild_or_second_review_after_a_single_evidence_based_revision() {
    let wrong = "无依据的初始推断。";
    let disputed = "未确认的二次推断。";
    let limited="甲公司2024年营业收入为100亿元（IS!B2）。仅凭收入无法推出回款改善，需核对销售收现和应收账龄。";
    for body in [limited, disputed, "√0.0075=10%。"] {
        let dir = root();
        let mock = Mock::new(vec![
            Script::calls(vec![range("IS!A1:C3")], "查阅表格"),
            Script::text(wrong),
            Script::text(REJECT),
            Script::text(body),
            if body == limited {
                Script::checked("仅凭收入无法推出回款改善")
            } else {
                Script::text(r#"{"checks":[{"id":1,"state":"open","quote":"未确认的二次推断","reason":"仍缺收现依据。"}]}"#)
            },
        ])
        .await;
        let mut config = mock.config(dir.path());
        config.require_chat_review = true;
        let mut agent = ResearchAgent::open(config).unwrap();
        agent.import(book()).unwrap();
        let mut request = bound(
            "case",
            "根据甲公司经营简表，给出2024年收入和依据，判断能否证明回款改善。",
        );
        request.task = Task::Open;
        let (sink, log) = events();
        let out = agent
            .turn(request, CancellationToken::new(), sink)
            .await
            .unwrap();
        let requests = mock.requests();
        assert_eq!(
            out.status,
            if body != limited {
                Status::Partial
            } else {
                Status::RevisionChecked
            },
            "{}",
            out.reason
        );
        assert_eq!(requests.len(), if body.starts_with('√') { 4 } else { 5 });
        assert_eq!(out.timing.audit_calls, 1);
        assert_eq!(out.timing.repair_calls, 1);
        assert_eq!(
            out.timing.reconcile_calls,
            u32::from(!body.starts_with('√'))
        );
        assert_eq!(
            (out.timing.audit_rounds, out.timing.revision_rounds),
            (1, 1)
        );
        let repair = &requests[3]["messages"];
        assert!(repair.to_string().contains(wrong));
        assert!(repair.to_string().contains("IS!B2"));
        assert_eq!(out.text, if body.starts_with('√') { wrong } else { body });
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|e| matches!(e, StreamEvent::TurnDelivered { .. }))
                .count(),
            1
        );
        let saved = agent.history().unwrap();
        assert_eq!(pe_agent::released_answer(&saved[0]), None);
    }
}

#[tokio::test]
async fn rejected_prose_and_review_quotes_are_not_evidence_for_followups() {
    let dir = root();
    let rejected = "独有的错误叙述甲方必定还款。";
    let mock = Mock::new(vec![
        Script::text(rejected),
        Script::text(REJECT),
        Script::text(rejected),
        Script::calls(vec![("history_search", json!({"keyword":"账期"}))], "定位"),
        Script::text("需核实实际收款凭证。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.require_chat_review = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    let first = agent
        .turn(
            TurnRequest::new("one", "如何判断账期变化？"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(first.status, Status::Partial);
    let second = agent
        .turn(
            TurnRequest::new("two", "接着看需要补什么凭证。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(second.status, Status::Completed, "{}", second.reason);
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 6);
    for r in &reqs[3..] {
        assert!(r.to_string().contains("如何判断账期变化"));
        assert!(r.to_string().contains(rejected));
        assert!(r.to_string().contains("遗漏应收和存货的剩余金额"));
    }
    let audit: Value =
        serde_json::from_str(reqs[5]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(audit["prior_answers"], json!([""]));
    assert_eq!(audit["prior_unverified"][0]["answer"], rejected);
    assert!(audit["prior_views"].is_null());
    for field in ["previous_evidence", "disclosure_index", "input_check"] {
        assert!(!audit[field].to_string().contains(rejected));
    }
}

#[tokio::test]
async fn alternate_wire_styles_keep_the_same_review_and_do_not_route_deepseek_tools() {
    use pe_agent::ApiStyle;
    for (id, style, qwen) in [
        ("qwen-plus", ApiStyle::Auto, true),
        ("local/model", ApiStyle::Qwen, true),
        ("custom-model", ApiStyle::Auto, false),
        ("qwen-custom", ApiStyle::OpenAi, false),
    ] {
        let mock = Mock::new(vec![
            Script::calls(
                vec![("calc", json!({"expression":"3+5"}))],
                "不得进入其他供应商的消息字段",
            ),
            Script::text("应收增加需要进一步核实。"),
            Script::text(APPROVE),
        ])
        .await;
        let temp = root();
        let mut config = mock.config(temp.path());
        config.model = id.into();
        config.api_style = style;
        config.require_chat_review = true;
        config.enable_web = true;
        let mut agent = ResearchAgent::open(config).unwrap();
        let (sink, _) = events();
        let mut q = TurnRequest::new("check", "评价现金流风险");
        q.online = Some(true);
        let out = agent.turn(q, CancellationToken::new(), sink).await.unwrap();
        assert_eq!(out.status, Status::Completed);
        let requests = mock.requests();
        assert_eq!(requests.len(), 3);
        let tools = requests[0]["tools"].as_array().unwrap();
        assert!(tools.iter().any(|t| t["function"]["name"] == "web_fetch"));
        assert!(tools
            .iter()
            .any(|t| t["function"]["name"] == "anysearch_search"));
        for r in &requests {
            assert_eq!(r["model"], id);
            assert!(r.get("thinking").is_none() && r.get("reasoning_effort").is_none());
            assert!(!r.to_string().contains("reasoning_content"));
            assert!(!r["tools"].to_string().contains("deepseek_"));
            assert_eq!(r.get("enable_thinking").is_some(), qwen);
        }
        if qwen {
            assert_eq!(requests[0]["enable_thinking"], false);
            assert_eq!(requests[2]["enable_thinking"], true);
            assert!(requests[2].get("response_format").is_none());
        }
        assert!(requests[2]["messages"]
            .to_string()
            .contains("应收增加需要进一步核实"));
    }
}

#[tokio::test]
async fn topic_words_do_not_inject_answers_into_any_model_stage() {
    // Exercise the actual outbound messages, including a follow-up on a different
    // subject. History must remain available as data, not as new instructions.
    let first = "研究封装工艺、存货、分红、续费和投资证伪。资料还缺什么？";
    let next = "换个话题。如何核对机场客流口径？限150字。";
    let final_text = "核对进出港旅客是否重复计数，确认中转客和过站客是否纳入。";
    let short = "核对进出港旅客是否重复计数。";
    let long = format!("{final_text}{}", "另需查清统计时点。".repeat(30));
    for model in ["deepseek-flash", "qwen-plus", "local-test"] {
        let mock = Mock::new(vec![
            Script::text("请提供同一期间的原始报表与经营记录。"),
            Script::text(APPROVE),
            Script::text(&long),
            Script::text(short),
            Script::text(r#"{"pass":false,"issues":["需要说明中转客的处理"]}"#),
            Script::text(final_text),
            Script::checked("确认中转客和过站客是否纳入"),
        ])
        .await;
        let dir = root();
        let mut cfg = mock.config(dir.path());
        cfg.model = model.into();
        cfg.require_chat_review = true;
        let mut agent = ResearchAgent::open(cfg).unwrap();
        for (id, q) in [("first", first), ("next", next)] {
            let mut req = TurnRequest::new(id, q);
            req.task = Task::Open;
            req.online = Some(false);
            let out = agent
                .turn(req, CancellationToken::new(), events().0)
                .await
                .unwrap();
            assert_eq!(
                out.status,
                if id == "next" {
                    Status::RevisionChecked
                } else {
                    Status::Completed
                },
                "{model} {}",
                out.reason
            );
            if id == "next" {
                assert_eq!(out.text, final_text);
                assert_eq!(out.timing.repair_calls, 1);
                assert_eq!(out.timing.compression_calls, 1);
                assert_eq!(out.timing.reconcile_calls, 1);
            }
        }
        let rs = mock.requests();
        assert_eq!(rs.len(), 7);
        // Qwen's thinking mode omits response_format on the full audit.
        let packet: Value =
            serde_json::from_str(rs[4]["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(packet["draft"], short);
        assert_eq!(audit(&rs[4]), !model.starts_with("qwen"));
        assert_eq!(rs[6]["response_format"]["type"], "json_object");
        if model.starts_with("qwen") {
            assert_eq!(rs[6]["enable_thinking"], false);
        }
        assert!(rs[2]["messages"].to_string().contains(first));
        for r in rs {
            let text = r["messages"].to_string();
            for marker in [
                "domain_rules",
                "research_guidance",
                "unidentified_balances",
                "原情景指",
                "每10股",
                "缴税时点",
                "观察窗口",
                "最大损失",
                "其余应收",
                "其余存货",
                "待核余额",
                "晶体管制程密度",
                "评分标准",
            ] {
                assert!(!text.contains(marker), "{model} {marker}");
            }
        }
    }
}

#[path = "cases/continuity.rs"]
mod continuity;

#[path = "cases/retry.rs"]
mod retry;

#[path = "cases/m61.rs"]
mod m61;

#[path = "cases/m611.rs"]
mod m611;

#[path = "cases/revision.rs"]
mod revision;

#[tokio::test]
async fn review_cannot_swap_verified_identifiers() {
    let source = "原始记录如下\n555 0092\n【收款】账户：柳岸，余额 7 元。\n123 6713\n【收款】账户：青桥，余额 3 元。";
    let summary = "两笔记录均已收到。";
    let question = "按柳岸、青桥的顺序，写出各自紧邻的前一个四位编号。";
    let correct = "柳岸：0092。\n青桥：6713。";
    let swapped = "柳岸：6713。\n青桥：0092。";
    let reject = r#"{"pass":false,"issues":["两个编号反了，请调换。"]}"#;
    let expected = json!({"柳岸":"0092","青桥":"6713"});
    for background in [false, true] {
        let dir = root();
        let mock = Mock::new(vec![
            Script::text(summary),
            Script::text(APPROVE),
            Script::text(correct),
            Script::text(reject),
            Script::text(swapped),
            Script::text(APPROVE),
        ])
        .await;
        let mut cfg = mock.config(dir.path());
        cfg.async_chat_audit = background;
        let mut agent = ResearchAgent::open(cfg).unwrap();
        for (id, q) in [("source", source), ("lookup", question)] {
            agent
                .turn(
                    TurnRequest::new(id, q),
                    CancellationToken::new(),
                    events().0,
                )
                .await
                .unwrap();
            agent.finish_background().await.unwrap();
        }
        let result = &agent.history().unwrap()[1];
        assert_eq!(result["text"], correct);
        assert_eq!(
            result["status"],
            json!(Status::Completed),
            "{}",
            result["reason"]
        );
        assert_eq!(result["timing"]["repair_calls"], 1);
        assert_eq!(result["timing"]["audit_calls"], 2);
        let calls = mock.requests();
        assert_eq!(calls.len(), 6);
        for request in &calls[3..] {
            let packet: Value =
                serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
            assert_eq!(packet["source_adjacent_ids"]["values"], expected);
            assert_eq!(packet["draft"], correct);
        }
    }
}

#[tokio::test]
async fn incorrect_identifier_is_repaired_and_reviewed_again() {
    let good = "长川：0008。";
    let mock = Mock::new(vec![
        Script::text("长川：8。"),
        Script::text(APPROVE),
        Script::text(good),
        Script::text(APPROVE),
    ])
    .await;
    let dir = root();
    let mut agent = mock.agent(dir.path());
    let out = agent
        .turn(
            TurnRequest::new(
                "id",
                "列出长川左侧的单号。\n0022 0008\n【成交】客户：长川。",
            ),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.text, good);
    assert_eq!(out.timing.audit_calls, 2);
    assert_eq!(out.timing.repair_calls, 1);
    let requests = mock.requests();
    assert!(requests[1]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("AdjacentIdMismatch"));
    assert!(audit(&requests[3]));
}

fn tokenize(n: u64) -> Script {
    Script::endpoint("/llm/tokenize", json!({"count":n,"max_model_len":524288}))
}

fn qwen_agent(mock: &Mock, directory: &Path) -> ResearchAgent {
    let mut config = mock.config(directory);
    let base = format!(
        "{}/llm/v1",
        mock.endpoint.trim_end_matches("/chat/completions")
    );
    pe_agent::LocalQwen4::autodl(&base, Some("autodl-test-key".into()))
        .unwrap()
        .configure(&mut config)
        .unwrap();
    config.repair_thinking = pe_agent::ThinkingLevel::High;
    config.primary_thinking = pe_agent::ThinkingLevel::High;
    ResearchAgent::open(config).unwrap()
}

#[tokio::test]
async fn qwen_limit_rejects_before_generation_and_allows_shorter_retry() {
    let mock = Mock::new(vec![
        tokenize(491521),
        tokenize(491520),
        Script::text("应核对回款。"),
        tokenize(1630),
        Script::text(APPROVE),
    ])
    .await;
    let dir = root();
    let mut agent = qwen_agent(&mock, dir.path());
    let failed = agent
        .turn(
            TurnRequest::new("large", "超长原题"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(failed.status, Status::Failed);
    assert!(failed.reason.contains("491521") && failed.reason.contains("491520"));
    assert_eq!(failed.timing.primary_calls, 0);
    assert_eq!(mock.requests().len(), 1);
    let next = agent
        .turn(
            TurnRequest::new("retry", "分析客户回款风险"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(next.status, Status::Completed, "{}", next.reason);
    let requests = mock.requests();
    assert_eq!(requests.len(), 5);
    assert!(!requests[1..]
        .iter()
        .any(|r| r.to_string().contains("超长原题")));
    assert_eq!(agent.history().unwrap().len(), 2);
}

#[tokio::test]
async fn qwen_recounts_tool_round_then_audits_repairs_and_reaudits() {
    let mock = Mock::new(vec![
        tokenize(1200),
        Script::calls(vec![("materials", json!({}))], "先列材料"),
        tokenize(503000),
        tokenize(491520),
        Script::text("应核查回款。"),
        tokenize(4200),
        Script::text(REJECT),
        tokenize(4300),
        Script::text("应核查回款和存货库龄。"),
        tokenize(4500),
        Script::text(APPROVE),
    ])
    .await;
    let dir = root();
    let mut agent = qwen_agent(&mock, dir.path());
    let out = agent
        .turn(
            TurnRequest::new("review", "请分析客户回款和存货风险"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.text, "应核查回款和存货库龄。");
    assert_eq!(out.timing.audit_calls, 2);
    assert_eq!(out.timing.repair_calls, 1);
    let r = mock.requests();
    assert_eq!(r.len(), 11);
    let mut before = r[2].clone();
    let turns = before["messages"].as_array_mut().unwrap();
    let call = turns.iter_mut().find(|v| v["role"] == "assistant").unwrap();
    assert!(call.as_object_mut().unwrap().remove("reasoning").is_some());
    assert_eq!(before, r[3]);
    assert_eq!(r[3]["messages"], r[4]["messages"]);
    assert_eq!(r[4]["max_tokens"], 32768);
    assert_eq!(r[8]["max_tokens"], 32768);
    assert_eq!(r[4]["thinking_token_budget"], 24576);
    assert_eq!(r[8]["thinking_token_budget"], 24576);
    // Thinking Qwen uses a prompt-level JSON protocol without response_format.
    for (request, expected) in [(&r[6], "应核查回款。"), (&r[10], out.text.as_str())] {
        assert_eq!(request["chat_template_kwargs"]["enable_thinking"], true);
        assert!(request.get("response_format").is_none());
        let packet: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert!(packet["protocol"].is_string());
        assert_eq!(packet["draft"], expected);
    }
}

#[tokio::test]
async fn qwen_rejects_unmeasurable_inputs_and_over_budget_reviews() {
    for script in [
        Script::endpoint("/llm/tokenize", json!({})),
        Script::endpoint(
            "/llm/tokenize",
            json!({"count":491520,"max_model_len":524287}),
        ),
    ] {
        let mock = Mock::new(vec![script]).await;
        let dir = root();
        let mut agent = qwen_agent(&mock, dir.path());
        let out = agent
            .turn(
                TurnRequest::new("invalid", "分析回款"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(out.status, Status::Failed);
        assert_eq!(out.timing.primary_calls, 0);
        assert_eq!(mock.requests().len(), 1);
    }
    let mock = Mock::new(vec![
        tokenize(491000),
        Script::text("应核对回款。"),
        tokenize(491521),
    ])
    .await;
    let dir = root();
    let mut agent = qwen_agent(&mock, dir.path());
    let out = agent
        .turn(
            TurnRequest::new("limit", "分析客户回款风险"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.audit.last(), Some(&AuditVerdict::Unavailable));
    assert!(out.reason.contains("491521"), "{}", out.reason);
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn interactive_workbook_keeps_complete_analysis_after_two_rejections() {
    let dir = root();
    let final_body = format!("{A1}\n\n仍需结合业务变化核对回款和存货。");
    let mock = Mock::new(vec![
        Script::text(A1),
        Script::text(REJECT),
        Script::text(&format!("{A1}\n\n需结合业务变化核对回款。")),
        Script::text(REJECT),
        Script::text(&final_body),
        Script::text(REJECT),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.recheck_workbooks = true;
    cfg.require_chat_review = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    agent.import(book()).unwrap();
    let mut q = bound("twice", "请读表并给出经营分析。");
    q.task = Task::Open;
    let out = agent
        .turn(q, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial, "{}", out.reason);
    assert_eq!(out.timing.revision_rounds, 2, "{}", out.reason);
    assert_eq!(out.text, final_body, "{}", out.reason);
    assert!(out.withheld_workbook.is_none());
    let mut row = json!(out);
    let (shown, notice) = pe_agent::workbench_answer(&row).unwrap();
    assert_eq!(shown, final_body);
    assert!(!notice.items.is_empty());
    assert!(pe_agent::released_answer(&row).is_none());
    row["text"] = json!("篡改正文");
    assert!(pe_agent::workbench_answer(&row).is_none());
}

#[tokio::test]
async fn explicit_interactive_export_gets_a_marked_draft_without_approval() {
    let dir = root();
    let mock = Mock::new(vec![
        staged("原始报告正文。"),
        Script::text(REJECT),
        Script::text("修订后完整报告正文。"),
        Script::text(REJECT),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.allow_report_drafts = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    let out = agent
        .turn(
            TurnRequest::new("draft", "请保存报告"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial, "{}", out.reason);
    let receipt = out.report.as_ref().unwrap();
    assert!(receipt.draft);
    let body = std::fs::read_to_string(dir.path().join(&receipt.path)).unwrap();
    assert!(body.starts_with("> **待核验草稿**"));
    assert!(body.ends_with(&out.text));
    assert_eq!(pe_verify::publish::hash(body.as_bytes()), receipt.sha256);
    let mut row = json!(out);
    assert!(pe_agent::workbench_answer(&row)
        .unwrap()
        .1
        .items
        .iter()
        .any(|item| item.detail.contains("草稿")));
    row["status"] = json!("completed");
    assert!(pe_agent::released_answer(&row).is_none());
}
