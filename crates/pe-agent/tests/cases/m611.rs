use super::*;

#[tokio::test]
async fn recover_readable_body_after_audit_length_keep_reason_and_private_markers() {
    let raw = "**核验结论：**负相关不能保证每期盈利（使用 `scenario_calc` 工具）。\n本期两项各占一半，组合收益为 -7%。";
    let mock = Mock::new(vec![Script::text(raw), Script::reasoning_cutoff()]).await;
    let dir = root();
    let mut agent = mock.agent(dir.path());
    let out = agent
        .turn(
            TurnRequest::new("kept", "解释这个结论"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial, "{}", out.reason);
    assert_eq!(
        out.text,
        "负相关不能保证每期盈利。\n本期两项各占一半，组合收益为 -7%。"
    );
    assert!(
        out.reason.contains("length") || out.reason.contains("长度限制"),
        "{}",
        out.reason
    );
    let guard = out.delivery_guard.as_ref().unwrap();
    assert!(guard.recovered && guard.triggers.iter().any(|f| f.claim == "scenario_calc"));
    assert_eq!(
        guard.original_sha256,
        pe_verify::publish::hash(raw.as_bytes())
    );
    assert_eq!(
        out.verification.draft_sha256,
        pe_verify::publish::hash(out.text.as_bytes())
    );
    assert!(!out
        .verification
        .blocking_issues
        .iter()
        .any(|f| f.code == Code::InternalMetaLeak));
    let calls = &out.timing.generations;
    assert_eq!(calls.len(), 2);
    assert!(calls[0].reasoning_tokens.is_none());
    assert_eq!(calls[1].reasoning_tokens, Some(16384));
    assert_eq!(calls[1].max_tokens, 16384);
    assert_eq!(calls[1].reasoning_chars, "private-thought".len());
    assert_eq!(calls[1].content_chars, 0);
    assert_eq!(calls[1].finish_reason.as_deref(), Some("length"));
    assert!(calls[1].received_done);
    let stored = &agent.history().unwrap()[0];
    assert_eq!(stored["text"], out.text);
    assert_eq!(stored["reason"], out.reason);
    assert!(!stored.to_string().contains("private-thought"));
    assert!(pe_agent::released_answer(stored).is_none());
    let (body, notice) = pe_agent::qualified_answer(stored).unwrap();
    assert_eq!(body, out.text);
    let visible = json!(notice).to_string();
    assert!(visible.contains("长度限制") && !visible.contains("scenario_calc"));
    assert!(notice.checked_edit.is_none());
}

#[tokio::test]
async fn recovered_text_keeps_hard_findings_and_never_releases_process_only_or_json() {
    for (raw, usable) in [
        ("核验结论：√0.0075=10%。", true),
        ("核验结论：台账有 5 条 calc 记录。", false),
        ("调用 calc({\"expression\":\"secret\"})", false),
        ("审校稿：待补充", false),
        ("使用 calc 工具", false),
    ] {
        let mock = Mock::new(vec![Script::text(raw), Script::truncated()]).await;
        let dir = root();
        let mut agent = mock.agent(dir.path());
        let out = agent
            .turn(
                TurnRequest::new("guard", "分析结论"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(
            out.status,
            if usable {
                Status::Partial
            } else {
                Status::Failed
            },
            "{raw}: {}",
            out.text
        );
        assert_eq!(out.delivery_guard.as_ref().unwrap().recovered, usable);
        if usable {
            assert_eq!(out.text, "√0.0075=10%。");
            assert!(out
                .verification
                .blocking_issues
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch));
        } else {
            assert!(out.text.is_empty());
        }
        assert!(!out.reason.is_empty() && out.reason != "未取得可交付的研究正文");
        assert!(pe_agent::released_answer(&json!(out)).is_none());
    }
}
