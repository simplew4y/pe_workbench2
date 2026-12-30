//! Mechanism regressions only. No benchmark answer is compared here.
use pe_verify::{
    evidence::source_cells, verify_draft, Code, FactKind, Material, Receipt, VerifyReport,
    VerifyRequest,
};
use serde_json::{json, Value};
fn evaluate(evidence: Vec<Receipt>, answer: &str) -> VerifyReport {
    let mut req = VerifyRequest {
        question: "原件的对应数值是多少？".into(),
        draft: answer.into(),
        ..Default::default()
    };
    for receipt in &evidence {
        if let Some(f) = receipt.result["file"].as_str() {
            req.materials.insert(
                f.into(),
                Material {
                    version: 1,
                    sha256: format!("{f}-v1"),
                },
            );
        }
    }
    req.evidence = evidence;
    let report = verify_draft(&req);
    let copy = pe_verify::PreparedVerification::new(&req).verify(answer, None, false);
    assert_eq!(json!(report), json!(copy));
    report
}
fn pdf(file: &str, page: u32, body: &str, cells: Vec<Value>) -> Receipt {
    Receipt {
        name: "pdf_read".into(),
        args: json!({"file":file,"page":page,"mode":"page"}),
        ok: true,
        result: json!({"file":file,"version":1,"sha256":format!("{file}-v1"),"page":page,"text":body,"table_cells":cells}),
        ..Default::default()
    }
}
fn cell(label: &str, year: i32, col: u32, value: &str) -> Value {
    json!({"entity":"甲公司","table":"T1","page":6,"row":2,"row_label":label,"metric":label,
        "headers":[format!("{year}年")],"col":col,"bbox":[10,30,80,90],"value":value,
        "unit":"Percent","measure":"Ratio","period":{"Annual":year},"raw_text":format!("{value}%"),"currency":"Unknown"})
}
fn book(name: &str, sheet: &str) -> Receipt {
    let sheet = pe_core::format_sheet(sheet);
    let rows=[("B2",2024,175),("C2",2025,230)].map(|(loc,y,v)|json!({"cell":format!("{sheet}!{loc}"),"column_header":format!("{y}年"),
        "entity":"甲公司","period":{"Annual":y},"metric":"营业收入","unit":"WanYuan","currency":"Cny","value":v.to_string()}));
    Receipt {
        name: "workbook_query".into(),
        ok: true,
        args: json!({"file":name,"mode":"range","address":format!("{sheet}!B2:C3")}),
        result: json!({"file":name,"version":1,"sha256":format!("{name}-v1"),"cells":rows,"verified_range":format!("{sheet}!B2:C3")}),
        ..Default::default()
    }
}
fn blocked(r: &VerifyReport, code: Code) -> bool {
    r.blocking_issues.iter().any(|i| i.code == code)
}
fn abstains(r: &VerifyReport) {
    assert!(!r.can_skip_llm_audit, "{r:?}");
    assert!(
        !r.verified_facts
            .iter()
            .any(|f| f.kind == FactKind::RootFact),
        "{r:?}"
    );
}

#[test]
fn unknown_scalar_never_equals_a_rounded_rate_or_an_amount() {
    let data = pdf(
        "甲.pdf",
        6,
        "财务费用 88.83%",
        vec![cell("财务费用", 2024, 2, "88.83")],
    );
    let other = pdf("规则.pdf", 1, "89 FR 234", vec![]);
    for s in [
        "89 FR 234。",
        "甲公司2024年财务费用89。",
        "甲公司2024年财务费用89亿元。",
        "甲公司2024年财务费用89个百分点。",
        "2024年收入增长88.83%（甲.pdf 第6页）。",
        "财务费用89%（规则.pdf 第1页）。",
    ] {
        let checked = evaluate(vec![data.clone(), other.clone()], s);
        abstains(&checked);
        assert!(checked.matched_anchors.is_empty(), "{s}");
    }
}

#[test]
fn literal_fragment_stays_at_its_exact_page_and_never_becomes_a_fact() {
    let one = pdf("甲.pdf", 6, "2024年营业收入68万元。", vec![]);
    let two = pdf("甲.pdf", 7, "2024年营业收入80万元。", vec![]);
    assert!(source_cells(&one).is_empty());
    let q = evaluate(
        vec![one.clone(), two.clone()],
        "2024年营业收入68万元（甲.pdf 第6页）。",
    );
    abstains(&q);
    let a = &q.matched_anchors[0];
    assert_eq!(a.locator, "p6");
    assert!(a.period.is_none() && a.entity.is_empty() && a.metric.is_empty() && a.origin.is_none());
    let bad = evaluate(vec![one, two], "2024年营业收入68万元（甲.pdf 第7页）。");
    assert!(bad.matched_anchors.is_empty() && blocked(&bad, Code::EvidenceMismatch));
    let text = pdf("年报.pdf", 6, "2024年  2023年\n毛利率  53%  48%", vec![]);
    for year in [2023, 2024] {
        let report = evaluate(vec![text.clone()], &format!("{year}年毛利率53%（第6页）。"));
        abstains(&report);
        assert!(report.matched_anchors.is_empty());
    }
}

#[test]
fn yearly_columns_half_years_change_and_same_number_require_their_own_axes() {
    let now = cell("毛利率", 2024, 2, "53");
    let prev = cell("毛利率", 2023, 3, "48");
    let first = pdf(
        "甲.pdf",
        6,
        "2024年 2023年 毛利率 53% 48%",
        vec![now.clone(), prev],
    );
    let mut other = cell("毛利率", 2023, 2, "53");
    other["entity"] = json!("乙公司");
    let second = pdf("乙.pdf", 6, "2023年 毛利率 53%", vec![other]);
    for (year, value) in [(2024, 53), (2023, 48)] {
        let r = evaluate(
            vec![first.clone(), second.clone()],
            &format!("甲公司{year}年毛利率为{value}%（甲.pdf 第6页）。"),
        );
        assert_eq!(r.verified_facts.len(), 1, "{r:?}");
        let fact = &r.verified_facts[0];
        assert_eq!(fact.file, "甲.pdf");
        assert_eq!(fact.period, Some(pe_core::Period::Annual(year)));
        assert_eq!(fact.sha256, "甲.pdf-v1");
    }
    for s in [
        "甲公司2023年毛利率53%（甲.pdf 第6页）。",
        "乙公司2024年毛利率53%（甲.pdf 第6页）。",
        "甲公司2024年净利率53%（甲.pdf 第6页）。",
        "甲公司截至2024年6月30日毛利率53%（甲.pdf 第6页）。",
        "甲公司2024年2月毛利率53%（甲.pdf 第6页）。",
        "甲公司毛利率53%（甲.pdf 第6页）。",
        "甲公司2024年毛利率同比增长53%（第6页）。",
    ] {
        abstains(&evaluate(vec![first.clone(), second.clone()], s));
    }
    let mut half = now.clone();
    half["headers"] = json!(["2024年上半年"]);
    half["period"] = json!({"Half":[2024,1]});
    let page = pdf("半年报.pdf", 6, "2024年上半年 毛利率53%", vec![half]);
    abstains(&evaluate(
        vec![page.clone()],
        "甲公司2024年毛利率53%（第6页）。",
    ));
    assert_eq!(
        evaluate(vec![page], "甲公司2024年上半年毛利率53%（第6页）。")
            .verified_facts
            .len(),
        1
    );
    let mut yoy = cell("营业收入", 2024, 4, "7.09");
    yoy["headers"] = json!(["2024年", "2023年", "同比增减"]);
    yoy["measure"] = json!("YoY");
    let data = pdf(
        "报告.pdf",
        6,
        "2024年 2023年 同比增减 营业收入 107.09 100 7.09%",
        vec![yoy],
    );
    let r = evaluate(
        vec![data.clone()],
        "甲公司2024年营业收入同比增长7.09%（第6页）。",
    );
    assert_eq!(r.verified_facts.len(), 1, "{r:?}");
    for s in [
        "甲公司2023年营业收入同比增长7.09%（第6页）。",
        "甲公司2024年营业收入为7.09%（第6页）。",
        "甲公司2024年营业收入同比下降7.09%（第6页）。",
    ] {
        abstains(&evaluate(vec![data.clone()], s));
    }
    let mut duplicate = now.clone();
    duplicate["row"] = json!(5);
    let same = pdf("同页.pdf", 6, "毛利率 53% 毛利率 53%", vec![now, duplicate]);
    abstains(&evaluate(vec![same], "甲公司2024年毛利率为53%（第6页）。"));
}

