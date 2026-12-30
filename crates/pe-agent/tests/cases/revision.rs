use super::*;

const QUESTION: &str = "本期有扩产计划，能推出产销增长吗？";
const DRAFT: &str = "未公开的首稿。扩产必然带来收入增长。";
const REVISED: &str = "仍需查投产进度。产能增加即可证明销量增长。";
const ISSUES: &str = r#"{"pass":false,"issues":["未交代投产进度","产能并不等于销量"]}"#;
const OPEN: &str = r#"{"checks":[
{"id":2,"state":"open","quote":"产能增加即可证明销量增长","reason":"仍把生产能力当成了实际销售，缺少出货证据。"},
{"id":1,"state":"fixed","quote":"需查投产进度","reason":"已指出投产进度待核。"}]}"#;

#[tokio::test]
async fn an_explicit_cap_survives_failed_compression_and_approval() {
    let long = "扩产计划无法证明销售已经增长，仍需核实订单与发货记录。";
    let short = "扩产不代表销量增长。";
    for (candidate, ok) in [
        (short, true),
        ("扩产不能直接证明销量增长，仍需查交付。", false),
    ] {
        let dir = root();
        let server = Mock::new(vec![
            Script::text(long),
            Script::text(long),
            Script::text(APPROVE),
            Script::text(candidate),
            Script::text(APPROVE),
        ])
        .await;
        let mut cfg = server.config(dir.path());
        cfg.full_chat_review = true;
        let out = ResearchAgent::open(cfg)
            .unwrap()
            .turn(
                TurnRequest::new("cap", "扩产能说明销量增长吗？全文限12字。"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(out.text, candidate);
        assert_eq!(out.timing.audit_rounds, 2);
        assert_eq!(out.timing.revision_rounds, 1);
        assert_eq!(out.timing.compression_calls, 1);
        assert_eq!(out.status == Status::Completed, ok);
        let receipt = json!(out);
        assert_eq!(pe_agent::released_answer(&receipt).is_some(), ok);
        if !ok {
            let (_, notice) = pe_agent::workbench_answer(&receipt).unwrap();
            assert!(notice.title.contains("字数"));
        }
    }
}

#[tokio::test]
async fn full_review_cannot_be_reused_for_an_unbound_edit() {
    let d = root();
    let text = "扩产不能直接证明销量增长，需查客户订单与交付记录。";
    let server = Mock::new(vec![
        Script::text(DRAFT),
        Script::text(ISSUES),
        Script::text(text),
        Script::text(APPROVE),
    ])
    .await;
    let mut cfg = server.config(d.path());
    cfg.full_chat_review = true;
    let out = ResearchAgent::open(cfg)
        .unwrap()
        .turn(
            TurnRequest::new("resubmit", QUESTION),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    let receipt = json!(out);
    assert_eq!(pe_agent::released_answer(&receipt), Some(text));
    assert_eq!(out.timing.audit_rounds, 2);
    assert_eq!(out.timing.reconcile_calls, 0);
    for stale in [
        Value::Null,
        json!(pe_verify::publish::hash(DRAFT.as_bytes())),
    ] {
        let mut forged = receipt.clone();
        forged["reviewed_sha256"] = stale;
        assert!(pe_agent::released_answer(&forged).is_none());
    }
    let mut lookup = receipt;
    lookup["audit"] = json!([]);
    lookup["verification"]["can_skip_llm_audit"] = json!(true);
    assert!(pe_agent::released_answer(&lookup).is_none());
}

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
        json!({"question":QUESTION,"basis":{"original":DRAFT,"prior_questions":[],"records":[],"records_omitted":false},"revision":REVISED,"issues":[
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
        "/revision_check/basis_sha256",
        "/reviewed_sha256",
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

#[tokio::test]
async fn a_grounded_objection_to_the_edit_can_restore_but_never_approve_the_original() {
    // Swap the premise and the correct answer. The runtime should have
    // no preference for one particular interpretation of this relationship.
    for (subject, other) in [("委托方", "承运方"), ("承运方", "委托方")] {
        for grounded in [true, false] {
            let input = format!("协议由{subject}承担额外支出");
            let question = format!("{input}。请评估成本归属。");
            let original = format!("按约定，该成本由{subject}负担。");
            let revised = format!("应计入{other}成本。");
            let check = json!({"checks":[{"id":1, "state":"regressed",
                "source_quote": if grounded {input.as_str()}else{"与事实不符的归属"},
                "quote":format!("{other}成本"),"reason":"修订变更了已约定的付款责任。"}]});
            let mock = Mock::new(vec![
                Script::text(&original),
                Script::text(r#"{"pass":false,"issues":["请更换成本承担者"]}"#),
                Script::text(&revised),
                Script::text(&check.to_string()),
            ])
            .await;
            let dir = root();
            let mut req = TurnRequest::new("test", &question);
            req.task = Task::Open;
            let out = mock
                .agent(dir.path())
                .turn(req, CancellationToken::new(), events().0)
                .await
                .unwrap();
            assert_eq!(out.status, Status::Partial, "{}", out.reason);
            assert_eq!(out.timing.reconcile_calls, 1);
            let receipt = json!(out);
            assert!(pe_agent::released_answer(&receipt).is_none());
            let (body, notice) = pe_agent::qualified_answer(&receipt).unwrap();
            assert_eq!(
                body,
                if grounded {
                    original.as_str()
                } else {
                    revised.as_str()
                }
            );
            assert!(notice.checked_edit.is_none());
            assert_eq!(notice.title.contains("保留原稿"), grounded);
            if grounded {
                assert!(!json!(notice).to_string().contains(other));
            }
        }
    }
}

#[tokio::test]
async fn a_mixed_edit_preserves_the_valid_correction_and_flags_the_conflict() {
    let mut s = scripts();
    s.push(Script::text(&OPEN.replace(
        "\"open\"",
        "\"regressed\",\"source_quote\":\"本期有扩产计划\"",
    )));
    let (out, _) = run(s).await;
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.text, REVISED);
    let r = json!(out);
    let (_, notice) = pe_agent::qualified_answer(&r).unwrap();
    assert_eq!(notice.items.len(), 1);
    assert!(notice.checked_edit.is_none());
    assert!(notice.items[0].detail.contains("出货证据"));
}

#[tokio::test]
async fn inconsistent_review_arithmetic_is_neither_an_edit_instruction_nor_approval() {
    let d = root();
    let answer = "每年可用时段为二十四个，按月平均分配。";
    let mock = Mock::new(vec![
        Script::text(answer),
        Script::text(
            r#"{"pass":false,"issues":["年度排期应按每月两次改为12×2=36，调高预计使用次数。"]}"#,
        ),
    ])
    .await;
    let mut req = TurnRequest::new("schedule", "每月有两个可用时段。请说明年度排期。");
    req.task = Task::Open;
    let result = mock
        .agent(d.path())
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(result.status, Status::Partial);
    assert_eq!(result.text, answer);
    assert_eq!(result.audit, vec![AuditVerdict::Unavailable]);
    assert_eq!(result.timing.repair_calls, 0);
    assert!(result.reason.contains("未通过复算"));
    let receipt = json!(result);
    assert!(pe_agent::released_answer(&receipt).is_none());
    let (_, notice) = pe_agent::qualified_answer(&receipt).unwrap();
    assert!(notice.checked_edit.is_none());
    assert!(!json!(notice).to_string().contains("36"));
    assert_eq!(mock.requests().len(), 2);
}

#[tokio::test]
async fn inconsistent_review_comparisons_cannot_trigger_a_repair() {
    for (question, answer, objection) in [
        (
            "支出7万元，预算12万元。是否超支？",
            "支出低于预算，没有超支。",
            "调高预算。7万元大于12万元。",
        ),
        (
            "完成率为81%，要求至少达到75%。是否达标？",
            "完成率已超过要求，达标。",
            "改为未达标。81%小于75%。",
        ),
    ] {
        let dir = root();
        let review = json!({"pass":false,"issues":[objection]});
        let mock = Mock::new(vec![
            Script::text(answer),
            Script::text(&review.to_string()),
            Script::text("原判断有误。"),
            Script::checked("原判断有误"),
        ])
        .await;
        let mut req = TurnRequest::new("comparison", question);
        req.task = Task::Open;
        let out = mock
            .agent(dir.path())
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.timing.repair_calls, 0, "{objection}");
        assert_eq!(mock.requests().len(), 2);
        assert_eq!(out.status, Status::Partial);
        assert_eq!(out.text, answer);
        assert_eq!(out.audit, vec![AuditVerdict::Unavailable]);
        let receipt = json!(out);
        assert!(pe_agent::released_answer(&receipt).is_none());
        let (_, notice) = pe_agent::qualified_answer(&receipt).unwrap();
        assert!(notice.checked_edit.is_none());
        assert!(!json!(notice).to_string().contains(objection));
    }
}

#[tokio::test]
async fn inconsistent_review_arithmetic_in_a_fixed_reason_leaves_the_point_uncertain() {
    let dir = root();
    let revised = "两组合计26人。";
    let check = json!({"checks":[{
        "id":1,"state":"fixed","quote":"合计26人","reason":"复算19+7=28。"
    }]});
    let mock = Mock::new(vec![
        Script::text("甲组有19人。"),
        Script::text(r#"{"pass":false,"issues":["未给出两组合计人数。"]}"#),
        Script::text(revised),
        Script::text(&check.to_string()),
    ])
    .await;
    let mut req = TurnRequest::new("total", "甲组19人，乙组7人。两组合计多少人？");
    req.task = Task::Open;
    let out = mock
        .agent(dir.path())
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(mock.requests().len(), 4);
    assert_eq!(out.timing.reconcile_calls, 1);
    assert_eq!(out.text, revised);
    assert_eq!(out.status, Status::Partial);
    let receipt = json!(out);
    assert_eq!(receipt["revision_check"]["checks"][0]["state"], "uncertain");
    assert!(pe_agent::released_answer(&receipt).is_none());
    let (_, notice) = pe_agent::qualified_answer(&receipt).unwrap();
    assert!(notice.checked_edit.is_none());
    assert!(!json!(notice).to_string().contains("19+7=28"));
}

fn versions(dir: &std::path::Path, id: &str) -> Value {
    let db = pe_store::Store::open(dir.join("research.sqlite")).unwrap();
    db.answer_versions(&"test".into(), &id.into())
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn private_versions_survive_restart_without_entering_the_next_turn() {
    let d = root();
    let first = "尚未复核的独立首稿。".repeat(7);
    let shortened = "独立待核稿尚未到账。";
    let revised = "未能确认是否收款。";
    let mock = Mock::new(vec![
        Script::text(&first),
        Script::text(shortened),
        Script::text(r#"{"pass":false,"issues":["表述过于确定"]}"#),
        Script::text(revised),
        Script::checked("未能确认是否收款"),
        Script::text("需要银行凭据。"),
        Script::text(APPROVE),
    ])
    .await;
    let result = mock
        .agent(d.path())
        .turn(
            TurnRequest::new("track", "分析收款，限30字。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(result.text, revised);
    let v = versions(d.path(), "track");
    let expected = [
        ("first", first.as_str()),
        ("compression_candidate", shortened),
        ("review", shortened),
        ("repair_candidate", revised),
        ("adopted", revised),
        ("final", revised),
    ];
    assert_eq!(v["steps"].as_array().unwrap().len(), expected.len());
    assert_eq!(v["texts"].as_object().unwrap().len(), 3);
    for (step, (name, body)) in v["steps"].as_array().unwrap().iter().zip(expected) {
        let hash = pe_verify::publish::hash(body.as_bytes());
        assert_eq!(step["stage"], name);
        assert_eq!(step["sha256"], hash);
        assert_eq!(v["texts"][&hash], body);
    }
    let mut agent = mock.agent(d.path());
    let history = json!(agent.history().unwrap()).to_string();
    agent
        .turn(
            TurnRequest::new("next", "继续说需要什么凭证。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    for s in [
        history,
        json!(result).to_string(),
        json!(&mock.requests()[5..]).to_string(),
    ] {
        assert!(!s.contains("独立首稿") && !s.contains("独立待核稿"));
    }
}

#[tokio::test]
async fn rejected_rewrite_is_recorded_separately_from_the_retained_body() {
    let d = root();
    let bad = "请将结论改为5×9=77。";
    let mock = Mock::new(vec![
        Script::text(DRAFT),
        Script::text(ISSUES),
        Script::text(bad),
    ])
    .await;
    let out = mock
        .agent(d.path())
        .turn(
            TurnRequest::new("failed_edit", QUESTION),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.text, DRAFT);
    let v = versions(d.path(), "failed_edit");
    let steps = v["steps"].as_array().unwrap();
    assert_eq!(steps[2]["stage"], "repair_candidate");
    assert_eq!(steps[2]["sha256"], pe_verify::publish::hash(bad.as_bytes()));
    assert_eq!(steps.len(), 4);
    assert_eq!(steps[3]["stage"], "final");
    assert_eq!(steps[3]["sha256"], steps[0]["sha256"]);
}

#[tokio::test]
async fn scoped_edits_share_the_primary_request_and_recheck_the_merged_answer() {
    let draft = "采购计划已批准。\n\n物料全部入库。";
    let question = "计划已批准，实际交付未知。写一份进展说明。";
    let mut first = None;
    for scoped in [false, true] {
        let d = root();
        let fixed = "采购计划已批准。\n\n入库情况待核实。";
        let patch = r#"{"edits":[{"issue":1,"before":"物料全部入库","after":"入库情况待核实"}]}"#;
        let mock = Mock::new(vec![
            Script::text(draft),
            Script::text(r#"{"pass":false,"issues":["未提供入库凭据"]}"#),
            Script::text(if scoped { patch } else { fixed }),
            Script::checked("入库情况待核实"),
        ])
        .await;
        let mut c = mock.config(d.path());
        c.scoped_chat_edits = scoped;
        let result = ResearchAgent::open(c)
            .unwrap()
            .turn(
                TurnRequest::new("local", question),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(result.text, fixed);
        assert_eq!(result.status, Status::RevisionChecked);
        let req = mock.requests();
        assert_eq!(req.len(), 4);
        if let Some(original) = &first {
            assert_eq!(&req[0], original)
        } else {
            first = Some(req[0].clone())
        }
        assert_eq!(req[2]["response_format"]["type"] == "json_object", scoped);
        let checked: Value =
            serde_json::from_str(req[3]["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(checked["revision"], fixed);
        assert_eq!(checked["basis"]["original"], draft);
    }
}

#[tokio::test]
async fn scoped_edit_with_missing_anchor_never_delivers_json_or_unchecked_rewrite() {
    let d = root();
    let mock = Mock::new(vec![
        Script::text(DRAFT),
        Script::text(ISSUES),
        Script::text(r#"{"edits":[{"issue":1,"before":"不存在的段落","after":"无依据的改写"}]}"#),
    ])
    .await;
    let mut c = mock.config(d.path());
    c.scoped_chat_edits = true;
    let result = ResearchAgent::open(c)
        .unwrap()
        .turn(
            TurnRequest::new("missing", QUESTION),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(result.text, DRAFT);
    assert_eq!(result.status, Status::Partial);
    assert_eq!(mock.requests().len(), 3);
}

#[tokio::test]
async fn coverage_audit_changes_only_the_reviewer_system_message() {
    let mut controls = Vec::new();
    for enabled in [false, true] {
        let d = root();
        let mock = Mock::new(vec![
            Script::text(&"阶段说明内容待核实。".repeat(10)),
            Script::text("已完成备案。"),
            Script::text(r#"{"pass":false,"issues":["现有记录仅确认递交，未确认备案完成。"]}"#),
            Script::text("申请已递交，备案进度待确认。"),
            Script::checked("备案进度待确认"),
        ])
        .await;
        let mut c = mock.config(d.path());
        c.coverage_audit = enabled;
        let out = ResearchAgent::open(c)
            .unwrap()
            .turn(
                TurnRequest::new("review", "材料只说申请已递交。给同事写进度，限20字。"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(out.status, Status::RevisionChecked);
        let mut calls = mock.requests();
        assert_eq!(calls.len(), 5);
        let system = calls[2]["messages"][0]["content"].take();
        assert_eq!(
            system
                .as_str()
                .unwrap()
                .contains("逐项复算，把结果代回文字"),
            enabled
        );
        assert_eq!(audited_text(&calls[2]), "已完成备案。");
        controls.push(calls);
    }
    // Includes primary, compression, audit payload, repair and reconciliation.
    assert_eq!(controls[0], controls[1]);
}

#[tokio::test]
async fn coverage_audit_forwards_independent_findings_in_one_review() {
    let d = root();
    let draft = "均价为每件五元。销量下滑。";
    let issues = json!(["均价单位应为元每箱。", "本期销量高于上期，方向写反。"]);
    let mock = Mock::new(vec![
        Script::text(draft),
        Script::text(&json!({"pass":false,"issues":issues}).to_string()),
        Script::text("均价每箱五元。销量上升。"),
        Script::text(
            r#"{"checks":[
            {"id":1,"state":"fixed","quote":"每箱五元","reason":"与报价单位一致。"},
            {"id":2,"state":"fixed","quote":"销量上升","reason":"本期多售一箱。"}]}"#,
        ),
    ])
    .await;
    let mut c = mock.config(d.path());
    c.coverage_audit = true;
    let out = ResearchAgent::open(c)
        .unwrap()
        .turn(
            TurnRequest::new(
                "one",
                "按箱报价五元，销量从两箱到三箱。简述均价和销量变化。",
            ),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(out.status, Status::RevisionChecked);
    assert_eq!(out.timing.audit_calls, 1);
    assert_eq!(out.timing.repair_calls, 1);
    assert_eq!(out.timing.reconcile_calls, 1);
    assert_eq!(json!(out.audit)[0]["issues"], issues);
    let calls = mock.requests();
    assert_eq!(calls.len(), 4);
    assert_eq!(audited_text(&calls[1]), draft);
    let repair = calls[2]["messages"].to_string();
    for issue in issues.as_array().unwrap() {
        assert!(repair.contains(issue.as_str().unwrap()));
    }
}

#[tokio::test]
async fn explicit_counts_survive_an_incorrect_editor_or_approval() {
    let q = "请按一因两策的形式写一份整改建议。";
    let bad = "因：工序繁复。策：梳理流程。因：复核不足。策：做好抽查。";
    let good = "因：流程不清。策：梳理流程。策：开展抽查。";
    for (candidate, ok) in [
        (good, true),
        (
            "因：流程不清。策：列清单。因：资料不足。策：开展抽查。",
            false,
        ),
    ] {
        let dir = root();
        let mock = Mock::new(vec![
            Script::text(bad),
            Script::text(APPROVE),
            Script::text(candidate),
            Script::text(APPROVE),
        ])
        .await;
        let mut cfg = mock.config(dir.path());
        cfg.full_chat_review = true;
        let out = ResearchAgent::open(cfg)
            .unwrap()
            .turn(
                TurnRequest::new("requirements", q),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(out.status == Status::Completed, ok);
        assert_eq!(pe_agent::released_answer(&json!(out)).is_some(), ok);
        let calls = mock.requests();
        assert!(calls[1]["messages"].to_string().contains("DeliveryFormat"));
        assert!(calls[2]["messages"].to_string().contains("DeliveryFormat"));
        if ok {
            assert_eq!(out.text, good);
            assert_eq!(out.timing.audit_rounds, 2)
        }
    }
}
