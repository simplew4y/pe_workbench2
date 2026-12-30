use super::*;
use pe_agent::ModelFailure;

fn question() -> TurnRequest {
    TurnRequest::new("retry", "分析回款风险。")
}

#[tokio::test]
async fn interrupted_after_stop_can_show_the_last_complete_text_but_never_fragments() {
    let body = "合同未列明收款日期，请核对银行流水。";
    let server = Mock::new(vec![
        Script::text(body).without_done(),
        Script::disconnected(),
        Script::cut(),
    ])
    .await;
    let dir = root();
    let out = server
        .agent(dir.path())
        .turn(question(), CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.text, body);
    assert_eq!(out.timing.transport_retries, 2);
    assert_eq!(out.timing.audit_calls, 0);
    assert!(out.audit.is_empty());
    let receipt = json!(out);
    let (visible, notice) = pe_agent::qualified_answer(&receipt).unwrap();
    assert_eq!(visible, body);
    assert!(notice.title.contains("未完成"));
    assert!(pe_agent::released_answer(&receipt).is_none());
}

#[tokio::test]
async fn interrupted_stages_repeat_only_the_current_request_and_discard_fragments() {
    let mock = Mock::new(vec![
        Script::calls(vec![("calc", json!({"expression":"1+2"}))], "计算"),
        Script::disconnected(),
        Script::text("关注客户账期。"),
        Script::cut(),
        Script::text(REJECT),
        Script::disconnected(),
        Script::text("核对客户账期与逾期金额。"),
        Script::checked("核对客户账期与逾期金额"),
    ])
    .await;
    let dir = root();
    let (sink, log) = events();
    let out = mock
        .agent(dir.path())
        .turn(question(), CancellationToken::new(), sink)
        .await
        .unwrap();
    assert_eq!(out.text, "核对客户账期与逾期金额。");
    assert_eq!(out.status, Status::RevisionChecked, "{}", out.reason);
    assert_eq!(out.model_failure, None);
    assert_eq!(out.timing.transport_retries, 3);
    assert_eq!(out.timing.primary_calls, 3);
    assert_eq!(out.timing.audit_calls, 2);
    assert_eq!(
        (out.timing.audit_rounds, out.timing.revision_rounds),
        (1, 1)
    );
    assert_eq!(out.timing.repair_calls, 2);
    let requests = mock.requests();
    assert_eq!(requests.len(), 8);
    for n in [1, 3, 5] {
        assert_eq!(requests[n], requests[n + 1]);
    }
    assert!(!requests
        .iter()
        .any(|r| r.to_string().contains("incomplete")));
    let events = log.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::ToolStart { .. }))
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| matches!(e, StreamEvent::TurnDelivered { .. }))
            .count(),
        1
    );
}

#[tokio::test]
async fn interrupted_repair_exhausts_its_budget_without_starting_another_rewrite() {
    let mock = Mock::new(vec![
        Script::text(A1),
        Script::text(REJECT),
        Script::disconnected(),
        Script::cut(),
        Script::raw(b"HTTP/1.1 503 Busy\r\nContent-Length: 0\r\n\r\n"),
        Script::text("不应再请求"),
    ])
    .await;
    let dir = root();
    let mut cfg = mock.config(dir.path());
    cfg.require_chat_review = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    agent.import(book()).unwrap();
    let out = agent
        .turn(bound("r", Q1), CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.model_failure, Some(ModelFailure::Interrupted));
    assert_eq!(out.text, A1);
    assert_eq!(out.timing.transport_retries, 2);
    assert_eq!(mock.requests().len(), 5);
    assert!(pe_agent::released_answer(&json!(out)).is_none());
}