#[test]
fn table_conversion_rounds_only_after_binding_and_incompatible_values_fail() {
    let mut amount = cell("营业收入", 2024, 2, "194073");
    amount["raw_text"] = json!("194,073");
    amount["measure"] = json!("Amount");
    amount["unit"] = json!("BaiWanYuan");
    amount["currency"] = json!("Cny");
    let page = pdf(
        "甲.pdf",
        6,
        "单位 人民币百万元 营业收入 194,073",
        vec![amount],
    );
    for s in ["1,941亿元", "1940.73亿元", "194,073百万元"] {
        let r = evaluate(
            vec![page.clone()],
            &format!("甲公司2024年营业收入{s}（第6页）。"),
        );
        assert_eq!(r.verified_facts.len(), 1, "{r:?}");
        assert!(r.blocking_issues.is_empty());
    }
    for s in [
        "1,941万元",
        "1941",
        "1,941%",
        "1941个百分点",
        "美元1941亿元",
    ] {
        abstains(&evaluate(
            vec![page.clone()],
            &format!("甲公司2024年营业收入{s}（第6页）。"),
        ));
    }
    let mut stale = page.clone();
    stale.result["version"] = json!(2);
    let r = evaluate(vec![stale], "甲.pdf 第6页，甲公司2024年营业收入1941亿元。");
    abstains(&r);
    assert!(blocked(&r, Code::StaleVersion));
    for (field, incorrect) in [
        ("page", json!(7)),
        ("row", json!(0)),
        ("period", json!({"Annual":2023})),
        ("raw_text", json!("194,072")),
        ("bbox", json!([1, 2, 0, 1])),
        ("headers", json!([])),
    ] {
        let mut corrupt = page.clone();
        corrupt.result["table_cells"][0][field] = incorrect;
        assert!(source_cells(&corrupt).is_empty(), "{field}");
    }
}

#[test]
fn only_direct_numeric_comparisons_are_rejected() {
    for claim in [
        "1,941亿元(+68%)，高于非IFRS 2,227亿元(+41%)。",
        "1,941 亿高于 2,227 亿",
        "0.57亿元＜2100万元。",
        "-8% 大于 -5%。",
        "人民币3万元高于人民币4万元。",
        "4.5个百分点小于1.5个百分点。",
    ] {
        let r = evaluate(vec![], claim);
        assert!(blocked(&r, Code::ArithmeticMismatch), "{claim}");
    }
    for claim in [
        "7亿元低于8亿元。",
        "3万元高于5万元？",
        "人民币3万元高于美元4万元。",
        "假如3万元>6万元，需要重算。",
        "“20%高于30%”是错的。",
        "1亿元不高于2亿元。",
        "3亿元低于5%。",
        "目标为3%，高于5%才启动。",
        "2个百分点>5%。",
        "4亿元高于5亿元的说法有误。",
        "0.57亿元＞2100万元。",
    ] {
        assert!(
            !blocked(&evaluate(vec![], claim), Code::ArithmeticMismatch),
            "{claim}"
        );
    }
}

#[test]
fn missing_reference_keeps_the_actual_multiword_sheet_for_scoped_reread() {
    let input = book("test.xlsx", "Ops & Cash Flow");
    for claim in ["Ops & Cash Flow!F8", "Ops & Cash Flow!F8:G9"] {
        let report = evaluate(vec![input.clone()], &format!("见 {claim}。"));
        let issue = report
            .blocking_issues
            .iter()
            .find(|x| x.code == Code::UnknownCell)
            .unwrap();
        assert_eq!(issue.claim, claim);
        assert!(report.content_anchors.is_empty());
    }
    let joined = evaluate(vec![book("test.xlsx", "运营表")], "见运营表!B7。");
    assert!(joined
        .blocking_issues
        .iter()
        .any(|i| i.code == Code::UnknownCell && i.claim == "运营表!B7"));
    let mut overview = input;
    overview.args = json!({"file":"test.xlsx","mode":"overview"});
    overview.result = json!({"file":"test.xlsx","version":1,"sha256":"test.xlsx-v1","sheets":[{"sheet":"Ops & Cash Flow"}]});
    let report = evaluate(vec![overview], "核实 Ops & Cash Flow!B2。");
    assert!(report
        .blocking_issues
        .iter()
        .any(|i| i.code == Code::UnknownCell && i.claim == "Ops & Cash Flow!B2"));
    assert!(report.content_anchors.is_empty());
}

#[test]
fn quoted_sheet_after_formula_operator_still_requires_a_unique_read_cell() {
    let input = book("计划.xlsx", "成本");
    for op in ["-", "+", "*", "/", "^", "−", "－"] {
        let draft = format!("原公式为 `D8-E7{op}'成本'!B2`。");
        let report = evaluate(vec![input.clone()], &draft);
        assert!(report.blocking_issues.is_empty(), "{draft} {report:?}");
        assert!(report.content_anchors.contains("cell:计划.xlsx#成本!B2"));
    }
    for draft in [
        "D8-E7-'成本'!D9",
        "D8-E7-'其他成本'!B2",
        "D8-E7-'[其他.xlsx]成本'!B2",
        "其他-成本!B2",
        "其他-计划.xlsx成本!B2",
    ] {
        let report = evaluate(vec![input.clone()], draft);
        assert!(blocked(&report, Code::UnknownCell), "{draft} {report:?}");
        assert!(report.content_anchors.is_empty());
    }
    let pair = vec![input, book("实际.xlsx", "成本")];
    let ambiguous = evaluate(pair, "D8-E7-'成本'!B2");
    assert!(blocked(&ambiguous, Code::UnknownCell));

    let special = book("预算.xlsx", "O'Brien Q-1");
    let report = evaluate(vec![special], "公式为 `=SUM(D8:E9)-'O''Brien Q-1'!$C$2`。");
    assert!(report.blocking_issues.is_empty(), "{report:?}");
    assert!(report
        .content_anchors
        .contains("cell:预算.xlsx#'O''Brien Q-1'!C2"));
}

