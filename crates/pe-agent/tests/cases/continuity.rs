use super::*;

fn review(views: Value) -> Script {
    Script::text(&json!({"pass":true,"issues":[],"views":views}).to_string())
}

async fn ask(agent: &mut ResearchAgent, id: &str, q: &str) -> pe_agent::TurnOutcome {
    let mut req = TurnRequest::new(id, q);
    req.task = Task::Open;
    agent
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap()
}

fn packet(r: &Value) -> Value {
    serde_json::from_str(r["messages"][1]["content"].as_str().unwrap()).unwrap()
}

#[tokio::test]
async fn final_views_preserve_lineage_through_repair_gaps_and_restarts() {
    let dir = root();
    let initial = "线路提价可能源于需求恢复，需看同线客流。";
    let next = "节假日过后同线客流走弱，需求恢复判断下调。";
    let bad = "被退回的说法绝不允许出现在后续记录中。";
    let invalid=Script::text(&json!({"pass":false,"issues":["因果链缺一项"],"views":[{"id":0,"change":"提出","quote":bad}]}).to_string());
    let mock = Mock::new(vec![
        Script::text(initial),
        review(json!([{"id":0,"change":"提出","quote":"线路提价可能源于需求恢复"}])),
        Script::text(bad),
        invalid,
        Script::text("运力尚未恢复。"),
        Script::checked("运力尚未恢复"),
        Script::text(next),
        review(json!([{"id":1,"change":"削弱","quote":next}])),
        Script::text("需再按相同节假日口径核对运力。"),
        review(json!([{"id":1,"change":"撤回","quote":"没有出现在交付正文中的虚假证据"}])),
        Script::text("原先对需求回升的判断撤回。"),
        review(json!([{"id":1,"change":"撤回","quote":"原先对需求回升的判断撤回。"}])),
        Script::text("等待下一份客流月报。"),
        review(json!([{"id":1,"change":"保留","quote":"等待下一份客流月报。"}])),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.require_chat_review = true;
    let mut a = ResearchAgent::open(cfg.clone()).unwrap();
    let out = ask(&mut a, "a", "如何判断线路提价的原因？").await;
    assert_eq!(out.views[0].id, 1);
    assert_eq!(out.views[0].quote, initial);
    assert_eq!(out.timing.primary_calls + out.timing.audit_calls, 2);
    let gap = ask(&mut a, "b", "对照一下淡季表现。").await;
    assert_eq!(gap.status, Status::RevisionChecked);
    assert!(gap.views.is_empty());
    let second = ask(&mut a, "c", "假日后客流走弱，之前的判断有什么变化？").await;
    assert_eq!(second.views[0].quote, next);
    drop(a);
    let mut a = ResearchAgent::open(cfg.clone()).unwrap();
    let d = ask(&mut a, "d", "下一步找什么材料？").await;
    assert_eq!(d.status, Status::Completed);
    assert_eq!(d.skipped_views, 1);
    assert!(d.views.is_empty());
    assert_eq!(ask(&mut a, "e", "新证据推翻了什么？").await.views.len(), 1);
    let end = ask(&mut a, "f", "追踪下一期的什么数据？").await;
    assert!(end.views.is_empty());
    assert_eq!(end.skipped_views, 1);
    let captured = mock.requests();
    assert_eq!(captured.len(), 14);
    assert!(captured[6]["messages"].to_string().contains(initial));
    {
        let r = packet(&captured[7]);
        assert_eq!(r["prior_unverified"][0]["answer"], "运力尚未恢复。");
        assert_eq!(r["prior_answers"], json!([initial, ""]));
        assert_eq!(r["prior_questions"].as_array().unwrap().len(), 2);
        assert_eq!(r["prior_views"][0]["first"]["quote"], initial);
    }
    let r = packet(&captured[9]);
    assert_eq!(r["prior_answers"], json!([initial, "", next]));
    assert_eq!(r["prior_views"][0]["latest"]["change"], "削弱");
    assert_eq!(r["prior_views"][0]["latest"]["turn"], 3);
    assert_eq!(r["prior_views"][0]["first"]["quote"], initial);
    assert_eq!(
        packet(&captured[13])["prior_views"][0]["latest"]["change"],
        "撤回"
    );
    for req in &captured[6..] {
        assert!(!req.to_string().contains(bad));
        assert!(!req.to_string().contains("虚假证据"));
    }
    let empty = Mock::new(vec![Script::text("没有前文。"), Script::text(APPROVE)]).await;
    let mut other = empty.config(dir.path());
    other.session = "other".into();
    ask(
        &mut ResearchAgent::open(other).unwrap(),
        "isolated",
        "沿用之前的判断。",
    )
    .await;
    assert!(!json!(empty.requests()).to_string().contains("同线客流"));
}

#[tokio::test]
async fn changed_attachment_revokes_derived_followups_and_nested_history_search() {
    let dir = root();
    let name = "分站月报.txt";
    let f = dir.path().join(name);
    let view = "北区代收费用会拉低站点可比性。";
    let update = "该站点的旧估计需要按净额调整。";
    let mock = Mock::new(vec![
        Script::text(view),
        review(json!([{"id":0,"change":"提出","quote":view}])),
        Script::calls(vec![("history_search", json!({}))], "回查"),
        Script::text(update),
        review(json!([{"id":1,"change":"修订","quote":update}])),
        Script::calls(vec![("history_search", json!({}))], "回查"),
        Script::text("新版披露已拆分。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    for (i, q) in [
        "按附件分析站点口径，先核对收入27万元。",
        "原判断如何调整？",
        "根据新版附件重新分析。",
    ]
    .iter()
    .enumerate()
    {
        if i != 1 {
            std::fs::write(
                &f,
                if i == 0 {
                    "V1_ONLY 站点代收款未拆分"
                } else {
                    "V2_ONLY 结算表已拆分"
                },
            )
            .unwrap();
            a.import(&f).unwrap();
        }
        let mut req = TurnRequest::new(i.to_string(), *q);
        req.task = Task::Open;
        req.files.push(name.into());
        let result = a
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(result.status, Status::Completed, "{}", result.reason);
        if i == 1 {
            assert!(!result.context_sources.is_empty());
        }
    }
    let rs = mock.requests();
    assert!(rs[2]["messages"].to_string().contains(view));
    for req in &rs[5..] {
        let m = req["messages"].to_string();
        assert!(m.contains("V2_ONLY"));
        assert!(!m.contains("用户前问原话"));
        assert!(!m.contains("input_check"));
        for sensitive in [view, update, "V1_ONLY"] {
            assert!(!m.contains(sensitive), "{sensitive}")
        }
    }
    let hist = a.history().unwrap();
    assert_eq!(hist[1]["text"], update);
}

#[tokio::test]
async fn replacing_or_removing_a_file_preserves_user_terms_but_not_its_old_evidence() {
    let dir = root();
    let file = dir.path().join("验收记录.txt");
    let initial = "双方约定最迟四月八日完成验收。请核对附件。";
    let correction = "更正，双方约定的期限改为四月十日。按新记录再判断。";
    let mock = Mock::new(vec![
        Script::text("初次结论仅供本次参考。"),
        Script::text(APPROVE),
        Script::calls(
            vec![("history_search", json!({"keyword":"四月八日"}))],
            "核对约定",
        ),
        Script::text("修订后符合约定。"),
        Script::text(APPROVE),
        Script::calls(vec![("history_search", json!({}))], "核对前提"),
        Script::text("没有有效记录，无法确认。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.require_chat_review = true;
    let mut agent = ResearchAgent::open(cfg).unwrap();
    for (id, question, content) in [
        ("first", initial, Some("FIRST_ONLY 四月七日完成。")),
        ("replace", correction, Some("NEXT_ONLY 四月九日完成。")),
        ("remove", "凭证已撤回。能否确认履约？", None),
    ] {
        let mut req = TurnRequest::new(id, question);
        req.task = Task::Open;
        req.explicit_scope = true;
        if let Some(content) = content {
            std::fs::write(&file, content).unwrap();
            req.files.push(agent.import(&file).unwrap());
        }
        let out = agent
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
        if id == "remove" {
            assert!(out.sources.is_empty() && out.citation_versions.is_empty());
        }
    }
    let sent = mock.requests();
    assert_eq!(sent.len(), 8);
    for (i, request) in sent.iter().enumerate().skip(2) {
        let messages = request["messages"].to_string();
        assert!(
            messages.contains(initial),
            "lost the user condition at request {i}"
        );
        assert!(!messages.contains("FIRST_ONLY") && !messages.contains("初次结论"));
        if i >= 5 {
            assert!(messages.contains(correction));
            assert!(!messages.contains("NEXT_ONLY") && !messages.contains("修订后符合"));
        }
    }
    for (i, count) in [(3, 1), (6, 2)] {
        let tool = sent[i]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "tool")
            .unwrap();
        let hits: Vec<Value> = serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
        assert_eq!(hits.len(), count);
        assert_eq!(hits.last().unwrap()["question"], initial);
        assert!(hits
            .iter()
            .all(|row| row["text"].is_null() && row["sources"] == json!([])));
    }
    let audit = packet(&sent[7]);
    assert_eq!(audit["prior_questions"], json!([initial, correction]));
    assert_eq!(audit["prior_answers"], json!(["", ""]));
    assert_eq!(
        agent.history().unwrap()[0]["text"],
        "初次结论仅供本次参考。"
    );
}

#[tokio::test]
async fn revision_keeps_provenance_but_cannot_publish_a_view_without_its_own_review() {
    let dir = root();
    let good = "沿海站点按趟收费。缺少里程，无法比较单位运价。";
    let mock = Mock::new(vec![
        Script::text("各站点收费相同。"),
        Script::text(r#"{"pass":false,"issues":["可能按里程计费"]}"#),
        Script::text(good),
        Script::checked("缺少里程，无法比较单位运价"),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.require_chat_review = true;
    let mut a = ResearchAgent::open(cfg).unwrap();
    let f = dir.path().join("调价说明.txt");
    std::fs::write(&f, "沿海站点按趟收费。").unwrap();
    a.import(&f).unwrap();
    let mut r = TurnRequest::new("bounded", "依据附件分析沿海站点的收费依据和单位运价。");
    r.files.push("调价说明.txt".into());
    r.task = Task::Open;
    let o = a
        .turn(r, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(o.status, Status::RevisionChecked, "{}", o.reason);
    assert_eq!(o.text, good);
    assert!(o.views.is_empty());
    let rs = mock.requests();
    assert_eq!(rs.len(), 4);
    assert_eq!(packet(&rs[2])["draft"], "各站点收费相同。");
    assert_eq!(packet(&rs[2])["issues"], json!(["可能按里程计费"]));
    let reviewed = packet(&rs[3]);
    assert!(reviewed["basis"]["records"]
        .to_string()
        .contains("沿海站点按趟收费"));
    assert!(!reviewed["basis"]["records"]
        .to_string()
        .contains("可能按里程"));
    for r in &rs[1..3] {
        let data = packet(r);
        assert!(!data["evidence"].to_string().contains("可能按"));
        assert!(data["evidence"].to_string().contains("沿海站点按趟收费"));
    }
}

#[tokio::test]
async fn sensitivity_keeps_the_original_but_explicit_exclusion_removes_it() {
    let dir = root();
    let f = dir.path().join("年度排班.txt");
    std::fs::write(&f, "SOURCE_V1 淡季晚班按小时结算，不足一小时按一小时。").unwrap();
    let initial = "现有结算方式会放大零散出勤的成本。";
    let mock = Mock::new(vec![
        Script::text(initial),
        review(json!([{"id":0,"change":"提出","quote":initial}])),
        Script::text("淡季加班仍受单次结算的最低时长约束。"),
        Script::text(APPROVE),
        Script::text("本题没有给出结算口径。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    let name = a.import(&f).unwrap();
    for (id, q) in [
        ("start", "依据附件分析计价条款。"),
        ("sensitivity", "假如晚班拆开排班，影响如何？"),
        ("exclusion", "只用题设，改为统一定价后如何看待影响？"),
    ] {
        let mut req = TurnRequest::new(id, q);
        req.task = Task::Open;
        req.files.push(name.clone());
        let out = a
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
    }
    let sent = mock.requests();
    assert_eq!(sent.len(), 6);
    for req in &sent[2..4] {
        assert!(req["messages"].to_string().contains("SOURCE_V1"));
        assert!(req["messages"].to_string().contains(initial));
    }
    for req in &sent[4..] {
        assert!(!req["messages"].to_string().contains("SOURCE_V1"));
        assert!(!req["messages"].to_string().contains(initial));
    }
}

#[tokio::test]
async fn unread_text_is_read_before_repair_and_the_final_locator_is_versioned() {
    let dir = root();
    let f = dir.path().join("门店章程.txt");
    let mut document = "常规条款。\n".repeat(76);
    document.push_str("偏远地区需二次确认。\n");
    std::fs::write(&f, document).unwrap();
    let mock = Mock::new(vec![
        Script::text("新店无需审批（门店章程.txt L77）。"),
        Script::text(r#"{"pass":false,"issues":["门店章程第77行要求二次确认。"]}"#),
        Script::text("偏远地区需二次确认（门店章程.txt L77）。"),
        Script::checked("偏远地区需二次确认"),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    let file = a.import(&f).unwrap();
    let mut r = TurnRequest::new("read", "请依据附件分析开店条件。");
    r.task = Task::Open;
    r.files = vec![file.clone()];
    let out = a
        .turn(r, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::RevisionChecked, "{}", out.reason);
    assert!(out.text.contains("二次确认"));
    assert!(out
        .verification
        .content_anchors
        .contains("line:门店章程.txt#L77"));
    assert_eq!(out.citation_versions.get(&file), Some(&1));
    assert_eq!(out.timing.repair_calls, 1);
    let sent = mock.requests();
    assert!(!sent[0]["messages"].to_string().contains("偏远地区"));
    assert_eq!(sent.len(), 4);
    assert!(packet(&sent[3])["basis"]["records"]
        .to_string()
        .contains("偏远地区需二次确认"));
    for req in &sent[1..3] {
        assert!(packet(req)["evidence"]
            .to_string()
            .contains("偏远地区需二次确认"));
    }
}

#[tokio::test]
async fn scalar_working_is_not_evidence_for_a_different_scenario() {
    let dir = root();
    let mock = Mock::new(vec![
        Script::calls(vec![("calc", json!({"expression":"734*83"}))], "临时测算"),
        Script::text("测试中尚未确定数量。"),
        Script::text(APPROVE),
        Script::calls(vec![("history_search", json!({}))], "回查"),
        Script::text("按这次说明核对实际数量。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut c = mock.config(dir.path());
    c.require_chat_review = true;
    let mut a = ResearchAgent::open(c).unwrap();
    let from = ask(&mut a, "initial", "试算一次可能的交易规模。").await;
    assert!(from.sources.iter().any(|r| r.name == "calc" && r.ok));
    let to = ask(&mut a, "next", "现在用实际出库记录更正前面估计。").await;
    assert_eq!(to.status, Status::Completed);
    let sent = mock.requests();
    assert!(sent[2]["messages"].to_string().contains("734*83"));
    for request in &sent[3..] {
        let messages = request["messages"].to_string();
        assert!(!messages.contains("734*83") && !messages.contains("60922"));
        assert!(messages.contains("测试中尚未确定数量"));
    }
}

#[tokio::test]
async fn a_followup_retrieves_the_cited_text_line_before_unrelated_filler() {
    let dir = root();
    let name = "班组规定.txt";
    let p = dir.path().join(name);
    let filler = "巡查与物料保管按通用指引执行。".repeat(7) + "\n";
    std::fs::write(
        &p,
        filler.repeat(51) + "特别说明：报损需要双人复核。\n" + &filler.repeat(8),
    )
    .unwrap();
    let mock = Mock::new(vec![
        Script::text("关键例外需进一步核对（班组规定.txt L52）。"),
        Script::text(APPROVE),
        Script::text("报损需要两人复核（班组规定.txt L52）。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    a.import(&p).unwrap();
    let mut req = TurnRequest::new("setup", "分析附件。");
    req.task = Task::Open;
    req.files.push(name.into());
    let out = a
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed);
    let next = ask(&mut a, "next", "那条例外具体说了什么？").await;
    assert_eq!(next.status, Status::Completed);
    assert!(next.sources.is_empty());
    let rs = mock.requests();
    assert!(rs[2]["messages"]
        .to_string()
        .contains("特别说明：报损需要双人复核"));
    assert_eq!(next.citation_versions[name], 1);
}

#[tokio::test]
async fn read_selected_terms_and_revisit_original_conditions_without_an_extra_call() {
    let dir = root();
    let name = "履约条件.txt";
    let path = dir.path().join(name);
    std::fs::write(&path, "实际完成的航次按每次480元收费。").unwrap();
    let mock = Mock::new(vec![
        Script::text("计费取决于实际完成量。"),
        Script::text(APPROVE),
        Script::text("取消的航次不收费，单价改为450元。"),
        Script::text(APPROVE),
        Script::text("结算单按已完成航次开具，单价480元。"),
        Script::text(APPROVE),
        Script::text("本题只涉及进度。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    a.import(&path).unwrap();
    let first = "当月计划执行19次，请看收费依据。限200字。";
    let next = "12月取消4次，运费每次另减30元，怎么算？";
    let mut req = TurnRequest::new("first", first);
    req.task = Task::Open;
    req.files.push(name.into());
    let answer = a
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(answer.status, Status::Completed, "{}", answer.reason);
    assert!(answer.sources.iter().any(|r| r.name == "text_read" && r.ok));
    ask(&mut a, "second", next).await;
    let last = ask(&mut a, "third", "最后结算单怎么办？").await;
    assert_eq!(last.status, Status::Completed, "{}", last.reason);
    assert!(last.verification.blocking_issues.is_empty());
    ask(&mut a, "fourth", "仅用本题给出的条件，看施工进度。").await;
    let requests = mock.requests();
    assert_eq!(requests.len(), 8);
    assert!(requests[0]["messages"]
        .to_string()
        .contains("按每次480元收费"));
    assert!(packet(&requests[1]).get("input_check").is_none());
    let reminder = requests[4]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|msg| msg["content"].as_str())
        .find(|s| s.starts_with("用户前问原话"))
        .unwrap();
    let items: Value = serde_json::from_str(reminder.split_once('\n').unwrap().1).unwrap();
    assert_eq!(items, json!([[1, first], [2, next]]));
    let packet3 = packet(&requests[5]);
    assert_eq!(
        packet3["input_check"]["check_by_turn"],
        json!([[2, ["30元"]]])
    );
    assert!(!requests[6]["messages"].to_string().contains("用户前问原话"));
    assert!(packet(&requests[7]).get("input_check").is_none());
}

#[tokio::test]
async fn explicit_comparison_only_recalls_the_visible_prior_position() {
    let dir = root();
    let name = "月报.txt";
    let f = dir.path().join(name);
    let old = "结算周期延长，周转走弱，应收增加九成，达到987万元。";
    let mock = Mock::new(vec![
        Script::text(old),
        Script::text(APPROVE),
        Script::calls(vec![("history_search", json!({}))], "回查"),
        Script::text("现已按月结算。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    for (i, (q, body)) in [
        (
            "按附件看周转情况。",
            "OLD_ONLY 周转走弱，应收增加九成，达到987万元。",
        ),
        (
            "对照最新披露，你上一轮的判断还成立吗？",
            "NEW_ONLY 现已按月结算。",
        ),
    ]
    .iter()
    .enumerate()
    {
        std::fs::write(&f, body).unwrap();
        a.import(&f).unwrap();
        let mut req = TurnRequest::new(i.to_string(), *q);
        req.task = Task::Open;
        req.files.push(name.into());
        let out = a
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
    }
    let rs = mock.requests();
    for request in &rs[2..] {
        let s = request["messages"].to_string();
        assert!(
            s.contains("结算周期延长，周转走弱") && s.contains("superseded"),
            "{s}"
        );
        assert!(s.contains("NEW_ONLY") && !s.contains("OLD_ONLY"));
        assert!(!s.contains("987万元") && !s.contains("九成"));
    }
    let audit = packet(rs.last().unwrap());
    assert_eq!(audit["recalled_dialogue"][0]["superseded"], true);
    assert!(!audit["prior_answers"].to_string().contains("周转走弱"));
    let search = rs[3]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap();
    assert!(!search.to_string().contains("结算周期延长"));
    assert_eq!(a.history().unwrap()[0]["text"], old);
}