#[tokio::test]
async fn access_configuration_quota_and_protocol_errors_do_not_retry() {
    for (response, failure) in [
        (
            b"HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\n\r\n".as_slice(),
            ModelFailure::AccessDenied,
        ),
        (
            b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n",
            ModelFailure::InvalidRequest,
        ),
        (
            b"HTTP/1.1 429 Busy\r\nContent-Length: 0\r\n\r\n",
            ModelFailure::RateLimited,
        ),
        (
            b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\ndata: !\n\n",
            ModelFailure::InvalidResponse,
        ),
    ] {
        let server = Mock::new(vec![Script::raw(response), Script::text("不应请求")]).await;
        let dir = root();
        let out = server
            .agent(dir.path())
            .turn(question(), CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Failed);
        assert!(out.text.is_empty());
        assert_eq!(out.model_failure, Some(failure));
        assert_eq!(out.timing.transport_retries, 0);
        assert_eq!(server.requests().len(), 1);
    }
}

#[tokio::test]
async fn stop_during_backoff_never_sends_another_request() {
    let server = Mock::new(vec![Script::cut(), Script::text("不应请求")]).await;
    let dir = root();
    let mut agent = server.agent(dir.path());
    let cancel = CancellationToken::new();
    let signal = cancel.clone();
    let sink: EventSink = Arc::new(move |e| {
        if matches!(e, StreamEvent::ModelRetry { attempt: Some(1) }) {
            signal.cancel();
        }
    });
    let result = agent.turn(question(), cancel, sink).await;
    assert!(result.unwrap_err().to_string().contains("已取消"));
    assert_eq!(server.requests().len(), 1);
    assert!(agent.history().unwrap().is_empty());
}

#[tokio::test]
async fn disconnected_before_headers_retries_a_fresh_connection() {
    let server = Mock::new(vec![
        Script::raw(b""),
        Script::text("核对回款。"),
        Script::text(APPROVE),
    ])
    .await;
    let dir = root();
    let out = server
        .agent(dir.path())
        .turn(question(), CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(
        out.status,
        Status::Completed,
        "{:?} {}",
        out.model_failure,
        out.reason
    );
    assert_eq!(out.timing.transport_retries, 1);
    assert_eq!(server.requests().len(), 3);
}

#[tokio::test]
async fn timed_out_review_retries_the_same_body() {
    let mut hung = Script::text("丢弃过期响应");
    let release = Arc::new(Notify::new());
    hung.hold = Some(release.clone());
    let server = Mock::new(vec![
        Script::text("核对回款。"),
        hung,
        Script::text(APPROVE),
    ])
    .await;
    let dir = root();
    let mut config = server.config(dir.path());
    config.timeout = Duration::from_millis(400);
    let mut agent = ResearchAgent::open(config).unwrap();
    let out = agent
        .turn(question(), CancellationToken::new(), events().0)
        .await
        .unwrap();
    release.notify_one();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.timing.transport_retries, 1);
    let requests = server.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[1], requests[2]);
    assert_eq!(out.text, "核对回款。");
}

#[tokio::test]
async fn interrupted_tool_calls_do_not_execute_or_change_provider_options() {
    use pe_agent::ApiStyle;
    for style in [ApiStyle::DeepSeek, ApiStyle::Qwen, ApiStyle::OpenAi] {
        let mock = Mock::new(vec![
            Script::calls(
                vec![("calc", json!({"expression":"1+2"}))],
                "未收到结束标记",
            )
            .without_done(),
            Script::text("需要核对回款与合同。"),
            Script::text(APPROVE),
        ])
        .await;
        let dir = root();
        let mut cfg = mock.config(dir.path());
        cfg.api_style = style;
        let mut agent = ResearchAgent::open(cfg).unwrap();
        let out = agent
            .turn(question(), CancellationToken::new(), events().0)
            .await
            .unwrap();
        let requests = mock.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0], requests[1]);
        assert_eq!(out.status, Status::Completed);
        assert_eq!(out.timing.transport_retries, 1);
        assert_eq!(out.timing.tool_calls, 0);
        assert!(out.sources.is_empty());
    }
}