#[test]
fn workbook_registry_handles_quoting_tight_names_sparse_ranges_and_collisions() {
    let file = "蓝莓两年数据.xlsx";
    let input = book(file, "数据表");
    for s in [
        "按蓝莓两年数据.xlsx数据表!B2:C2。",
        "按《蓝莓两年数据.xlsx》数据表!$B$2。",
        "[蓝莓两年数据.xlsx]数据表!B2。",
        "蓝莓两年数据.xlsx 数据表!B2–C3。",
        "见数据表!B2。",
    ] {
        let r = evaluate(vec![input.clone()], s);
        assert!(r.blocking_issues.is_empty(), "{s} {r:?}");
        assert!(r
            .content_anchors
            .contains("cell:蓝莓两年数据.xlsx#数据表!B2"));
    }
    let other = book("青檬.xlsx", "数据表");
    let pair = vec![input.clone(), other.clone()];
    for s in [
        "[蓝莓两年数据.xlsx]数据表!B2。",
        "按青檬.xlsx数据表!B2:C2。",
    ] {
        assert!(evaluate(pair.clone(), s).blocking_issues.is_empty(), "{s}");
    }
    for s in [
        "数据表!B2。",
        "[缺失.xlsx]数据表!B2。",
        "[青檬.xlsx]缺失表!B2。",
        "青檬.xlsx数据表!D9。",
        "青檬.xlsx数据表!B3。",
        "假的青檬.xlsx数据表!B2。",
    ] {
        assert!(
            blocked(&evaluate(pair.clone(), s), Code::UnknownCell),
            "{s}"
        );
    }
    let special = book("月报 甲.xlsx", "O'Brien 分表-1");
    for s in [
        "'[月报 甲.xlsx]O''Brien 分表-1'!$C$2。",
        "《月报 甲.xlsx》'O''Brien 分表-1'!B2:C2。",
    ] {
        let r = evaluate(vec![special.clone()], s);
        assert!(r.blocking_issues.is_empty(), "{s} {r:?}");
    }
    let mut stale = input.clone();
    stale.result["sha256"] = json!("old");
    let r = evaluate(vec![stale], "按蓝莓两年数据.xlsx数据表!B2。");
    assert!(blocked(&r, Code::UnknownCell) && blocked(&r, Code::StaleVersion));
    let mismatch = evaluate(vec![input], "数据表!B2=230万元。");
    assert!(blocked(&mismatch, Code::EvidenceMismatch));
}

#[test]
fn scan_does_not_block_other_sources_or_prove_non_disclosure() {
    let mut scan = pdf("扫描.pdf", 3, "", vec![]);
    scan.result["text_unavailable"] = json!(true);
    let q = evaluate(vec![scan], "扫描.pdf 第3页无可读文字。");
    assert!(q.blocking_issues.is_empty());
    assert!(q
        .warnings
        .iter()
        .any(|f| f.correction.contains("未能提取文字")));
    assert!(q.verified_facts.is_empty() && q.content_anchors.is_empty());
}

#[test]
fn anchors_are_repeatable_by_location_not_by_approximate_value_or_synonym() {
    let text = "出现反例。\n海外新客续约率为28.5%，国内新客续约率为28.5%。";
    let raw = pdf("运营.pdf", 6, text, vec![]);
    let single = evaluate(vec![raw.clone()], "国内新客续约率28.5%（运营.pdf 第6页）。");
    assert_eq!(single.matched_anchors.len(), 1, "{single:?}");
    let proof = single.matched_anchors[0].passage.as_ref().unwrap();
    assert_eq!(proof.context, "国内新客续约率为28.5%");
    assert_eq!(proof.raw_text, "28.5%");
    assert_eq!(
        text.chars()
            .skip(proof.offset)
            .take(proof.raw_text.chars().count())
            .collect::<String>(),
        proof.raw_text
    );
    assert_eq!(
        evaluate(
            vec![raw.clone(), raw.clone()],
            "国内新客续约率28.5%（运营.pdf 第6页）。"
        )
        .matched_anchors
        .len(),
        1
    );
    for claim in [
        "新客续约率28.5%",
        "国内新客续约率28.5个百分点",
        "国内新客续约率28.5",
        "2023年国内新客续约率28.5%",
    ] {
        let report = evaluate(vec![raw.clone()], &format!("{claim}（运营.pdf 第6页）。"));
        assert!(report.matched_anchors.is_empty());
    }
    let duplicate = pdf("而立.pdf", 6, "毛利率55%。\n毛利率55%。", vec![]);
    let r = evaluate(vec![duplicate], "毛利率55%（而立.pdf 第6页）。");
    assert!(r.matched_anchors.is_empty());
    assert!(r.warnings.iter().any(|w| w.code == Code::UnsupportedValue));
}

#[test]
fn relative_headers_dates_and_growth_pairs_cannot_switch_years() {
    let mut relative = cell("续约率", 2024, 3, "5");
    relative["headers"] = json!(["本报告期", "上年同期", "同比增减"]);
    relative["measure"] = json!("YoY");
    relative["report_period"] = json!({"Half":[2024,1]});
    relative["period"] = json!({"Half":[2024,1]});
    let cells = |v| source_cells(&pdf("示例.pdf", 6, "本报告期 上年同期 同比增减", vec![v]));
    assert_eq!(cells(relative.clone()).len(), 1);
    for (key, bad) in [
        ("report_period", Value::Null),
        ("period", json!({"Annual":2024})),
        ("period", json!({"Half":[2023,1]})),
        ("headers", json!(["2024年上半年", "2024年上半年", "YoY"])),
        ("headers", json!(["2024年上半年", "2023年", "YoY"])),
        ("headers", json!(["2024年上半年", "2023年上半年", "备注"])),
    ] {
        let mut wrong = relative.clone();
        wrong[key] = bad;
        assert!(cells(wrong).is_empty(), "{key}");
    }
    let mut end = cell("占比", 2024, 2, "50");
    end["headers"] = json!(["2024 年 6 月 9 日"]);
    end["period"] = json!({"Date":"2024-06-09"});
    assert_eq!(cells(end.clone()).len(), 1);
    end["period"] = json!({"Date":"2024-09-06"});
    assert!(cells(end).is_empty());
}

