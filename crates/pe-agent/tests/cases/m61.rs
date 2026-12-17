use super::*;
use pe_core::{MaterialId, Period, SourceKind};

fn indexed(root: &Path, file: &str, project: &str) -> Vec<pe_store::StoredFact> {
    pe_store::Store::reader(root.join("research.sqlite"))
        .unwrap()
        .query_facts(
            &project.into(),
            &pe_store::FactQuery {
                material: Some(&MaterialId(file.into())),
                ..Default::default()
            },
        )
        .unwrap()
}

async fn turn(agent: &mut ResearchAgent, id: &str, file: &str, q: &str) -> pe_agent::TurnOutcome {
    let mut request = TurnRequest::new(id, q);
    request.files.push(file.to_owned());
    request.explicit_scope = true;
    request.online = Some(false);
    agent
        .turn(request, CancellationToken::new(), events().0)
        .await
        .unwrap()
}

#[tokio::test]
async fn new_workbook_session_uses_a_locator_and_rereads_the_exact_cell() {
    let dir = root();
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "定位"),
        Script::text(A1),
        Script::text(A1),
        Script::text("附件内容已经改变。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut first = mock.agent(dir.path());
    first.import(book()).unwrap();
    let original = turn(&mut first, "one", BOOK, Q1).await;
    assert_eq!(original.status, Status::Completed, "{}", original.reason);
    assert_eq!(
        (original.timing.index_lookups, original.timing.index_hits),
        (1, 0)
    );
    let rows = indexed(dir.path(), BOOK, "test");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].fact.locator, "IS!B2");
    assert_eq!(rows[0].fact.period, Period::Annual(2024));
    assert_eq!(rows[0].fact.source_kind, SourceKind::WorkbookCell);
    assert!(indexed(dir.path(), BOOK, "other").is_empty());
    drop(first);
    let mut cfg = mock.config(dir.path());
    cfg.session = "independent".into();
    let mut second = ResearchAgent::open(cfg.clone()).unwrap();
    let reread = turn(&mut second, "two", BOOK, Q1).await;
    assert_eq!(
        (reread.timing.index_lookups, reread.timing.index_hits),
        (1, 1)
    );
    assert_eq!(reread.sources.len(), 1);
    assert_eq!(reread.sources[0].name, "workbook_query");
    assert_eq!(reread.sources[0].args["address"], "IS!B2");
    assert_eq!(reread.sources[0].result["sha256"], rows[0].sha256);
    assert_eq!(reread.sources[0].result["cells"][0]["value"], "100");
    assert_eq!(reread.status, Status::Completed, "{}", reread.reason);
    assert_eq!(reread.timing.primary_calls, 1);
    assert!(!mock.requests()[2]["messages"].to_string().contains(A1));
    assert!(mock.requests()[2]["messages"].to_string().contains("IS!B2"));
    let replacement = dir.path().join(BOOK);
    std::fs::copy(
        book().with_file_name("星河科技经营模型_虚构演示.xlsx"),
        &replacement,
    )
    .unwrap();
    second.import(&replacement).unwrap();
    assert!(indexed(dir.path(), BOOK, "test").is_empty());
    cfg.session = "after_change".into();
    let out = turn(&mut ResearchAgent::open(cfg).unwrap(), "three", BOOK, Q1).await;
    assert_eq!(out.timing.index_hits, 0);
    assert_eq!(mock.requests().len(), 5);
    assert!(!mock.requests()[3]["messages"].to_string().contains("IS!B2"));
}

