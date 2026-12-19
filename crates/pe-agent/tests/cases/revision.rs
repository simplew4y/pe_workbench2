use super::*;

const QUESTION: &str = "本期有扩产计划，能推出产销增长吗？";
const DRAFT: &str = "未公开的首稿。扩产必然带来收入增长。";
const REVISED: &str = "仍需查投产进度。产能增加即可证明销量增长。";
const ISSUES: &str = r#"{"pass":false,"issues":["未交代投产进度","产能并不等于销量"]}"#;
const OPEN: &str = r#"{"checks":[
{"id":2,"state":"open","quote":"产能增加即可证明销量增长","reason":"仍把生产能力当成了实际销售，缺少出货证据。"},
{"id":1,"state":"fixed","quote":"需查投产进度","reason":"已指出投产进度待核。"}]}"#;

fn scripts() -> Vec<Script> {
    vec![
        Script::text(DRAFT),
        Script::text(ISSUES),
        Script::text(REVISED),
    ]
}
async fn run(s: Vec<Script>) -> (pe_agent::TurnOutcome, Vec<Value>) {
    let d = root();
    let server = Mock::new(s).await;
    let result = server
        .agent(d.path())
        .turn(
            TurnRequest::new("edits", QUESTION),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    (result, server.requests())
}

#[tokio::test]
async fn only_unresolved_points_follow_the_exact_revised_answer_into_history() {
    let mut s = scripts();
    s.extend([
        Script::text(OPEN),
        Script::text("还缺发货单。"),
        Script::text(APPROVE),
    ]);
    let mock = Mock::new(s).await;
    let d = root();
    let mut agent = mock.agent(d.path());
    let out = agent
        .turn(
            TurnRequest::new("one", QUESTION),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.text, REVISED);
    assert_eq!(out.timing.audit_rounds, 1);
    assert_eq!(out.timing.revision_rounds, 1);
    assert_eq!(out.timing.reconcile_calls, 1);
    assert_eq!(out.timing.stage_tokens.reconcile.input, 15);
    assert_eq!(out.timing.input_tokens, 60);
    assert_eq!(out.timing.generations.last().unwrap().phase, "reconcile");
    assert_eq!(out.audit.len(), 1);
    assert_eq!(
        out.reviewed_sha256,
        Some(pe_verify::publish::hash(DRAFT.as_bytes()))
    );
    let saved = json!(out);
    let (body, notice) = pe_agent::qualified_answer(&saved).unwrap();
    assert_eq!(body, REVISED);
    assert!(notice.title.contains("仍有 1 项"));
    let user = json!(notice);
    assert_eq!(user["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        user["items"][0]["quotes"],
        json!(["产能增加即可证明销量增长"])
    );
    assert!(!user.to_string().contains("投产进度"));
    assert!(pe_agent::released_answer(&saved).is_none());
    assert_eq!(mock.requests().len(), 4);
    let wire = mock.requests().pop().unwrap();
    assert!(wire.get("tools").is_none());
    assert_eq!(wire["messages"].as_array().unwrap().len(), 2);
    let pkt: Value =
        serde_json::from_str(wire["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert_eq!(
        pkt,
        json!({"question":QUESTION,"revision":REVISED,"issues":[
        {"id":1,"issue":"未交代投产进度"},{"id":2,"issue":"产能并不等于销量"}]})
    );
    drop(agent);
    let mut reopened = mock.agent(d.path());
    assert_eq!(reopened.history().unwrap()[0], saved);
    let next = reopened
        .turn(
            TurnRequest::new("two", "接上文，还要找哪些证据？"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(next.status, Status::Completed);
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 6);
    for req in &reqs[4..] {
        let text = req["messages"].to_string();
        assert!(text.contains(REVISED) && text.contains("缺少出货证据"));
        assert!(!text.contains("已指出投产进度") && !text.contains(DRAFT));
    }
}

#[tokio::test]
async fn missing_duplicate_unknown_or_invalid_votes_do_not_trigger_a_second_attempt() {
    for raw in [
        r#"{"checks":[]}"#.to_string(),
        APPROVE.to_string(),
        OPEN.replace("\"id\":2", "\"id\":1"),
        OPEN.replace("\"id\":2", "\"id\":99"),
        OPEN.replace("\"open\"", "true"),
        OPEN.replace("已指出投产进度待核。", "UnsupportedValue 不应传给用户"),
        OPEN.replace("已指出投产进度待核。", "调用 pdf_read"),
        OPEN.replace("仍把生产能力当成了实际销售，缺少出货证据。", ""),
        OPEN.replace("\"checks\":", "\"pass\":true,\"checks\":"),
    ] {
        let mut s = scripts();
        s.push(Script::text(&raw));
        let (out, requests) = run(s).await;
        assert_eq!(requests.len(), 4);
        assert_eq!(out.status, Status::Partial);
        let receipt = json!(out);
        let (body, notice) = pe_agent::qualified_answer(&receipt).unwrap();
        assert_eq!(body, REVISED);
        assert_eq!(receipt["revision_check"]["status"], "unavailable");
        assert!(notice.title.contains("复核未完成"));
        assert!(notice.items[0].quotes.is_empty());
        assert!(!json!(notice).to_string().contains("UnsupportedValue"));
        assert!(pe_agent::released_answer(&receipt).is_none());
    }
}

#[tokio::test]
async fn a_stale_quote_cannot_validate_or_highlight_the_wrong_sentence() {
    let mut s = scripts();
    s.push(Script::text(
        &OPEN
            .replace("\"open\"", "\"fixed\"")
            .replace("产能增加即可证明销量增长", "旧稿独有文字"),
    ));
    let (out, _) = run(s).await;
    assert_eq!(out.status, Status::Partial);
    let receipt = json!(out);
    let (_, notice) = pe_agent::qualified_answer(&receipt).unwrap();
    assert_eq!(notice.items.len(), 1);
    assert!(notice.items[0].quotes.is_empty());
    assert!(!json!(notice).to_string().contains("旧稿独有文字"));
    assert_eq!(receipt["revision_check"]["checks"][1]["state"], "uncertain");
}

#[tokio::test]
async fn a_targeted_result_cannot_be_reused_for_another_question_objection_or_text() {
    let mut s = scripts();
    s[2] = Script::text("仍需查投产进度，不能推断销量。");
    s.push(Script::text(
        r#"{"checks":[
        {"id":1,"state":"fixed","quote":"需查投产进度","reason":"列出了待查事项。"},
        {"id":2,"state":"removed","quote":"","reason":"已撤回销量必然增长的说法。"}]}"#,
    ));
    let (out, _) = run(s).await;
    assert_eq!(out.status, Status::RevisionChecked);
    let original = json!(out);
    assert!(pe_agent::qualified_answer(&original)
        .unwrap()
        .1
        .checked_edit
        .is_some());
    assert!(pe_agent::released_answer(&original).is_none());
    for path in [
        "/question",
        "/audit/0/issues/1",
        "/revision_check/request_sha256",
        "/text",
    ] {
        let mut modified = original.clone();
        *modified.pointer_mut(path).unwrap() = json!("另一份结论。");
        if path == "/text" {
            modified["verification"]["draft_sha256"] =
                json!(pe_verify::publish::hash("另一份结论。".as_bytes()));
        }
        let (text, notice) = pe_agent::qualified_answer(&modified).unwrap();
        assert_eq!(text, modified["text"].as_str().unwrap());
        assert!(notice.checked_edit.is_none());
        assert!(notice.title.contains("未完成"));
    }
}

#[tokio::test]
async fn retry_only_the_same_check_and_never_repair_a_failed_check() {
    for last in [Some(Script::text(OPEN)), None] {
        let ok = last.is_some();
        let mut s = scripts();
        s.extend([
            Script::cut(),
            Script::disconnected(),
            last.unwrap_or_else(Script::cut),
        ]);
        let (out, rs) = run(s).await;
        assert_eq!(out.status, Status::Partial);
        assert_eq!(out.text, REVISED);
        assert_eq!(rs.len(), 6);
        assert_eq!(rs[3], rs[4]);
        assert_eq!(rs[4], rs[5]);
        assert_eq!(out.timing.reconcile_calls, 3);
        assert_eq!(out.timing.transport_retries, 2);
        assert_eq!(out.timing.repair_calls, 1);
        let receipt = json!(out);
        let (_, notice) = pe_agent::qualified_answer(&receipt).unwrap();
        if ok {
            assert!(notice.items[0].detail.contains("出货证据"));
        } else {
            assert!(notice.items[0].detail.contains("中断"));
            assert!(!notice.items[0].detail.contains("修订时"));
        }
    }
}

#[tokio::test]
async fn truncated_check_never_replaces_the_revision_or_restarts_review() {
    let mut s = scripts();
    s.push(Script::truncated());
    let (out, rs) = run(s).await;
    assert_eq!(rs.len(), 4);
    assert_eq!(out.status, Status::Partial);
    let receipt = json!(out);
    let (body, n) = pe_agent::qualified_answer(&receipt).unwrap();
    assert_eq!(body, REVISED);
    assert!(n.items[0].detail.contains("长度"));
}

#[tokio::test]
async fn cancelling_during_the_final_check_does_not_commit_a_draft() {
    let d = root();
    let mut s = scripts();
    let mut check = Script::text(OPEN);
    check.hold = Some(Arc::new(Notify::new()));
    s.push(check);
    let server = Mock::new(s).await;
    let mut agent = server.agent(d.path());
    let cancel = CancellationToken::new();
    let child = cancel.clone();
    let (sink, log) = events();
    let task = tokio::spawn(async move {
        agent
            .turn(TurnRequest::new("cancel", QUESTION), child, sink)
            .await
    });
    tokio::time::timeout(Duration::from_secs(3), async {
        while server.requests().len() < 4 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    cancel.cancel();
    assert!(task.await.unwrap().is_err());
    assert!(server.agent(d.path()).history().unwrap().is_empty());
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, StreamEvent::TurnDelivered { .. })));
}

#[tokio::test]
async fn part_of_a_number_is_not_a_valid_confirmation() {
    for (body, quote) in [
        ("金额为115元。", "15"),
        ("价格为15.42元。", "价格为15"),
        ("利润下降至−15万元。", "15万元"),
        ("总额是1,015元。", "015元"),
        ("增幅15%。", "增幅15"),
        ("金额为115元。", "。"),
    ] {
        let (out, _) = run(vec![
            Script::text("总额原先未知。"),
            Script::text(r#"{"pass":false,"issues":["补充金额"]}"#),
            Script::text(body),
            Script::checked(quote),
        ])
        .await;
        assert_eq!(out.status, Status::Partial, "{quote}");
        assert_eq!(
            json!(out)["revision_check"]["checks"][0]["state"],
            "uncertain"
        );
    }
}

#[test]
fn a_complete_numeric_quote_can_be_found_after_an_unrelated_partial_match() {
    use pe_verify::review_packet::revision_quote;
    assert!(revision_quote("原值115万元，本期15万元。", "15万元"));
    assert!(revision_quote("新值为−1,015.42万元。", "−1,015.42万元"));
    assert!(!revision_quote("新值为−1,015.42万元。", "1,015.42万元"));
    assert!(!revision_quote("下降至15.42%。", "42%"));
    assert!(!pe_verify::readable_body(
        r#"{"version":1,"checks":[{"id":1,"quote":"修订稿","state":"fixed"}]}"#
    ));
}

#[tokio::test]
async fn a_stale_quote_cannot_be_relabelled_as_a_confirmed_deletion() {
    let mut s = scripts();
    s.push(Script::text(
        &OPEN
            .replace("\"open\"", "\"removed\"")
            .replace("产能增加即可证明销量增长", "被删除的旧稿文字"),
    ));
    let (out, _) = run(s).await;
    assert_eq!(out.status, Status::Partial);
    let receipt = json!(out);
    assert_eq!(receipt["revision_check"]["checks"][1]["state"], "uncertain");
    let (body, notice) = pe_agent::qualified_answer(&receipt).unwrap();
    assert_eq!(body, REVISED);
    assert!(!json!(notice).to_string().contains("被删除的旧稿文字"));
}