#[test]
fn low_risk_shortcut_requires_the_requested_subject_period_and_metric() {
    let material = book("原件.xlsx", "简表");
    let request = VerifyRequest {
        question: "甲公司2024年营业收入是多少？".into(),
        draft: "甲公司2024年营业收入175万元（简表!B2）。".into(),
        evidence: vec![material],
        materials: [(
            "原件.xlsx".to_owned(),
            Material {
                version: 1,
                sha256: "原件.xlsx-v1".into(),
            },
        )]
        .into(),
        ..Default::default()
    };
    let clean = verify_draft(&request);
    assert!(clean.can_skip_llm_audit, "{clean:?}");
    for q in [
        "甲公司2025年营业收入是多少？",
        "甲公司2024年销售成本是多少？",
        "甲公司2024年营业收入和销售成本是多少？",
        "甲公司2024年营业收入是多少？利润呢？",
        "2024年海外营业收入是多少？",
        "2024年营业收入净额是多少？",
        "甲公司2024年营业收入和上年相比是否更好？",
        "远东贸易公司2024年营业收入是多少？",
        "甲公司2024年营业收入换成美元是多少？",
        "甲公司2024年营业收入同比多少？",
    ] {
        let r = verify_draft(&VerifyRequest {
            question: q.into(),
            ..request.clone()
        });
        assert!(!r.can_skip_llm_audit, "{q}");
    }
    for s in [
        "远东贸易公司2024年营业收入175万元（简表!B2）。",
        "甲公司2024年其他营业收入175万元（简表!B2）。",
        "甲公司2024年利息收入175万元（简表!B2）。",
    ] {
        let r = verify_draft(&VerifyRequest {
            draft: s.into(),
            ..request.clone()
        });
        abstains(&r);
    }
    let decline = VerifyRequest {
        question: "甲公司2025年营业收入同比增长多少？".into(),
        draft: "甲公司2025年营业收入同比下降31.43%。".into(),
        ..request
    };
    let r = verify_draft(&decline);
    assert!(!r.can_skip_llm_audit);
    assert!(r.verified_facts.is_empty(), "{r:?}");
}

#[test]
fn forecast_or_assumption_and_cached_results_are_not_disclosed_cells() {
    let mut material = book("经营.xlsx", "简表");
    let original = material.result["cells"][0].clone();
    for (key, item) in [
        ("column_header", json!("2024E")),
        ("basis_type", json!("Assumption")),
        ("basis_type", json!("Forecast")),
        ("column_header", Value::Null),
        ("row_label", json!("其他营业收入")),
        ("unit", json!("Unknown")),
        ("formula", json!("=C2/2")),
    ] {
        let mut v = original.clone();
        v[key] = item;
        material.result["cells"] = json!([v]);
        assert!(source_cells(&material).is_empty(), "{key}");
    }
}

#[test]
fn failed_layout_does_not_erase_the_read_page_and_a_printed_url_is_only_a_lead() {
    let mut source = pdf("海报.pdf", 4, "公开价格100元。", vec![]);
    source.args["mode"] = json!("tables");
    source.result["layout_error"] = json!("ValueError");
    let address = "https://example.org/appendix";
    source.result["links"] = json!([address]);
    let answer = format!("公开价格100元，见海报.pdf 第4页。原件另列[附录]({address})。");
    let a = evaluate(vec![source.clone()], &answer);
    assert!(a.blocking_issues.is_empty(), "{a:?}");
    assert_eq!(a.matched_anchors.len(), 1);
    assert!(!a.content_anchors.contains(&format!("url:{address}")));
    assert!(a
        .content_anchors
        .contains(&format!("printed-link:{address}")));
    let mut opened = Receipt {
        name: "deepseek_fetch".into(),
        ok: true,
        args: json!({"url":address}),
        result: json!({"kind":"web_document","text":"附录原文","url":address}),
        ..Default::default()
    };
    let b = evaluate(vec![source, opened.clone()], &answer);
    assert!(b.content_anchors.contains(&format!("url:{address}")));
    assert!(!b.warnings.iter().any(|w| w.code == Code::UnverifiedUrl));
    opened.args["url"] = json!("https://example.org/different");
    assert!(blocked(
        &evaluate(vec![opened], &format!("阅读[原页]({address})。")),
        Code::UnverifiedUrl
    ));
}

#[test]
fn a_count_requires_its_own_noun_even_at_the_correct_location() {
    let p = pdf("记录.pdf", 3, "最终登记12人。", vec![]);
    let a = evaluate(vec![p.clone()], "最终登记12人（第3页）。");
    assert_eq!(a.matched_anchors.len(), 1);
    let b = evaluate(vec![p], "最终登记12件（第3页）。");
    assert!(b.matched_anchors.is_empty());
    let u = verify_draft(&VerifyRequest {
        question: "登记12人。".into(),
        draft: "登记12天。".into(),
        ..Default::default()
    });
    assert!(u.verified_facts.is_empty());
}

#[test]
fn a_shared_prefix_or_the_closest_of_two_sources_is_not_a_unique_label() {
    let f = pdf(
        "资料.pdf",
        6,
        "管理费 48%",
        vec![cell("管理费", 2024, 2, "48")],
    );
    let r = evaluate(vec![f], "甲公司2024年管理费用率48%（资料.pdf第6页）。");
    abstains(&r);
    let left = pdf("旧册.pdf", 6, "实际续约率为48%。", vec![]);
    let right = pdf("新册.pdf", 6, "实际续约率为51%。", vec![]);
    for answer in [
        "实际续约率为48%（旧册.pdf第6页、新册.pdf第6页）。",
        "实际续约率为51%（新册.pdf第6页，旧册.pdf第6页）。",
    ] {
        let r = evaluate(vec![left.clone(), right.clone()], answer);
        assert!(
            r.matched_anchors.is_empty() && !r.can_skip_llm_audit,
            "{r:?}"
        );
    }
    let b = book("工作簿.xlsx", "表");
    let r = evaluate(vec![b], "净利润 表!B2=175万元。");
    abstains(&r);
}

#[test]
fn worksheet_coordinates_are_not_implicit_file_versions() {
    let receipts = vec![book("数据.xlsx", "明细")];
    for claim in [
        "源单元格（V8）尚需查证。",
        "在 V27 单元格查看。",
        "试算（V22+W22）后复核。",
        "引用 V12:V18 的区间。",
        "读取明细! V5 后核实。",
    ] {
        let report = evaluate(receipts.clone(), claim);
        assert!(!blocked(&report, Code::StaleVersion), "{claim}");
    }
    for claim in [
        "数据.xlsx（V8）已更新。",
        "数据.xlsx V2 单元格已更新。",
        "文件版本 8，见明细!B2。",
        "使用 V2 文件。",
    ] {
        assert!(
            blocked(&evaluate(receipts.clone(), claim), Code::StaleVersion),
            "{claim}"
        );
    }
    let other = vec![pdf("文件.pdf", 2, "正文", vec![])];
    assert!(blocked(
        &evaluate(other, "文件.pdf（V8）第2页。"),
        Code::StaleVersion
    ));
}

