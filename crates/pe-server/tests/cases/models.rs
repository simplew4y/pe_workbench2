use super::*;
use pe_agent::LocalQwen4;

fn local(mock: &Mock) -> Result<LocalQwen4> {
    LocalQwen4::new(&format!(
        "{}/v1",
        mock.endpoint.trim_end_matches("/chat/completions")
    ))
}

#[tokio::test]
async fn model_and_thinking_are_per_session_and_use_the_correct_wire_format() -> Result<()> {
    let body = "还需要核对客户回款和账龄。";
    let qwen = Mock::new(vec![
        Script::text(body),
        Script::text(APPROVE),
        Script::text(body),
        Script::text(APPROVE),
    ])
    .await;
    let a = Server::configured(vec![], |cfg| {
        cfg.api_key = Some("default-only".into());
        cfg.qwen4 = Some(local(&qwen).unwrap());
    })
    .await?;
    let health = a.get("/api/health").await?;
    assert_eq!(health["model"], "deepseek-flash");
    let q = &health["models"][1];
    assert_eq!(q["id"], LocalQwen4::MODEL);
    assert_eq!(q["contextWindow"], 524288);
    assert_eq!(q["maxTokens"], 65536);
    assert_eq!(q["maxConcurrent"], 2);
    assert_eq!(q["thinkingLevels"], json!(["off", "high"]));
    assert!(!health.to_string().contains("127.0.0.1"));
    assert!(!health.to_string().contains("default-only"));
    let s = a.session().await?;
    let path = format!("/api/sessions/{s}/model");
    let mut stream = a.events(Some(&s)).await?;
    a.post(&path, json!({"thinkingLevel":"low"}))
        .await?
        .error_for_status()?;
    a.post(&path, json!({"model":LocalQwen4::MODEL}))
        .await?
        .error_for_status()?;
    assert_eq!(a.state(&s).await?["thinkingLevel"], "high");
    assert_eq!(
        a.post(&path, json!({"thinkingLevel":"low"}))
            .await?
            .status(),
        400
    );
    for level in ["high", "off"] {
        a.post(&path, json!({"thinkingLevel":level}))
            .await?
            .error_for_status()?;
        let state = a.state(&s).await?;
        assert_eq!(state["model"], LocalQwen4::MODEL);
        assert_eq!(state["thinkingLevels"], q["thinkingLevels"]);
        a.send(&s, "概括回款风险。").await?;
        let done = stream.until("turn.delivered").await?;
        assert_eq!(done["record"]["model"], LocalQwen4::MODEL);
        assert_eq!(done["record"]["text"], body);
    }
    let requests = qwen.requests();
    assert_eq!(requests.len(), 4);
    for (i, r) in requests.iter().enumerate() {
        assert_eq!(r["model"], LocalQwen4::MODEL);
        assert_eq!(r["chat_template_kwargs"]["enable_thinking"], i < 2);
        assert!(r.get("enable_thinking").is_none() && r.get("thinking").is_none());
        assert!(r.get("reasoning_effort").is_none());
        if i % 2 == 0 {
            assert_eq!(r["max_tokens"], 65536);
        }
        if i == 1 {
            assert_eq!(r["thinking_token_budget"], 8192);
        } else {
            assert!(r.get("thinking_token_budget").is_none());
        }
    }
    assert!(a.mock.requests().is_empty());
    let other = a.session().await?;
    assert_eq!(a.state(&other).await?["model"], "deepseek-flash");
    assert_eq!(a.state(&s).await?["model"], LocalQwen4::MODEL);
    a.post(&path, json!({"model":"deepseek-flash"}))
        .await?
        .error_for_status()?;
    assert_eq!(a.state(&s).await?["model"], "deepseek-flash");
    Ok(())
}

