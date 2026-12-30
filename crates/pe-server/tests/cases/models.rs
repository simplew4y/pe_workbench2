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

async fn workbook_turn(a: &Server, id: &str) -> Result<Value> {
    a.upload("book.xlsx", std::fs::read(support::book())?)
        .await?;
    let mut stream = a.events(Some(id)).await?;
    a.post(
        &format!("/api/sessions/{id}/messages"),
        json!({"text":"分析收入增速和口径，说明依据。","attachments":["uploads/book.xlsx"]}),
    )
    .await?
    .error_for_status()?;
    let row = stream.until("turn.delivered").await?["record"].clone();
    let state = a.state(id).await?;
    assert_eq!(state["messages"][1]["text"], row["text"]);
    assert_eq!(state["messages"][1]["reviewNotice"], row["reviewNotice"]);
    Ok(row)
}

#[tokio::test]
async fn full_chat_review_carries_new_calculations_into_repair_and_reaudit() -> Result<()> {
    let draft = "结余为正。";
    let revised = "收入减支出后的结余为 52 万元。";
    let expression = "135-83";
    let a = Server::start(vec![
        Script::text(draft),
        Script::text(r#"{"pass":false,"issues":["遗漏结余金额"]}"#),
        Script::calls(
            vec![("calc", json!({"expression":expression}))],
            "private-reasoning",
        ),
        Script::text(revised),
        Script::text(APPROVE),
    ])
    .await?;
    let s = a.session().await?;
    let mut stream = a.events(Some(&s)).await?;
    a.send(
        &s,
        "收入为135万元，支出为83万元。请分析本期结余并说明金额。",
    )
    .await?;
    let row = &stream.until("turn.delivered").await?["record"];
    assert_eq!(row["text"], revised, "{}", row["reason"]);
    assert_eq!(row["verificationMethod"], "independent");
    assert_eq!(row["timing"]["revision_rounds"], 1);
    assert_eq!(row["timing"]["repair_calls"], 2);
    assert_eq!(row["timing"]["audit_rounds"], 2);
    let requests = a.mock.requests();
    assert_eq!(requests.len(), 5);
    let tools = requests[2]["tools"].as_array().unwrap();
    assert!(tools.iter().any(|t| t["function"]["name"] == "calc"));
    for i in [3, 4] {
        assert!(requests[i]["tools"].is_null());
        assert_eq!(requests[i]["messages"].as_array().unwrap().len(), 2);
        assert!(!requests[i].to_string().contains("private-reasoning"));
        let packet: Value =
            serde_json::from_str(requests[i]["messages"][1]["content"].as_str().unwrap())?;
        assert_eq!(packet["draft"], if i == 3 { draft } else { revised });
        assert!(packet["evidence"].as_array().unwrap().iter().any(|r| {
            r["name"] == "calc" && r["args"]["expression"] == expression && r["ok"] == true
        }));
    }
    Ok(())
}

#[tokio::test]
async fn full_chat_review_never_executes_a_mixed_read_and_write_repair_batch() -> Result<()> {
    let draft = "还需核实现金流。";
    let a = Server::start(vec![
        Script::text(draft),
        Script::text(REJECT),
        Script::calls(
            vec![
                ("calc", json!({"expression":"102-3"})),
                (
                    "report_save",
                    json!({"path":"forbidden.md","text":"不得保存"}),
                ),
            ],
            "",
        ),
    ])
    .await?;
    let s = a.session().await?;
    let mut stream = a.events(Some(&s)).await?;
    a.send(&s, "分析流动性风险。").await?;
    let row = &stream.until("turn.delivered").await?["record"];
    assert_eq!(row["status"], "partial");
    assert_eq!(row["text"], draft);
    assert_eq!(row["timing"]["tool_calls"], 0);
    assert!(row["report"].is_null());
    let requests = a.mock.requests();
    assert_eq!(requests.len(), 3);
    let names = requests[2]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert!(names.contains(&"calc"));
    assert!(!names.contains(&"report_save") && !names.contains(&"workbook_copy"));
    Ok(())
}

#[tokio::test]
async fn workbook_repair_reads_recomputes_and_recovers_from_new_hard_error() -> Result<()> {
    let correct = "营业收入从100亿元增至120亿元，增速为20%，见 IS!B2:C2。";
    let mock = Mock::new(vec![
        Script::text("营业收入翻倍，增速很高，见 IS!B2:C2。"),
        Script::text(REJECT),
        Script::calls(
            vec![
                (
                    "workbook_query",
                    json!({"file":"uploads/book.xlsx","mode":"range","address":"IS!B2"}),
                ),
                ("calc", json!({"expression":"(120-100)/100"})),
            ],
            "private-reasoning",
        ),
        Script::text("原值 IS!B2=999，预计收入翻倍。"),
        Script::text(correct),
        Script::text(APPROVE),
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
    let row = workbook_turn(&a, s["id"].as_str().unwrap()).await?;
    assert_eq!(row["text"], correct, "{}", row["reason"]);
    assert_eq!(row["verificationMethod"], "independent");
    assert_eq!(row["timing"]["revision_rounds"], 2);
    assert_eq!(row["timing"]["repair_calls"], 3);
    assert_eq!(row["timing"]["audit_calls"], 2);
    let req = mock.requests();
    assert_eq!(req.len(), 6);
    assert!(req[1]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("IS!B2:C2"));
    for r in &req[2..5] {
        assert_eq!(r["chat_template_kwargs"]["enable_thinking"], true);
        assert_eq!(r["thinking_token_budget"], 16384);
        let tools = r["tools"].to_string();
        assert!(tools.contains("workbook_trace") && !tools.contains("report_save"));
    }
    let msg = req[3]["messages"].as_array().unwrap();
    assert_eq!(msg.last().unwrap()["role"], "tool");
    let packet = |i: usize| {
        serde_json::from_str::<Value>(req[i]["messages"][1]["content"].as_str().unwrap()).unwrap()
    };
    assert_eq!(
        packet(4)["discarded_findings"][0]["code"],
        "EvidenceMismatch"
    );
    assert_eq!(packet(5)["draft"], correct);
    assert!(packet(5)["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["name"] == "calc" && r["ok"] == true));
    assert!(!req[5].to_string().contains("private-reasoning"));
    Ok(())
}

#[tokio::test]
async fn workbook_repeated_rejections_show_analysis_with_warning_on_reload_and_followup(
) -> Result<()> {
    let a = Server::start(vec![
        Script::text("疑似翻倍的收入预测。"),
        Script::text(REJECT),
        Script::text("疑似翻倍的收入预测，需看口径。"),
        Script::text(REJECT),
        Script::text("疑似翻倍的收入预测，需看会计期间。"),
        Script::text(REJECT),
        Script::text("还需要核对回款和账龄。"),
        Script::text(APPROVE),
    ])
    .await?;
    let id = a.session().await?;
    let row = workbook_turn(&a, &id).await?;
    assert_eq!(row["status"], "partial");
    assert_eq!(row["timing"]["revision_rounds"], 2);
    assert_eq!(row["timing"]["audit_calls"], 3);
    assert_eq!(
        row["reviewNotice"]["title"],
        "审校发现疑点，请先核对以下内容"
    );
    assert_eq!(row["text"], "疑似翻倍的收入预测，需看会计期间。");
    assert_eq!(row["verificationMethod"], "workbook_pending_review");
    assert!(row["researchViews"].is_null());
    let mut stream = a.events(Some(&id)).await?;
    a.send(&id, "还要看什么？").await?;
    stream.until("turn.delivered").await?;
    let next = a.mock.requests()[6].to_string();
    assert!(next.contains("疑似翻倍") && next.contains("不可作证或代入计算"));
    Ok(())
}

#[tokio::test]
async fn workbook_repair_rejects_unadvertised_calls_before_executing_the_batch() -> Result<()> {
    let a = Server::start(vec![
        Script::text("收入预计翻倍。"),
        Script::text(REJECT),
        Script::calls(
            vec![
                ("calc", json!({"expression":"1+1"})),
                ("report_save", json!({"path":"bad.md","text":"不应写入"})),
            ],
            "",
        ),
    ])
    .await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["status"], "partial");
    // The only execution should be the host's income search before drafting.
    let packet: Value = serde_json::from_str(
        a.mock.requests()[1]["messages"][1]["content"]
            .as_str()
            .unwrap(),
    )?;
    assert_eq!(packet["evidence"][0]["name"], "workbook_query");
    assert_eq!(packet["evidence"][0]["args"]["keyword"], "收入");
    assert_eq!(
        row["timing"]["tool_calls"],
        packet["evidence"].as_array().unwrap().len()
    );
    assert_eq!(row["text"], "收入预计翻倍。");
    assert!(row["reviewNotice"].is_object());
    assert!(!row.to_string().contains("不应写入"));
    assert!(row["report"].is_null());
    Ok(())
}

#[tokio::test]
async fn workbook_repair_excess_batch_uses_final_only_without_partial_execution() -> Result<()> {
    let answer = "收入增长情况见 IS!B2:C2。增速还需核实可比口径。";
    let batch = |start, n| {
        Script::calls(
            (start..start + n)
                .map(|i| ("calc", json!({"expression":format!("120+{i}")})))
                .collect(),
            "",
        )
    };
    let a = Server::start(vec![
        Script::text("收入预计翻倍。"),
        Script::text(REJECT),
        batch(1, 9),
        batch(10, 4),
        Script::text(answer),
        Script::text(APPROVE),
    ])
    .await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["status"], "completed");
    assert_eq!(row["text"], answer);
    let req = a.mock.requests();
    assert_eq!(req.len(), 6);
    assert!(req[4]["tools"].is_null());
    let packet: Value = serde_json::from_str(req[4]["messages"][1]["content"].as_str().unwrap())?;
    let evidence = packet["evidence"].as_array().unwrap();
    assert_eq!(evidence.iter().filter(|e| e["name"] == "calc").count(), 9);
    assert!(evidence.iter().any(|e| e["args"]["expression"] == "120+9"));
    assert!(req[5]["messages"].to_string().contains(answer));
    Ok(())
}

#[tokio::test]
async fn workbook_repair_caps_tool_rounds_and_rechecks_the_exact_answer() -> Result<()> {
    let answer = "收入增长情况见 IS!B2:C2。增速还需核实可比口径。";
    let mut scripts = vec![
        Script::text("收入翻倍，见 IS!B2:I2。"),
        Script::text(REJECT),
    ];
    scripts.extend((0..4).map(|i| {
        Script::calls(
            vec![("calc", json!({"expression":format!("120-{i}")}))],
            "internal",
        )
    }));
    scripts.extend([Script::text(answer), Script::text(APPROVE)]);
    let a = Server::start(scripts).await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["status"], "completed");
    assert_eq!(row["timing"]["revision_rounds"], 1);
    assert_eq!(row["timing"]["repair_calls"], 5);
    let req = a.mock.requests();
    let original: Value = serde_json::from_str(req[1]["messages"][1]["content"].as_str().unwrap())?;
    assert!(original["evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["args"]["address"] == "IS!B2:I2"));
    assert!(req[6]["tools"].is_null());
    assert_eq!(req[6]["messages"].as_array().unwrap().len(), 2);
    assert!(req[6]["messages"][1]["content"]
        .as_str()
        .unwrap()
        .contains("120-3"));
    assert_eq!(row["text"], answer);
    Ok(())
}

#[tokio::test]
async fn workbook_isolates_a_bad_row_only_if_the_remainder_is_reviewed() -> Result<()> {
    for approved in [true, false] {
        let a = Server::start(vec![
            Script::text("收入翻倍，见 IS!B2:C2。"),Script::text(REJECT),
            Script::text("数值 IS!B2=999。"),
            Script::text("营业收入见 IS!B2:C2，表内两期口径需要结合会计政策核对。\n\n| 项目 | 原表依据 |\n|---|---|\n| 营业收入 | IS!B2=100 |\n| 错算 | **IS!B2**=999 |"),
            Script::text(if approved { APPROVE } else { REJECT }),
        ]).await?;
        let row = workbook_turn(&a, &a.session().await?).await?;
        let req = a.mock.requests();
        assert_eq!(req.len(), 5, "{}", row["reason"]);
        let last: Value = serde_json::from_str(req[4]["messages"][1]["content"].as_str().unwrap())?;
        let candidate = last["draft"].as_str().unwrap();
        assert!(candidate.contains("IS!B2=100") && candidate.contains("已省略"));
        assert!(!candidate.contains("999") && !candidate.contains("错算"));
        assert_eq!(row["timing"]["audit_calls"], 2);
        assert_eq!(row["status"] == "completed", approved);
        assert_eq!(row["text"], candidate);
        assert_eq!(row["reviewNotice"].is_object(), !approved);
        assert!(!row["text"].as_str().unwrap().contains("999"));
    }
    Ok(())
}

#[tokio::test]
async fn workbook_failed_reaudit_cannot_inherit_the_first_verdict() -> Result<()> {
    let a = Server::start(vec![
        Script::text("原表显示 IS!B2=999。"),
        Script::text(APPROVE),
        Script::text("原表显示 IS!B2=100。"),
        Script::text("格式错误"),
    ])
    .await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["status"], "partial");
    assert_eq!(row["verificationStatus"], "unavailable");
    assert_eq!(row["timing"]["audit_calls"], 2);
    assert_eq!(row["text"], "原表显示 IS!B2=100。");
    assert!(row["reviewNotice"].is_object());
    assert!(row["researchViews"].is_null());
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
    let a = Server::configured(vec![], |c| {
        c.qwen4 = Some(local(&mock).unwrap());
        c.full_chat_review = false;
    })
    .await?;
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
    assert_eq!(requests[3]["max_tokens"], 2048);
    assert_eq!(requests[3]["temperature"], 0);
    assert_eq!(requests[3]["response_format"]["type"], "json_schema");
    assert_eq!(
        requests[3]["response_format"]["json_schema"]["schema"]["properties"]["checks"]["minItems"],
        1
    );
    assert!(requests[2].get("response_format").is_none());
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

#[tokio::test]
async fn autodl_default_and_deepseek_switch_keep_separate_requests() -> Result<()> {
    let count = || {
        Script::endpoint(
            "/llm/tokenize",
            json!({"count":491520,"max_model_len":524288}),
        )
    };
    let gateway = Mock::new(vec![
        count(),
        Script::text("应核对回款。"),
        count(),
        Script::text(APPROVE),
    ])
    .await;
    let base = format!(
        "{}/llm/v1",
        gateway.endpoint.trim_end_matches("/chat/completions")
    );
    let a = Server::configured(
        vec![Script::text("应核对客户账龄。"), Script::text(APPROVE)],
        |cfg| {
            cfg.qwen4 = Some(LocalQwen4::autodl(&base, Some("test-value".into())).unwrap());
            cfg.default_model = Some(LocalQwen4::MODEL.into());
        },
    )
    .await?;
    let health = a.get("/api/health").await?;
    assert_eq!(health["model"], LocalQwen4::MODEL);
    assert_eq!(health["models"][1]["maxInputTokens"], 491520);
    assert_eq!(health["models"][1]["local"], false);
    let id = a.session().await?;
    let mut stream = a.events(Some(&id)).await?;
    assert_eq!(a.state(&id).await?["model"], LocalQwen4::MODEL);
    a.send(&id, "概括回款风险。").await?;
    assert_eq!(
        stream.until("turn.delivered").await?["record"]["text"],
        "应核对回款。"
    );
    assert!(a.mock.requests().is_empty());
    a.post(
        &format!("/api/sessions/{id}/model"),
        json!({"model":"deepseek-flash"}),
    )
    .await?
    .error_for_status()?;
    a.send(&id, "概括账龄风险。").await?;
    assert_eq!(
        stream.until("turn.delivered").await?["record"]["text"],
        "应核对客户账龄。"
    );
    let q = gateway.requests();
    assert_eq!(q.len(), 4);
    assert_eq!(q[1]["max_tokens"], 32768);
    assert_eq!(q[1]["thinking_token_budget"], 24576);
    let d = a.mock.requests();
    assert_eq!(d.len(), 2);
    assert!(d
        .iter()
        .all(|r| r["model"] == "deepseek-flash" && r.get("chat_template_kwargs").is_none()));
    Ok(())
}

#[tokio::test]
async fn workbook_confirmation_does_not_replace_the_analysis_or_publish_views() -> Result<()> {
    let safe = "原表的营业收入见 IS!B2:C2。";
    let last = format!("{safe}\n\n预测订单翻倍，尚未落实。");
    let verdict = json!({"pass":false,"issues":["预测订单翻倍缺乏依据"],
        "confirmed_paragraph":safe,"views":[{"quote":"不得发布的判断"}]});
    let a = Server::start(vec![
        Script::text("初步收入判断，见 IS!B2:C2。"),
        Script::text(REJECT),
        Script::text("修订后收入判断，见 IS!B2:C2。"),
        Script::text(REJECT),
        Script::text(&last),
        Script::text(&verdict.to_string()),
        Script::text("还要核对应收账款。"),
        Script::text(APPROVE),
    ])
    .await?;
    let id = a.session().await?;
    let row = workbook_turn(&a, &id).await?;
    assert_eq!(row["status"], "partial");
    assert_eq!(row["verificationStatus"], "needs_review");
    assert_eq!(row["text"], last);
    assert_eq!(row["verificationMethod"], "workbook_pending_review");
    assert!(row["researchViews"].is_null() && row["report"].is_null());
    assert!(row["reviewNotice"].to_string().contains("缺乏依据"));
    assert!(!row.to_string().contains("不得发布的判断"));
    let req = a.mock.requests();
    let retry: Value = serde_json::from_str(req[4]["messages"][1]["content"].as_str().unwrap())?;
    assert!(retry["discarded_findings"]
        .as_array()
        .is_some_and(|v| !v.is_empty()));
    let mut stream = a.events(Some(&id)).await?;
    a.send(&id, "请继续核对。").await?;
    stream.until("turn.delivered").await?;
    let next = a.mock.requests()[6].to_string();
    assert!(next.contains(safe) && next.contains("翻倍") && next.contains("不可作证或代入计算"));
    Ok(())
}

#[tokio::test]
async fn workbook_unavailable_review_with_local_error_gets_a_fresh_audit() -> Result<()> {
    let correct = "核对原表后的取值 IS!B2=100。";
    let a = Server::start(vec![
        Script::text("原表显示 IS!B2=999。"),
        Script::text("格式错误"),
        Script::text(correct),
        Script::text(APPROVE),
    ])
    .await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["text"], correct);
    assert_eq!(row["status"], "completed");
    assert_eq!(row["timing"]["audit_calls"], 2);
    assert!(!row.to_string().contains("999。"));
    Ok(())
}

#[tokio::test]
async fn workbook_rejection_keeps_analysis_and_separate_objections() -> Result<()> {
    let a = Server::start(vec![
        Script::calls(
            vec![(
                "workbook_query",
                json!({"file":"book.xlsx","mode":"range","address":"IS!B2:C2"}),
            )],
            "",
        ),
        Script::text("增长很高，见 IS!B2:C2。"),
        Script::text(REJECT),
        Script::text("收入仍可能翻倍，见 IS!B2:C2。"),
        Script::text(REJECT),
        Script::text("预计翻倍，见 IS!B2:C2。"),
        Script::text(REJECT),
    ])
    .await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["status"], "partial");
    assert_eq!(row["verificationMethod"], "workbook_pending_review");
    assert_eq!(row["text"], "预计翻倍，见 IS!B2:C2。");
    assert!(row["reviewNotice"].to_string().contains("遗漏应收"));
    assert!(row["report"].is_null() && row["researchViews"].is_null());
    Ok(())
}

#[tokio::test]
async fn workbook_confirmation_cannot_bypass_cell_verification() -> Result<()> {
    let disputed = "原表的金额为 IS!B2=999。";
    let draft = format!("{disputed}\n\n另有未披露的假设。");
    let review = json!({"pass":false,"issues":["假设未披露"],"confirmed_paragraph":disputed});
    let a = Server::start(vec![
        Script::text(&draft),
        Script::text(&review.to_string()),
        Script::text("仍显示 IS!B2=999。"),
        Script::text("仍显示 IS!B2=999。"),
    ])
    .await?;
    let row = workbook_turn(&a, &a.session().await?).await?;
    assert_eq!(row["status"], "partial");
    assert_eq!(row["verificationMethod"], "workbook_pending_review");
    assert_eq!(row["text"], draft);
    assert!(row["reviewNotice"].to_string().contains("999"));
    assert!(row["researchViews"].is_null());
    Ok(())
}

#[tokio::test]
async fn local_recheck_retries_only_invalid_or_truncated_results() -> Result<()> {
    let answer = "负债期限及票据明细需要交叉核对。";
    for (bad, retry, status) in [
        (
            Script::truncated(),
            Some(Script::checked(answer)),
            "revision_checked",
        ),
        (
            Script::text("错误的返回格式"),
            Some(Script::text("仍然无效")),
            "partial",
        ),
        (
            Script::text(
                r#"{"checks":[{"id":1,"state":"open","quote":"","reason":"仍缺少存货数据。"}]}"#,
            ),
            None,
            "partial",
        ),
    ] {
        let mut seq = vec![
            Script::text("请核对负债。"),
            Script::text(REJECT),
            Script::text(answer),
            bad,
        ];
        let expected = if retry.is_some() { 2 } else { 1 };
        seq.extend(retry);
        let mock = Mock::new(seq).await;
        let a = Server::configured(vec![], |c| {
            c.qwen4 = Some(local(&mock).unwrap());
            c.full_chat_review = false;
        })
        .await?;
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
        let record = stream.until("turn.delivered").await?["record"].clone();
        assert_eq!(record["status"], status, "{}", record["reason"]);
        assert_eq!(record["text"], answer);
        assert_eq!(record["timing"]["reconcile_calls"], expected);
        assert_eq!(record["timing"]["repair_calls"], 1);
        let req = mock.requests();
        assert_eq!(req.len(), 3 + expected as usize);
        if expected == 2 {
            assert_eq!(req[3]["messages"][1], req[4]["messages"][1]);
            assert_eq!(req[4]["max_tokens"], 4096);
            assert!(req[4].get("tools").is_none());
            assert!(!req[4].to_string().contains("错误的返回格式"));
        }
    }
    Ok(())
}