#[test]
fn grouped_financial_figures_after_citations_do_not_trigger_page_recovery() {
    let data = vec![pdf("记录.pdf", 8, "销售数量", vec![])];
    for body in [
        "单位为千元，记录.pdf 第8页，128,456。",
        "记录.pdf p.8, 1,200,600（万元）。",
        "记录.pdf 第8页,314,600.25。",
    ] {
        let report = evaluate(data.clone(), body);
        assert!(
            report.missing_pages.is_empty(),
            "{body}: {:?}",
            report.missing_pages
        );
        assert!(!blocked(&report, Code::UnreadPage));
        assert!(report.content_anchors.contains("page:记录.pdf#8"));
    }
    for body in [
        "记录.pdf 第8页、101、102。",
        "记录.pdf p.8,101,102。",
        "记录.pdf p.8, 101,102。",
        "记录.pdf 第8页，101,102页。",
        "记录.pdf 物理页8，p.101,p.102。",
    ] {
        let report = evaluate(data.clone(), body);
        assert_eq!(
            report.missing_pages,
            [("记录.pdf".to_owned(), 101), ("记录.pdf".to_owned(), 102)].into(),
            "{body}"
        );
    }
}

#[test]
fn trailing_dates_and_quantities_are_not_extra_page_reads() {
    let data = vec![pdf("公告.pdf", 6, "经营情况", vec![])];
    for claim in [
        "公告.pdf 物理页 6，2019 年情况见附录。",
        "公告.pdf 第6页，13 万元为不含税金额。",
        "据公告.pdf 2018年中报。见第6页。",
        "公告.PDF 855 万元为未税金额。来源第6页。",
        "公告.pdf p.6, 1,400 元为不含税金额。",
        "公告.pdf 第6页，40 % 为估算。",
    ] {
        let report = evaluate(data.clone(), claim);
        assert!(
            report.missing_pages.is_empty(),
            "{claim}: {:?}",
            report.missing_pages
        );
        assert!(!blocked(&report, Code::UnreadPage));
        assert!(report.content_anchors.contains("page:公告.pdf#6"));
    }
    let amount = evaluate(data.clone(), "公告.pdf 第6页，13 万元为不含税金额。");
    assert!(amount
        .warnings
        .iter()
        .any(|f| f.code == Code::UnsupportedValue && f.claim.contains("13")));
    for claim in [
        "公告.pdf 第6页、7，2019 年情况。",
        "公告.pdf p.6, p.7。",
        "公告.pdf 第6页，7页。",
        "公告.pdf 7页。",
        "公告.pdf 7。",
        "公告.pdf p.7 年收入。",
    ] {
        let report = evaluate(data.clone(), claim);
        assert_eq!(
            report.missing_pages,
            [("公告.pdf".to_owned(), 7)].into(),
            "{claim}"
        );
        assert!(blocked(&report, Code::UnreadPage));
    }
}

#[test]
fn locations_are_not_unbound_values_but_still_require_real_reads() {
    let url = "https://example.org/finalpage/2022-12-03/112233445566.PDF?print=89452";
    let data: Vec<_> = (3..=7)
        .map(|page| pdf("原件.pdf", page, "正文", vec![]))
        .collect();
    let a=evaluate(data.clone(), &format!("公告 {url} ，签于2024-02-29，另见2023/10/31。原件.pdf 物理页3、4、5–7，余额112233445566元，变化-3%。"));
    let warnings = a
        .warnings
        .iter()
        .filter(|w| w.code == Code::UnsupportedValue)
        .map(|w| w.claim.as_str())
        .collect::<Vec<_>>();
    assert_eq!(warnings, vec!["112233445566元", "-3%"]);
    assert!(blocked(&a, Code::UnverifiedUrl));
    assert_eq!(a.content_anchors.len(), 5, "{a:?}");
    let page = evaluate(data.clone(), "原件.pdf pp.3–4，见第5页。");
    assert_eq!(page.content_anchors.len(), 3, "{page:?}");
    assert!(page.warnings.is_empty());
    let bad = evaluate(data, "原件.pdf 物理页3、7–8。");
    assert!(blocked(&bad, Code::UnreadPage));
    assert!(bad.missing_pages.contains(&("原件.pdf".into(), 8)));
    let invalid = evaluate(vec![], "数值2023-02-29，余额89 FR 234。");
    assert!(invalid.warnings.iter().any(|w| w.claim == "2023"));
    assert!(invalid.warnings.iter().any(|w| w.claim == "89"));
}

#[test]
fn paraphrase_only_finds_an_exact_occurrence_in_the_named_source() {
    let raw = "2024年非國際財務報告準則本公司權益持有人應佔盈利為18,754百萬元。";
    let a = pdf("甲.pdf", 7, raw, vec![]);
    let b = pdf("乙.pdf", 7, "2024年海外部门盈利为16,754百万元。", vec![]);
    let body = "要点：2024年非IFRS归母盈利18,754百万元（甲.pdf 第7页）。";
    let ok = evaluate(vec![a.clone(), b.clone()], body);
    assert_eq!(ok.matched_anchors.len(), 1, "{ok:?}");
    let f = &ok.matched_anchors[0];
    assert!(f.metric.is_empty() && f.entity.is_empty() && f.period.is_none());
    assert_eq!((&f.file[..], &f.locator[..]), ("甲.pdf", "p7"));
    assert_eq!(f.passage.as_ref().unwrap().raw_text, "18,754百萬元");
    abstains(&ok);
    for (old, new) in [
        ("2024", "2023"),
        ("甲.pdf", "乙.pdf"),
        ("第7页", "第8页"),
        ("18,754", "18,755"),
        ("百万元", "万元"),
        ("非IFRS归母盈利", "财务费用"),
    ] {
        let bad = evaluate(vec![a.clone(), b.clone()], &body.replace(old, new));
        assert!(bad.matched_anchors.is_empty(), "{old} {bad:?}");
        abstains(&bad)
    }
}