#[tokio::test]
async fn qwen_tool_limit_switches_to_evidence_only_and_retries_empty_stop_once() -> Result<()> {
    const ROUNDS: usize = 200;
    let body = "2024年营业收入100亿元，见 IS!B2。";
    let read = |address: &str| {
        (
            "workbook_query",
            json!({"file":"uploads/book.xlsx","mode":"range","address":address}),
        )
    };
    let mut scripts: Vec<_> = (0..ROUNDS)
        .map(|step| {
            let mut calls = vec![read("IS!B2")];
            if step + 1 == ROUNDS {
                // The whole last batch must run and reach the answer-only prompt.
                calls.push(read("IS!C2"));
            }
            Script::calls(calls, "private-thought")
        })
        .collect();
    scripts.extend([Script::text(""), Script::text(body), Script::text(APPROVE)]);
    let mock = Mock::new(scripts).await;
    let a = Server::configured(vec![], |c| c.qwen4 = Some(local(&mock).unwrap())).await?;
    a.upload("book.xlsx", std::fs::read(support::book())?)
        .await?;
    let s: Value = a
        .post(
            "/api/sessions",
            json!({"model":LocalQwen4::MODEL, "thinkingLevel":"high"}),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = s["id"].as_str().unwrap();
    let mut stream = a.events(Some(id)).await?;
    let question = "2024年营业收入是多少？";
    a.post(
        &format!("/api/sessions/{id}/messages"),
        json!({"text":question,"attachments":["uploads/book.xlsx"]}),
    )
    .await?
    .error_for_status()?;
    let done = stream.until("turn.delivered").await?;
    let row = &done["record"];
    assert_eq!(row["text"], body);
    assert_eq!(row["status"], "completed");
    assert_eq!(row["timing"]["primary_calls"], ROUNDS + 2);
    assert_eq!(row["timing"]["tool_calls"], ROUNDS + 1);
    let requests = mock.requests();
    assert!(requests[..ROUNDS].iter().all(|req| req["tools"].is_array()));
    assert!(requests[0]["messages"]
        .to_string()
        .contains("uploads/book.xlsx"));
    for (i, req) in requests[ROUNDS..ROUNDS + 2].iter().enumerate() {
        assert!(req.get("tools").is_none());
        assert_eq!(req["chat_template_kwargs"]["enable_thinking"], i == 0);
        if i == 0 {
            assert_eq!(req["thinking_token_budget"], 16384);
            assert_eq!(req["max_tokens"], 65536);
        } else {
            assert!(req.get("thinking_token_budget").is_none());
        }
        let messages = req["messages"].as_array().unwrap();
        assert_eq!(messages.last().unwrap()["content"], question);
        assert!(messages
            .iter()
            .all(|m| m["role"] != "tool" && m.get("tool_calls").is_none()));
        let text = req["messages"].to_string();
        assert!(text.contains("IS!B2") && text.contains("100"));
        assert!(text.contains("IS!C2") && text.contains("120"));
        assert!(!text.contains("private-thought"));
    }
    Ok(())
}

#[tokio::test]
async fn local_repair_can_return_a_full_length_answer() -> Result<()> {
    let corrected = "应分别核对应收和存货的剩余金额。";
    let mock = Mock::new(vec![
        Script::text("应核查回款。"),
        Script::text(REJECT),
        Script::text(corrected),
        Script::checked(corrected),
    ])
    .await;
    let a = Server::configured(vec![], |c| c.qwen4 = Some(local(&mock).unwrap())).await?;
    let s: Value = a
        .post(
            "/api/sessions",
            json!({"model":LocalQwen4::MODEL,"thinkingLevel":"high"}),
        )
        .await?
        .error_for_status()?
        .json()
        .await?;
    let id = s["id"].as_str().unwrap();
    let mut stream = a.events(Some(id)).await?;
    a.send(id, "分析风险").await?;
    let row = stream.until("turn.delivered").await?;
    assert_eq!(row["record"]["text"], corrected);
    let requests = mock.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[2]["max_tokens"], 65536);
    assert_eq!(
        requests[2]["chat_template_kwargs"]["enable_thinking"],
        false
    );
    assert!(requests[2].get("thinking_token_budget").is_none());
    assert_eq!(requests[3]["max_tokens"], 1536);
    Ok(())
}

#[tokio::test]
async fn text_tool_markup_never_executes_or_reaches_the_user() -> Result<()> {
    let body = "还需要核对客户回款和账龄。";
    let a = Server::start(vec![
        Script::text("<tool_call><function=report_save></function></tool_call>"),
        Script::text(body),
        Script::text(APPROVE),
    ])
    .await?;
    let id = a.session().await?;
    let mut stream = a.events(Some(&id)).await?;
    a.send(&id, "概括回款风险。").await?;
    let row = stream.until("turn.delivered").await?;
    assert_eq!(row["record"]["text"], body);
    assert_eq!(row["record"]["timing"]["tool_calls"], 0);
    assert_eq!(row["record"]["timing"]["audit_calls"], 1);
    assert!(row["record"]["report"].is_null());
    Ok(())
}

#[tokio::test]
async fn early_empty_stop_does_not_loop_or_claim_success() -> Result<()> {
    let a = Server::start(vec![Script::text(""), Script::text("  ")]).await?;
    let id = a.session().await?;
    let mut stream = a.events(Some(&id)).await?;
    a.send(&id, "你好").await?;
    let done = stream.until("turn.delivered").await?;
    let row = &done["record"];
    assert_eq!(row["status"], "failed");
    assert_eq!(row["text"], "");
    assert!(row["reason"].as_str().unwrap().contains("未返回正文"));
    let requests = a.mock.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].get("tools").is_none());
    assert_eq!(a.state(&id).await?["messages"][1]["reason"], row["reason"]);
    Ok(())
}