#[tokio::test]
async fn physical_pdf_grid_reaches_generation_review_store_and_later_reread() {
    let dir = root();
    let file = "ledger.pdf";
    let mock = Mock::new(vec![
        Script::text("本轮只讨论经营口径。"),
        Script::text(APPROVE),
        Script::text("请先确认集团的币种。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    // Use the same synthetic PDF fixture as the Python reader tests, not a
    // fabricated JSON tool response or a hosted document.
    let result=std::process::Command::new(&cfg.python)
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime"))
        .arg("-B").arg("-c").arg(r#"
import pymupdf,sys
from test_evidence import grid
with pymupdf.open() as pdf:
    pdf.new_page()
    page=pdf.new_page()
    page.insert_text((40,44),"Entity: Orchard Group")
    page.insert_text((40,90),"Unit: USD millions")
    grid(page,[["Item","FY2025","FY2024","YoY"],["Sales","105","100","5%"],["Cost","(81)","(70)","16%"]])
    pdf.save(sys.argv[1])
"#).arg(dir.path().join(file)).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let mut first = ResearchAgent::open(cfg.clone()).unwrap();
    first.import(dir.path().join(file)).unwrap();
    let out = turn(&mut first, "A", file, "分析附件 2025 年 Sales 表的口径。").await;
    assert_eq!(
        out.status,
        Status::Completed,
        "{} {:?}",
        out.reason,
        out.sources
    );
    let requests = mock.requests();
    let sent = requests[0]["messages"].to_string();
    assert!(
        sent.contains("原表单元格") && sent.contains("Sales") && sent.contains("p2#T1:R2C2"),
        "{sent}"
    );
    let packet: Value =
        serde_json::from_str(requests[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(
        packet["disclosure_index"]
            .to_string()
            .contains("p2#T1:R2C2"),
        "{packet}"
    );
    assert!(!packet["evidence"].to_string().contains("table_cells"));
    let facts = indexed(dir.path(), file, "test");
    assert_eq!(facts.len(), 5, "{facts:?}");
    let sales = facts
        .iter()
        .find(|f| f.fact.locator == "p2#T1:R2C2")
        .unwrap();
    assert_eq!(sales.fact.metric, "Sales");
    assert_eq!(sales.fact.entity, "Orchard Group");
    assert_eq!(sales.fact.source_kind, SourceKind::PdfTableCell);
    assert_eq!(sales.fact.period, Period::Annual(2025));
    assert_eq!(sales.fact.quantity.currency, pe_core::Currency::Usd);
    assert_eq!(sales.fact.quantity.value.to_string(), "105");
    assert!(sales.fact.origin.bbox.is_some());
    cfg.session = "another".into();
    let mut second = ResearchAgent::open(cfg).unwrap();
    let out = turn(&mut second, "B", file, "2025 年 Sales 是多少？").await;
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.timing.index_hits, 1);
    assert_eq!(out.sources.len(), 1);
    assert_eq!(out.sources[0].args["page"], 2);
    assert_eq!(out.sources[0].args["mode"], "page");
    assert_eq!(out.sources[0].result["sha256"], sales.sha256);
    assert!(out.sources[0].result["text"]
        .as_str()
        .unwrap()
        .contains("105"));
    assert!(!mock.requests()[2]["messages"]
        .to_string()
        .contains("本轮只讨论经营口径"));
    assert_eq!(mock.requests().len(), 4);
}

#[tokio::test]
async fn qualified_first_turn_survives_followups_without_becoming_a_source_or_a_view() {
    let dir = root();
    let first = "提价可能来自客群变化，需核实新客户占比。";
    let wrong = "这是从未对用户展示的被弃改稿。";
    let rejection = r#"{"pass":false,"issues":["“客群变化”仍缺合同证据"],"views":[{"id":0,"change":"提出","quote":"客群变化"}]}"#;
    let mut scripts = vec![
        Script::calls(vec![range("IS!B2")], "查原表"),
        Script::text(first),
        Script::text(rejection),
        Script::text(&format!("{wrong}√0.0075=10%。")),
    ];
    for _ in 0..3 {
        scripts.extend([
            Script::text("应再看续签数量和合同日期。"),
            Script::text(APPROVE),
        ]);
    }
    scripts.extend([
        Script::calls(
            vec![("history_search", json!({"keyword":"客群"}))],
            "查找上文",
        ),
        Script::text("先前关于客户结构的判断仍需核实。"),
        Script::text(REJECT),
        Script::text("此前关于客户结构的判断缺少续签记录。"),
        Script::checked("判断缺少续签记录"),
    ]);
    let mock = Mock::new(scripts).await;
    let mut a = mock.agent(dir.path());
    a.import(book()).unwrap();
    let out = turn(&mut a, "one", BOOK, "提价是否可持续？").await;
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.text, first);
    assert!(out.views.is_empty());
    // Only the original workbook cell is reusable, even if its interpretation is disputed.
    let receipt_cells = indexed(dir.path(), BOOK, "test");
    assert_eq!(receipt_cells.len(), 1);
    assert_eq!(receipt_cells[0].fact.locator, "IS!B2");
    assert_eq!(receipt_cells[0].fact.quantity.value.to_string(), "100");
    assert!(pe_agent::released_answer(&json!(out)).is_none());
    for n in 2..=4 {
        let o = turn(&mut a, &format!("turn{n}"), BOOK, "另看续签的数量与日期。").await;
        assert_eq!(o.status, Status::Completed, "{}", o.reason);
    }
    drop(a);
    let mut a = mock.agent(dir.path());
    let out = turn(&mut a, "five", BOOK, "最初的看法有哪些改变？").await;
    assert_eq!(out.status, Status::RevisionChecked, "{}", out.reason);
    assert_eq!(
        (out.timing.audit_rounds, out.timing.revision_rounds),
        (1, 1)
    );
    let reqs = mock.requests();
    assert_eq!(reqs.len(), 15);
    let followup: Value =
        serde_json::from_str(reqs[14]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(followup.get("prior_unverified").is_none());
    assert!(!followup.to_string().contains(first));
    for r in &reqs[10..14] {
        let m = r["messages"].to_string();
        assert!(m.contains(first) && m.contains("仍缺合同证据"));
        assert!(!m.contains(wrong) && !m.contains(rejection));
    }
    let tool = reqs[11]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["role"] == "tool")
        .unwrap();
    let found: Value = serde_json::from_str(tool["content"].as_str().unwrap()).unwrap();
    assert_eq!(found[0]["prior_unverified"]["turn"], 1);
    assert!(found[0]["text"].is_null());
    for r in &reqs[12..14] {
        let packet: Value =
            serde_json::from_str(r["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(packet["prior_answers"][0], "");
        assert!(packet["prior_views"].is_null());
        assert_eq!(packet["prior_unverified"][0]["turn"], 1);
        assert_eq!(
            packet["prior_unverified"][0]["question"],
            "提价是否可持续？"
        );
        assert_eq!(packet["prior_unverified"][0]["answer"], first);
        assert!(packet["previous_evidence"].to_string().contains("IS!B2"));
        for key in [
            "input_check",
            "disclosure_index",
            "evidence",
            "previous_evidence",
        ] {
            assert!(!packet[key].to_string().contains(first));
        }
    }
    assert_eq!(
        indexed(dir.path(), BOOK, "test")[0].fact,
        receipt_cells[0].fact
    );
}

#[tokio::test]
async fn invalid_reviews_do_not_trigger_a_second_opinion_and_placeholder_text_never_passes() {
    for raw in [
        "{}",
        r#"{"pass":true,"pass":false}"#,
        r#"{"pass":true} {"pass":false}"#,
        r#"{"pass":true} {"pass":false"#,
        "未收到有效判定",
    ] {
        let dir = root();
        let mock = Mock::new(vec![
            Script::text("本轮未能查到付款日期。"),
            Script::text(raw),
        ])
        .await;
        let out = mock
            .agent(dir.path())
            .turn(
                TurnRequest::new("x", "分析付款时间。"),
                CancellationToken::new(),
                events().0,
            )
            .await
            .unwrap();
        assert_eq!(out.status, Status::Partial);
        assert_eq!(out.audit, [AuditVerdict::Unavailable]);
        assert_eq!(mock.requests().len(), 2);
        let stored = json!(out);
        assert!(pe_agent::qualified_answer(&stored)
            .unwrap()
            .1
            .title
            .contains("未完成"));
        assert!(pe_agent::released_answer(&stored).is_none());
    }
    for raw in [
        "...",
        "正在生成……",
        "  ",
        "\x60\x60\x60json\n{\"issues\":[]}\n\x60\x60\x60",
    ] {
        assert!(!pe_verify::readable_body(raw));
    }
}

#[tokio::test]
async fn exact_cell_reread_overrules_a_stale_index_and_manual_search_discloses_no_value() {
    let dir = root();
    let mock=Mock::new(vec![
        Script::calls(vec![range("IS!B2")],"取数"),Script::text(A1),
        Script::calls(vec![("fact_query",json!({"file":BOOK,"entity":"甲公司","metric":"营业收入","period":"2024","basis":"Unknown"}))],"查找来源"),
        Script::text(A1)
    ]).await;
    let mut first = mock.agent(dir.path());
    first.import(book()).unwrap();
    let start = turn(&mut first, "start", BOOK, Q1).await;
    assert_eq!(start.status, Status::Completed);
    drop(first);
    // Simulate a bad historical index with a valid location and file version.
    // The current file is not changed. Recovery must use the actual tool result.
    let mut stale = indexed(dir.path(), BOOK, "test").remove(0).fact;
    stale.quantity.value = pe_core::Decimal::from(7654321);
    stale.origin.raw_text = "7654321".into();
    pe_store::Store::open(dir.path().join("research.sqlite"))
        .unwrap()
        .write_facts(&"test".into(), &[stale])
        .unwrap();
    let mut cfg = mock.config(dir.path());
    cfg.session = "fresh".into();
    let mut other = ResearchAgent::open(cfg).unwrap();
    let out = turn(&mut other, "fresh", BOOK, Q1).await;
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!((out.timing.index_lookups, out.timing.index_hits), (1, 0));
    assert_eq!(out.sources[0].result["cells"][0]["value"], "100");
    let sent = mock.requests();
    assert_eq!(sent.len(), 4);
    for req in &sent[2..] {
        assert!(!req["messages"].to_string().contains("7654321"));
    }
    let locator: Value = serde_json::from_str(
        sent[3]["messages"].as_array().unwrap().last().unwrap()["content"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(locator["kind"], "locator_index");
    assert_eq!(locator["facts"][0]["locator"], "IS!B2");
    assert!(
        locator["facts"][0].get("value").is_none() && locator["facts"][0].get("quantity").is_none()
    );
    assert_eq!(
        indexed(dir.path(), BOOK, "test")[0]
            .fact
            .quantity
            .value
            .to_string(),
        "100"
    );
}

#[tokio::test]
async fn automatic_history_is_bounded_and_omitted_exchanges_are_searchable_in_this_session() {
    let dir = root();
    let mut scripts = Vec::new();
    for n in 1..=12 {
        scripts.extend([
            Script::text(&format!("站点序号 {n} 暂时缺少完整资料。")),
            Script::text(APPROVE),
        ]);
    }
    scripts.extend([
        Script::calls(
            vec![("history_search", json!({"keyword":"海运合同"}))],
            "检索",
        ),
        Script::text("回到之前对运价的判断。"),
        Script::text(APPROVE),
    ]);
    let mock = Mock::new(scripts).await;
    let mut a = mock.agent(dir.path());
    for i in 1..=12 {
        let title = match i {
            1 => "出发地条件",
            2 => "海运合同",
            3 => "公路运价折扣",
            _ => "其他事项",
        };
        let mut req = TurnRequest::new(format!("st-{i}"), title);
        req.task = Task::Open;
        let out = a
            .turn(req, CancellationToken::new(), events().0)
            .await
            .unwrap();
        assert_eq!(out.status, Status::Completed, "{}", out.reason);
    }
    let mut req = TurnRequest::new("continue", "公路运价折扣有哪些变化？");
    req.task = Task::Open;
    let out = a
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    let sent = mock.requests();
    let prompt = sent[24]["messages"].to_string();
    assert!(
        prompt.contains("出发地条件")
            && prompt.contains("站点序号 3 ")
            && !prompt.contains("海运合同"),
        "{prompt}"
    );
    let lookup = sent[25]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "tool")
        .unwrap()["content"]
        .as_str()
        .unwrap();
    let found: Value = serde_json::from_str(lookup).unwrap();
    assert_eq!(found[0]["turn"], 2);
    assert!(found[0]["text"].as_str().unwrap().contains("站点序号 2 "));
    let review: Value =
        serde_json::from_str(sent[26]["messages"][1]["content"].as_str().unwrap()).unwrap();
    let turns = review["prior_turn_numbers"].as_array().unwrap();
    assert_eq!(turns.len(), 8);
    assert_eq!(
        (turns[0].as_u64(), turns[1].as_u64(), turns[7].as_u64()),
        (Some(1), Some(3), Some(12))
    );
    assert!(review["prior_answers"][1]
        .as_str()
        .unwrap()
        .contains("站点序号 3 "));
    assert_eq!(review["recalled_dialogue"][0]["turn"], 2);
    assert_eq!(review["recalled_dialogue"][0]["text"], found[0]["text"]);
    assert!(!review["previous_evidence"].to_string().contains("海运合同"));
    assert_eq!(a.history().unwrap().len(), 13);
}

#[tokio::test]
async fn changing_the_underlying_file_removes_qualified_dialogue_and_search_results() {
    let dir = root();
    let path = dir.path().join("变更.txt");
    let original = "原合同为甲区班线。";
    let body = "此前交付仍需核实履约成本。";
    std::fs::write(&path, original).unwrap();
    let mock = Mock::new(vec![
        Script::text(body),
        Script::text(r#"{"pass":false,"issues":["上期成本口径无法确认"]}"#),
        Script::text("..."),
        Script::calls(
            vec![("history_search", json!({"keyword":"履约成本"}))],
            "检索",
        ),
        Script::text("新合同已更新。"),
        Script::text(APPROVE),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    let file = a.import(&path).unwrap();
    let old = turn(&mut a, "old", &file, "仅分析附件。").await;
    assert_eq!(old.status, Status::Partial);
    assert_eq!(old.text, body);
    std::fs::write(&path, "新合同为乙区班线。").unwrap();
    a.import(&path).unwrap();
    let new = turn(&mut a, "new", &file, "分析新合同。").await;
    assert_eq!(new.status, Status::Completed, "{}", new.reason);
    let sent = mock.requests();
    assert_eq!(sent.len(), 6);
    for r in &sent[3..] {
        let m = r["messages"].to_string();
        assert!(m.contains("新合同为乙区班线"));
        for forbidden in [original, body, "上期成本口径无法确认"] {
            assert!(!m.contains(forbidden), "{forbidden} {m}");
        }
    }
    assert_eq!(a.history().unwrap()[0]["text"], body);
}

#[tokio::test]
async fn textless_pages_are_not_evidence_and_do_not_prevent_using_a_readable_page() {
    for mixed in [false, true] {
        let dir = root();
        let file = "图像.pdf";
        let body = if mixed {
            "第1页没有可提取文字。第2页可查到运价表。"
        } else {
            "第1页没有可提取文字，请提供可读的原件。"
        };
        let mut scripts = vec![Script::text(body)];
        if mixed {
            scripts.push(Script::text(APPROVE));
        }
        let mock = Mock::new(scripts).await;
        let cfg = mock.config(dir.path());
        let status = std::process::Command::new(&cfg.python)
            .arg("-B")
            .arg("-c")
            .arg(
                r#"
import pymupdf,sys
with pymupdf.open() as pdf:
    pdf.new_page()
    if sys.argv[2]=="true": pdf.new_page().insert_text((80,80),"Freight rates")
    pdf.save(sys.argv[1])
"#,
            )
            .arg(dir.path().join(file))
            .arg(mixed.to_string())
            .status()
            .unwrap();
        assert!(status.success());
        let mut a = ResearchAgent::open(cfg).unwrap();
        a.import(dir.path().join(file)).unwrap();
        let q = if mixed {
            "核对第1页和第2页的附件。"
        } else {
            "请分析这份附件。"
        };
        let out = turn(&mut a, "scan", file, q).await;
        assert_eq!(out.text, body);
        assert!(
            out.verification
                .warnings
                .iter()
                .any(|f| f.code == Code::UnreadPage),
            "{out:?}"
        );
        assert!(!out
            .verification
            .content_anchors
            .iter()
            .any(|s| s.ends_with("#1")));
        assert!(mock.requests()[0]["messages"]
            .to_string()
            .contains("未能提取文字"));
        if mixed {
            assert_eq!(out.status, Status::Completed, "{}", out.reason);
            assert!(out
                .verification
                .content_anchors
                .iter()
                .any(|s| s.ends_with("#2")));
            assert!(mock.requests()[1]["messages"]
                .to_string()
                .contains("Freight rates"));
        } else {
            assert_eq!(out.status, Status::Partial);
            assert!(out.verification.verified_facts.is_empty());
            let record = json!(out);
            assert!(pe_agent::qualified_answer(&record)
                .unwrap()
                .1
                .items
                .iter()
                .any(|i| i.detail.contains("未能提取文字")));
        }
        assert!(indexed(dir.path(), file, "test").is_empty());
    }
}

#[tokio::test]
async fn disconnected_format_repair_is_once_and_the_visible_notice_is_accurate() {
    let dir = root();
    let body = "应先取得合同与银行回单。";
    let mock = Mock::new(vec![
        Script::text(body),
        Script::text(r#"{"pass":"true","issues":[]}"#),
        Script::cut(),
    ])
    .await;
    let out = mock
        .agent(dir.path())
        .turn(
            TurnRequest::new("format-cut", "分析回款。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    assert_eq!(mock.requests().len(), 3);
    assert_eq!(out.audit, [AuditVerdict::Unavailable]);
    assert_eq!(
        (
            out.timing.audit_format_calls,
            out.timing.transport_retries,
            out.timing.revision_rounds
        ),
        (1, 0, 0)
    );
    let stored = json!(out);
    let (text, notice) = pe_agent::qualified_answer(&stored).unwrap();
    assert_eq!(text, body);
    assert!(notice.items[0].detail.contains("格式"));
    assert!(!notice.items[0].detail.contains("重试两次"));
}

#[tokio::test]
async fn an_edit_may_correct_details_but_cannot_erase_all_grounded_content() {
    let dir = root();
    let original="甲公司2024年营业收入为100亿元（IS!B2）。仅看这一年的总收入不能推断现金回收，需继续核对实际到账记录和期后退款。";
    let mock = Mock::new(vec![
        Script::calls(vec![range("IS!B2")], "读取"),
        Script::text(original),
        Script::text(REJECT),
        Script::text("暂时无法作答。"),
    ])
    .await;
    let mut a = mock.agent(dir.path());
    a.import(book()).unwrap();
    let out = turn(&mut a, "keep", BOOK, "说明收入和现金回收的关系。").await;
    assert_eq!(out.status, Status::Partial);
    assert_eq!(out.text, original);
    assert!(out.reason.contains("遗漏全部"), "{}", out.reason);
    assert_eq!(out.timing.revision_rounds, 1);
    assert!(pe_agent::qualified_answer(&json!(out)).is_some());
}

#[tokio::test]
async fn unbound_values_remain_internal_after_a_local_edit() {
    let dir = root();
    let mock = Mock::new(vec![
        Script::text("旧说法，预计利润为12万元。"),
        Script::text(r#"{"pass":false,"issues":["“旧说法”缺少依据"]}"#),
        Script::text("根据新假设，利润可能为17万元。"),
        Script::checked("根据新假设"),
    ])
    .await;
    let out = mock
        .agent(dir.path())
        .turn(
            TurnRequest::new("mark", "分析利润可能性。"),
            CancellationToken::new(),
            events().0,
        )
        .await
        .unwrap();
    let stored = json!(out);
    let (_, notice) = pe_agent::qualified_answer(&stored).unwrap();
    assert_eq!(out.status, Status::RevisionChecked);
    assert_eq!(
        notice.checked_edit,
        Some((Status::RevisionChecked, "targeted"))
    );
    assert!(out
        .verification
        .warnings
        .iter()
        .any(|w| w.code == Code::UnsupportedValue && w.claim == "17万元"));
    assert!(notice.items.iter().all(|i| i.quotes.is_empty()));
    assert!(!json!(notice).to_string().contains("17万元"));
    assert!(pe_agent::released_answer(&stored).is_none());
    assert!(!json!(notice).to_string().contains("旧说法"));
}

#[tokio::test]
async fn mixed_revision_reads_a_new_document_page_before_its_own_review() {
    let dir = root();
    let revised = "运费明细见附录.pdf 第13页，须复核结算口径。";
    let mock = Mock::new(vec![
        Script::text("运费已核实。"),
        Script::text(r#"{"pass":false,"issues":["缺少运费出处"]}"#),
        Script::text(revised),
        Script::text(APPROVE),
    ])
    .await;
    let mut cfg = mock.config(dir.path());
    cfg.recheck_workbooks = true;
    cfg.require_chat_review = true;
    let f = dir.path().join("附录.pdf");
    let status = std::process::Command::new(&cfg.python)
        .args([
            "-B",
            "-c",
            r#"
import pymupdf,sys
with pymupdf.open() as pdf:
    for n in range(1,21):
        pdf.new_page().insert_text((64,72),"Freight schedule" if n==13 else "Other details")
    pdf.save(sys.argv[1])
"#,
        ])
        .arg(&f)
        .status()
        .unwrap();
    assert!(status.success());
    let mut agent = ResearchAgent::open(cfg).unwrap();
    agent.import(book()).unwrap();
    agent.import(f).unwrap();
    let mut req = TurnRequest::new("mixed", "对照两份材料，说明运费口径。");
    req.task = Task::Open;
    req.explicit_scope = true;
    req.online = Some(false);
    req.files = vec![BOOK.into(), "附录.pdf".into()];
    let out = agent
        .turn(req, CancellationToken::new(), events().0)
        .await
        .unwrap();
    assert_eq!(out.status, Status::Completed, "{}", out.reason);
    assert_eq!(out.text, revised);
    let requests = mock.requests();
    assert_eq!(requests.len(), 4);
    let saw_page = |i: usize| {
        let p: Value =
            serde_json::from_str(requests[i]["messages"][1]["content"].as_str().unwrap()).unwrap();
        p["evidence"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| {
                v["name"] == "pdf_read"
                    && v["ok"] == true
                    && v["args"]["mode"] == "page"
                    && v["args"]["page"] == 13
                    && v["result"]["text"]
                        .as_str()
                        .unwrap_or("")
                        .contains("Freight schedule")
            })
            .count()
    };
    assert_eq!(saw_page(1), 0);
    assert_eq!(saw_page(3), 1);
    assert!(out
        .verification
        .content_anchors
        .contains("page:附录.pdf#13"));
}