#[test]
fn text_table_quotes_carry_the_explicit_scale_only_on_the_same_row_and_page() {
    let raw="截至二零二三年十二月三十一日止年度\n（人民幣百萬元，另有指明者除外）\n稅前盈利  104,566   15,005   (1,383)   118,188\n稅後盈利   73,196   10,503    (968)    82,731";
    let a = pdf("年册.pdf", 12, raw, vec![]);
    let other = pdf(
        "年册.pdf",
        13,
        "（人民幣百萬元）\n稅前盈利  104,566   15,005",
        vec![],
    );
    let body="摘要：2023年税前盈利118,188百万元，调整前104,566；两项调整为15,005和-1,383（年册.pdf 第12页）。";
    let ok = evaluate(vec![a.clone(), other.clone()], body);
    let quoted: Vec<_> = ok
        .matched_anchors
        .iter()
        .map(|f| {
            let p = f.passage.as_ref().unwrap();
            assert_eq!(
                raw.chars()
                    .skip(p.offset)
                    .take(p.raw_text.chars().count())
                    .collect::<String>(),
                p.raw_text
            );
            assert!(f.origin.is_none() && f.period.is_none() && f.metric.is_empty());
            assert_eq!(f.kind, FactKind::SourceAnchor);
            assert_eq!(f.locator, "p12");
            p.raw_text.as_str()
        })
        .collect();
    assert_eq!(quoted, vec!["118,188", "104,566", "15,005", "(1,383)"]);
    abstains(&ok);
    assert!(source_cells(&a).is_empty());
    for (old, new) in [
        ("2023", "2024"),
        ("第12页", "第13页"),
        ("百万元", "万元"),
        ("百万元", ""),
        ("税前盈利", "美元税前盈利"),
        ("118,188", "118,189"),
        ("第12页", "第12、13页"),
    ] {
        let bad = evaluate(vec![a.clone(), other.clone()], &body.replace(old, new));
        assert!(bad.matched_anchors.is_empty(), "{old} {bad:?}");
        abstains(&bad);
    }
    for (old, new) in [
        ("15,005", "10,503"),
        ("-1,383", "1,383"),
        ("15,005", "15,005%"),
    ] {
        let bad = evaluate(vec![a.clone()], &body.replace(old, new));
        assert!(
            bad.matched_anchors
                .iter()
                .all(|f| !f.passage.as_ref().unwrap().raw_text.contains(new)),
            "{bad:?}"
        );
    }
    let duplicate = pdf(
        "年册.pdf",
        12,
        &format!("{raw}\n其他盈利  80,123  118,188"),
        vec![],
    );
    let ambiguous = evaluate(
        vec![duplicate],
        "税前盈利118,188百万元（年册.pdf 第12页）。",
    );
    assert!(ambiguous.matched_anchors.is_empty());
}

#[test]
fn typed_amount_uses_an_explicit_unique_period_and_scoped_label_before_conversion() {
    let data = |label: &str, year: i32, col: u32, amount: &str| {
        let mut c = cell(label, year, col, amount);
        c["unit"] = json!("Yuan");
        c["measure"] = json!("Amount");
        c["raw_text"] = json!(amount);
        c
    };
    let title = "经营活动产生的现金流量净额";
    let a = pdf(
        "原表.pdf",
        6,
        "2023年 2022年",
        vec![
            data(title, 2023, 2, "8123410000"),
            data(title, 2022, 3, "7300320000"),
        ],
    );
    for body in [
        "甲公司2023年经营现金流净额81.23亿元（原表.pdf 第6页）。",
        "甲公司2023年，经营活动产生的现金流量净额81.23亿元（原表.pdf 第6页）。",
    ] {
        let ok = evaluate(vec![a.clone()], body);
        assert_eq!(ok.verified_facts.len(), 1, "{ok:?}");
        let f = &ok.verified_facts[0];
        assert_eq!(f.kind, FactKind::RootFact);
        assert_eq!(f.metric, title);
        assert_eq!(f.locator, "p6#T1:R2C2");
        assert_eq!(f.period, Some(pe_core::Period::Annual(2023)));
        assert_eq!(f.value.to_string(), "8123410000");
    }
    for bad in [
        "2022年经营现金流净额81.23亿元",
        "2023年经营现金流净额81.23万元",
        "2023年经营现金流净额81.23",
        "经营现金流净额81.23亿元",
        "2023年经营现金流净额同比增长81.23%",
        "2023年投资现金流净额81.23亿元",
        "2023年经营现金流净额81.24亿元",
        "2023年经营现金流净额81.23亿美元",
    ] {
        abstains(&evaluate(
            vec![a.clone()],
            &format!("甲公司{bad}（原表.pdf 第6页）。"),
        ));
    }
}

#[test]
fn period_numbers_and_the_company_in_a_row_label_are_not_extra_claims() {
    let mut c = cell("归属于上市公司股东的净利润", 2022, 2, "975");
    c["unit"] = json!("QianYuan");
    c["measure"] = json!("Amount");
    c["raw_text"] = json!("975");
    c["period"] = json!({"Quarter":[2022,3]});
    c["headers"] = json!(["2022年第三季度"]);
    let a = pdf("甲.pdf", 6, "2022年第三季度", vec![c]);
    let draft = "甲公司2022年Q3归属于上市公司股东的净利润975千元（甲.pdf第6页）。";
    let ok = evaluate(vec![a.clone()], draft);
    assert_eq!(ok.verified_facts.len(), 1);
    assert!(ok.warnings.is_empty());
    for wrong in [
        draft.replace("甲公司", "乙公司"),
        draft.replace("Q3", "H1"),
        draft.replace("Q3", "Q4"),
    ] {
        abstains(&evaluate(vec![a.clone()], &wrong));
    }
}

#[test]
fn an_enumeration_does_not_transfer_the_first_metric_to_the_next_amount() {
    let a = pdf(
        "甲.pdf",
        6,
        "2024年续约率28%",
        vec![cell("续约率", 2024, 2, "28")],
    );
    let r = evaluate(
        vec![a],
        "甲公司2024年续约率为28%、退货率为3%（甲.pdf 第6页）。",
    );
    assert!(r.blocking_issues.is_empty(), "{r:?}");
    assert_eq!(r.verified_facts.len(), 1);
    assert!(r
        .warnings
        .iter()
        .any(|w| w.code == Code::UnsupportedValue && w.claim == "3%"));
}

#[test]
fn a_range_with_one_shared_unit_requires_two_distinct_values_on_one_read_row() {
    let raw="截至二零二三年十二月三十一日止年度\n（人民幣百萬元）\n本期税后净额  51,291  2,467  (1,000)  52,758\n其他项目  50,381  7,887";
    let a = pdf("示例.pdf", 7, raw, vec![]);
    let b = pdf(
        "示例.pdf",
        8,
        "单位：百万元\n其他项目  99,017  8,922",
        vec![],
    );
    let draft = "2023年税后净额由51,291增至52,758百万元，其中调节2,467（示例.pdf 第7、8页）。";
    let ok = evaluate(vec![a.clone(), b.clone()], draft);
    let quotes: Vec<_> = ok
        .matched_anchors
        .iter()
        .map(|f| {
            assert_eq!(f.kind, FactKind::SourceAnchor);
            assert_eq!(f.locator, "p7");
            assert!(f.period.is_none() && f.metric.is_empty() && f.origin.is_none());
            f.passage.as_ref().unwrap().raw_text.as_str()
        })
        .collect();
    assert_eq!(quotes, ["51,291", "52,758", "2,467"], "{ok:?}");
    abstains(&ok);
    for (old, new) in [
        ("百万元", "万元"),
        ("百万元", ""),
        ("2023年", "2024年"),
        ("51,291", "50,381"),
        ("51,291", "99,017"),
        ("52,758", "99,017"),
        ("51,291", "52,758"),
        ("51,291", "51,291%"),
        ("第7、8页", "第7、9页"),
        ("增至", "元增至"),
        ("净额", "总额"),
        ("51,291", "51,290"),
    ] {
        let bad = evaluate(vec![a.clone(), b.clone()], &draft.replace(old, new));
        assert!(bad.matched_anchors.is_empty(), "{old} {new} {bad:?}");
        abstains(&bad);
    }
    let other = pdf("示例.pdf", 8, raw, vec![]);
    let collision = evaluate(vec![a.clone(), other], draft);
    assert!(collision.matched_anchors.is_empty());
    let repeated = pdf(
        "示例.pdf",
        7,
        &raw.replace("52,758", "52,758 52,758"),
        vec![],
    );
    assert!(evaluate(vec![repeated, b.clone()], draft)
        .matched_anchors
        .is_empty());
    let unmatched = evaluate(
        vec![a.clone(), b.clone()],
        &draft.replace("第7、8页", "第8页"),
    );
    assert!(unmatched.matched_anchors.is_empty());
    let second = evaluate(vec![a, b], &draft.replace("2,467", "8,922"));
    assert!(!second
        .matched_anchors
        .iter()
        .any(|f| f.value.to_string() == "8922"));
}