#[tokio::test]
async fn http_errors_are_actionable_and_safe_in_events_and_snapshots() -> Result<()> {
    let a=Server::start(vec![
        Script::raw(b"HTTP/1.1 402 Payment Required\r\nConnection: close\r\n\r\n{\"error\":{\"message\":\"Insufficient Balance sk-secret\"}}"),
        Script::raw(b"HTTP/1.1 400 Bad Request\r\nConnection: close\r\n\r\n{\"error\":{\"code\":\"context_length_exceeded\",\"message\":\"sk-secret\"}}"),
        Script::raw(b"HTTP/1.1 429 Too Many Requests\r\nConnection: close\r\n\r\nsk-secret"),
        Script::raw(b"HTTP/1.1 401 Unauthorized\r\nConnection: close\r\n\r\nsk-secret"),
    ]).await?;
    let s = a.session().await?;
    let mut stream = a.events(Some(&s)).await?;
    assert_eq!(
        a.post(
            &format!("/api/sessions/{s}/model"),
            json!({"model":LocalQwen4::MODEL})
        )
        .await?
        .status(),
        400
    );
    for (code, notice) in [
        (402, "余额不足"),
        (400, "上下文"),
        (429, "频繁"),
        (401, "密钥"),
    ] {
        a.send(&s, "hello").await?;
        let row = stream.until("turn.delivered").await?;
        let state = a.state(&s).await?;
        let last = state["messages"].as_array().unwrap().last().unwrap();
        let reason = last["reason"].as_str().unwrap();
        assert!(
            reason.contains(notice)
                && reason.contains(&format!("HTTP {code}"))
                && reason.contains("DeepSeek"),
            "{reason}"
        );
        assert_eq!(row["record"]["reason"], reason);
        assert!(!row.to_string().contains("sk-secret") && !state.to_string().contains("sk-secret"));
    }
    assert_eq!(a.mock.requests().len(), 4);
    let legacy = json!({"model":"deepseek-flash","model_failure":"invalid_request",
        "reason":"HTTP status client error (402 Payment Required) for url (https://example.invalid/sk-secret)"});
    let msg = pe_agent::model_failure_message(&legacy).unwrap();
    assert!(msg.contains("402") && msg.contains("余额不足") && !msg.contains("sk-secret"));
    Ok(())
}

#[tokio::test]
async fn large_prompts_use_vllm_chat_count_and_reserve_only_remaining_tokens() -> Result<()> {
    for (count, expected) in [(500_000, Some(24_288)), (524_288, None)] {
        let mock = Mock::new(vec![
            Script::endpoint("/tokenize", json!({"count":count,"max_model_len":524288})),
            Script::raw(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\n\r\n"),
        ])
        .await;
        let a = Server::configured(vec![], |c| c.qwen4 = Some(local(&mock).unwrap())).await?;
        let s: Value = a
            .post("/api/sessions", json!({"model":LocalQwen4::MODEL}))
            .await?
            .error_for_status()?
            .json()
            .await?;
        let id = s["id"].as_str().unwrap();
        let mut stream = a.events(Some(id)).await?;
        a.send(id, &"x ".repeat(140_000)).await?;
        let done = stream.until("turn.delivered").await?;
        let requests = mock.requests();
        assert_eq!(requests[0]["add_generation_prompt"], true);
        assert_eq!(requests[0]["chat_template_kwargs"]["enable_thinking"], true);
        if let Some(max) = expected {
            assert_eq!(requests[1]["max_tokens"], max);
            assert_eq!(requests[1]["messages"], requests[0]["messages"]);
            assert_eq!(requests[1]["tools"], requests[0]["tools"]);
        } else {
            assert_eq!(requests.len(), 1);
            assert!(done["record"]["reason"]
                .as_str()
                .unwrap()
                .contains("上下文"));
        }
    }
    Ok(())
}

#[test]
fn local_endpoint_does_not_inherit_the_default_key() -> Result<()> {
    for invalid in [
        "https://example.com/v1",
        "http://127.0.0.1:8008/v1?token=x",
        "http://key@localhost/v1",
    ] {
        assert!(LocalQwen4::new(invalid).is_err());
    }
    let mut cfg = pe_agent::AgentConfig::new(".", "project", "session");
    cfg.api_key = Some("default-only".into());
    LocalQwen4::new("http://127.0.0.1:8008/v1/")?.configure(&mut cfg)?;
    assert_eq!(cfg.endpoint, "http://127.0.0.1:8008/v1/chat/completions");
    assert!(cfg.api_key.is_none());
    Ok(())
}