#[test]
fn a_filing_link_can_point_to_an_already_read_byte_identical_local_page_range() {
    let file = "披露文件.pdf";
    let url = "https://example.org/a.pdf";
    let sha = "a".repeat(64);
    let body = format!("出处：物理页4–5，{url}");
    let mut local = vec![
        pdf(file, 4, "已读第四页", vec![]),
        pdf(file, 5, "已读第五页", vec![]),
    ];
    for r in &mut local {
        r.result["sha256"] = json!(sha);
    }
    let web = Receipt {
        name: "web_fetch".into(),
        ok: true,
        args: json!({"filing_probe":true,"url":url}),
        result: json!({"kind":"web_document","text":"读取文件封面","partial":false,"url":url,"page":1,"pages":7,"document_sha256":sha,
        "official_filing":{"local":file,"localSha256":sha,"sameBytes":true}}),
        ..Default::default()
    };
    let verify = |mut receipts: Vec<Receipt>, copy: Receipt| {
        receipts.push(copy);
        verify_draft(&VerifyRequest {
            question: "资料原文？".into(),
            draft: body.clone(),
            materials: [(
                file.into(),
                Material {
                    version: 1,
                    sha256: sha.clone(),
                },
            )]
            .into(),
            evidence: receipts,
            ..Default::default()
        })
    };
    let ok = verify(local.clone(), web.clone());
    assert!(!blocked(&ok, Code::UnreadPage), "{ok:?}");
    for page in [4, 5] {
        assert!(ok.content_anchors.contains(&format!("page:{file}#{page}")));
        assert!(!ok
            .content_anchors
            .contains(&format!("web-page:{url}#{page}")));
    }
    assert!(blocked(
        &verify(local[..1].to_vec(), web.clone()),
        Code::UnreadPage
    ));
    for (ptr, v) in [
        ("/official_filing/localSha256", json!("b".repeat(64))),
        ("/official_filing/local", json!("其他.pdf")),
        ("/official_filing/sameBytes", json!(false)),
        ("/document_sha256", json!("b".repeat(64))),
        ("/text", json!(" ")),
        ("/partial", json!(true)),
    ] {
        let mut bad = web.clone();
        *bad.result
            .pointer_mut(ptr)
            .unwrap_or_else(|| panic!("no {ptr}")) = v;
        assert!(
            blocked(&verify(local.clone(), bad), Code::UnreadPage),
            "{ptr}"
        );
    }
    let mut conflict = web.clone();
    conflict.result["document_sha256"] = json!("c".repeat(64));
    let mut both = local.clone();
    both.push(conflict);
    assert!(blocked(&verify(both, web.clone()), Code::UnreadPage));
    local[1].result["version"] = json!(2);
    assert!(blocked(&verify(local, web), Code::UnreadPage));
}

#[test]
fn filename_markers_and_actual_source_versions_are_separate() {
    let receipts = vec![
        book("经营预测 v12.xlsx", "明细"),
        pdf("季报.pdf", 2, "节选", vec![]),
    ];
    for claim in [
        "详见《经营预测 v12.xlsx》及季报.pdf。",
        "经营预测 v12.xlsx 版本1，参看季报.pdf。",
    ] {
        let report = evaluate(receipts.clone(), claim);
        assert!(!blocked(&report, Code::StaleVersion), "{claim} {report:?}");
        assert!(!blocked(&report, Code::EvidenceMismatch), "{claim}");
    }
    for claim in [
        "经营预测 v12.xlsx 版本12。",
        "经营预测 v12.xlsx（V12），见季报.pdf。",
        "季报.pdf V12，经营预测 v12.xlsx。",
        "经营预测 v12.xlsx.bak，见季报.pdf。",
    ] {
        assert!(
            blocked(&evaluate(receipts.clone(), claim), Code::StaleVersion),
            "{claim}"
        );
    }
}

#[test]
fn only_an_applied_copy_can_be_named_and_it_never_proves_a_cell() {
    let original = book("明细.xlsx", "经营");
    let receipt = Receipt {
        name: "workbook_copy".into(),
        ok: true,
        args: json!({"file":"明细.xlsx","target":"调整 v9.xlsx"}),
        result: json!({"file":"明细.xlsx","target":"调整 v9.xlsx","version":1,
            "baseSha256":"明细.xlsx-v1","approvalId":"abc","path":"exports/调整 v9.xlsx",
            "status":"applied","applied":true,"sha256":"a".repeat(64)}),
        ..Default::default()
    };
    let claim = "已从明细.xlsx导出《调整 v9.xlsx》。";
    let good = evaluate(vec![original.clone(), receipt.clone()], claim);
    assert!(
        !blocked(&good, Code::StaleVersion) && !blocked(&good, Code::EvidenceMismatch),
        "{good:?}"
    );
    let cell = evaluate(
        vec![original.clone(), receipt.clone()],
        "[调整 v9.xlsx]经营!B2=175万元。",
    );
    assert!(blocked(&cell, Code::UnknownCell), "{cell:?}");
    for (key, val) in [
        ("applied", json!(false)),
        ("baseSha256", json!("other")),
        ("target", json!("another.xlsx")),
        ("sha256", json!("")),
    ] {
        let mut invalid = receipt.clone();
        invalid.result[key] = val;
        assert!(
            blocked(
                &evaluate(vec![original.clone(), invalid], claim),
                Code::EvidenceMismatch
            ),
            "{key}"
        );
    }
}

#[test]
fn quoted_raw_decimals_use_written_precision_without_inventing_units() {
    let mut receipt = book("跟踪.xlsx", "数据");
    receipt.result["cells"][0]["unit"] = json!("Unknown");
    receipt.result["cells"][0]["value"] = json!("-1045.2450000000001");
    for s in ["数据!B2=-1,045.25。", "数据!B2=-1045.2。"] {
        let r = evaluate(vec![receipt.clone()], s);
        assert!(!blocked(&r, Code::EvidenceMismatch), "{s} {r:?}");
        assert!(!r.can_skip_llm_audit);
    }
    for s in [
        "数据!B2=-1045.24。",
        "数据!B2=1045.25。",
        "数据!B2=-1045.25万元。",
        "数据!B2=-1045.25%。",
        "数据!B2=-1045。",
    ] {
        let r = evaluate(vec![receipt.clone()], s);
        assert!(blocked(&r, Code::EvidenceMismatch), "{s} {r:?}");
    }
    receipt.result["cells"][0]["value"] = json!("0.94600000000000005");
    assert!(!blocked(
        &evaluate(vec![receipt.clone()], "数据!B2=0.946。"),
        Code::EvidenceMismatch
    ));
    receipt.result["cells"][0]["value"] = json!("0.0008");
    assert!(blocked(
        &evaluate(vec![receipt], "数据!B2=0.00。"),
        Code::EvidenceMismatch
    ));
}

#[test]
fn midpoint_corrections_use_the_same_rule_as_the_check() {
    let r = evaluate(vec![], "金额合计 22.1+26.4≈48。");
    let mismatch = r
        .blocking_issues
        .iter()
        .find(|f| f.code == Code::ArithmeticMismatch)
        .unwrap();
    assert!(mismatch.correction.contains("应为 49"), "{mismatch:?}");
    assert!(!blocked(
        &evaluate(vec![], "金额合计 22.1+26.4≈49。"),
        Code::ArithmeticMismatch
    ));
}

#[test]
fn targeted_reread_respects_qualified_ranges_and_never_guesses_between_books() {
    let pair = vec![book("前期.xlsx", "数据"), book("本期.xlsx", "数据")];
    let r = evaluate(pair.clone(), "[本期.xlsx]数据!D2–E6。");
    assert!(blocked(&r, Code::UnknownCell));
    assert_eq!(
        r.missing_cells,
        vec![("本期.xlsx".into(), "数据!D2:E6".parse().unwrap())]
    );
    for s in [
        "数据!D2–E6。",
        "[其他.xlsx]数据!D2。",
        "[本期.xlsx]数据!D2abc。",
    ] {
        let report = evaluate(pair.clone(), s);
        assert!(blocked(&report, Code::UnknownCell));
        assert!(
            report.missing_cells.is_empty(),
            "{s} {:?}",
            report.missing_cells
        );
    }
}

#[test]
fn restoring_a_copy_can_refer_to_the_matched_prior_delivery_by_name_only() {
    let base = "a".repeat(64);
    let prior = "b".repeat(64);
    let copy = Receipt {
        name: "workbook_copy".into(),
        ok: true,
        args: json!({"file":"输入.xlsx","target":"恢复.xlsx"}),
        result: json!({"applied":true,"status":"applied","file":"输入.xlsx","version":2,
            "approvalId":"undo","baseSha256":base,"sha256":base,"target":"恢复.xlsx",
            "path":"exports/恢复.xlsx","restored":true,"restoredFromBase":true,
            "priorCopy":{"approvalId":"edit","target":"变更 v8.xlsx","sha256":prior,"matchesReceipt":true}}),
        ..Default::default()
    };
    let run = |receipt: Receipt, draft: &str| {
        verify_draft(&VerifyRequest {
            question: "另存一份，保留对照版。".into(),
            draft: draft.into(),
            materials: [(
                "输入.xlsx".to_owned(),
                Material {
                    version: 2,
                    sha256: base.clone(),
                },
            )]
            .into(),
            evidence: vec![receipt],
            ..Default::default()
        })
    };
    let claim = "《恢复.xlsx》已交付，未覆盖《变更 v8.xlsx》。";
    let valid = run(copy.clone(), claim);
    assert!(valid.blocking_issues.is_empty(), "{valid:?}");
    assert!(valid.verified_facts.is_empty());
    assert!(blocked(
        &run(copy.clone(), "[变更 v8.xlsx]明细!B2=20。"),
        Code::UnknownCell
    ));
    for (ptr, v) in [
        ("/restored", json!(false)),
        ("/restoredFromBase", json!(false)),
        ("/priorCopy/matchesReceipt", json!(false)),
        ("/priorCopy/target", json!("错误.xlsx")),
        ("/priorCopy/sha256", json!("bad")),
        ("/priorCopy/approvalId", json!("undo")),
        ("/baseSha256", json!(prior)),
        ("/sha256", json!(prior)),
    ] {
        let mut bad = copy.clone();
        *bad.result.pointer_mut(ptr).unwrap() = v;
        assert!(blocked(&run(bad, claim), Code::EvidenceMismatch), "{ptr}");
    }
}

#[test]
fn output_readback_never_becomes_source_evidence_even_with_source_metadata() {
    let mut probe = book("交付.xlsx", "结果");
    assert!(!source_cells(&probe).is_empty());
    probe.result["kind"] = json!("export_readback");
    assert!(source_cells(&probe).is_empty());
    let r = evaluate(vec![probe], "结果!B2=175万元。");
    assert!(blocked(&r, Code::UnknownCell));
    assert!(r.verified_facts.is_empty());
    assert!(!r.can_skip_llm_audit);
}

#[test]
fn scenario_assignments_are_not_source_values() {
    let mut r = book("Rates.xlsx", "Test");
    r.name = "model_whatif".into();
    r.args = json!({"file":"Rates.xlsx","changes":{"Test!B2":0.08}});
    r.result["cells"][0]["unit"] = json!("DecimalRatio");
    r.result["cells"][0]["value"] = json!("0.12");
    r.result["scenario_targets"] = json!([{"reliable":true}]);
    let body = "假设 Test!B2 = 8%。";
    for value in [json!(0.08), json!("0.08"), json!("8%")] {
        r.args["changes"]["Test!B2"] = value;
        let report = evaluate(vec![r.clone()], body);
        assert!(!blocked(&report, Code::EvidenceMismatch), "{report:?}");
        assert!(!report.can_skip_llm_audit);
    }
    for claim in [
        "原表 Test!B2 = 8%。",
        "假设 Test!B2 = 9%。",
        "假设原值 Test!B2 = 8%。",
    ] {
        assert!(
            blocked(&evaluate(vec![r.clone()], claim), Code::EvidenceMismatch),
            "{claim}"
        );
    }
    r.result["scenario_targets"][0]["reliable"] = json!(false);
    assert!(blocked(&evaluate(vec![r], body), Code::EvidenceMismatch));
}

#[test]
fn comparison_verb_does_not_become_part_of_registered_filename() {
    let r = pdf("Result.pdf", 1, "合并报表", vec![]);
    assert!(!blocked(
        &evaluate(vec![r.clone()], "对比Result.pdf 第1页。"),
        Code::EvidenceMismatch
    ));
    assert!(blocked(
        &evaluate(vec![r], "对比DifferentResult.pdf 第1页。"),
        Code::EvidenceMismatch
    ));
}
