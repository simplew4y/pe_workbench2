use pe_verify::{
    markdown,
    review_packet::{self, AuditVerdict},
    verify_draft, Code, Material, Receipt, Severity, Task, VerifyReport, VerifyRequest,
};
use serde_json::json;
fn base(q: &str) -> VerifyRequest {
    VerifyRequest {
        question: q.into(),
        ..Default::default()
    }
}
fn check(r: &VerifyRequest, body: &str) -> VerifyReport {
    let mut q = r.clone();
    q.draft = body.into();
    let a = verify_draft(&q);
    assert_eq!(q.draft, body);
    a
}

#[test]
fn partial_costs_require_review_of_an_asserted_balance() {
    let r = base("按当期采购总额考核，能判定是否超支吗？");
    let text = "还不能确认有没有超支。重发版明细（v2）显示本月已支付 720 万元，按 780 万元上限计算仅剩 60 万元，但“尚未付款的金额仍待核实”，而采购总额为“已支付＋未付”；未付金额这一关键项缺失，因此无法判断是否超过 60 万元。另，重发明细中没有“760 万元”这一数字，无法就 760 万元核对。";
    for (body, claim) in [
        (text, "仅剩 60 万元"),
        (
            "预算89万元，已发生81万元，另有运输费金额待定，剩余额度8万元。",
            "剩余额度8万元",
        ),
    ] {
        let v = check(&r, body);
        assert!(!v.can_skip_llm_audit);
        assert!(v
            .warnings
            .iter()
            .any(|f| f.code == Code::AccountingError && f.claim == claim));
        assert!(v
            .blocking_issues
            .iter()
            .all(|f| f.code != Code::AccountingError));
    }
    for body in [
        "上限780万元，本月采购总额760万元，剩余额度20万元。",
        "预算89万元，另有运输费金额未知，不能断言剩余8万元。",
        "预算89万元，运输费未计入且金额待定，最多剩余8万元。",
        "金额未知，预算与已付款的差额不等于可用额度。",
        "上限780万元，已付720万元，未付待核，不能判定是否超支。",
    ] {
        assert!(
            !check(&r, body)
                .warnings
                .iter()
                .any(|f| f.code == Code::AccountingError),
            "{body}"
        );
    }
}

fn rejects(r: &VerifyRequest, body: &str, c: Code) {
    let a = check(r, body);
    assert!(
        a.blocking_issues
            .iter()
            .any(|i| i.code == c && i.severity == Severity::Blocking),
        "{body} => {:?}",
        a.blocking_issues
    );
}
/// Semantic and ambiguous statements must still be delivered to an independent
/// reviewer, with the actual question and primary material, never auto-passed.
fn review_only(req: &VerifyRequest, body: &str, old_code: Code) {
    let report = clean(req, body);
    assert!(!report.can_skip_llm_audit, "{old_code:?} {body}");
    let input = VerifyRequest {
        draft: body.into(),
        ..req.clone()
    };
    let packet = json!(review_packet::audit_packet(&input, None, &report.warnings));
    assert_eq!(packet["draft"], body);
    assert_eq!(packet["question"], req.question);
    assert_eq!(packet["prior_questions"], json!(req.prior_questions));
    assert_eq!(
        packet["evidence"].as_array().unwrap().len(),
        req.evidence.len()
    );
}
fn unbound(r: &VerifyRequest, body: &str) {
    let report = clean(r, body);
    assert!(!report.can_skip_llm_audit, "{body}");
    assert!(
        report
            .warnings
            .iter()
            .any(|f| f.code == Code::UnsupportedValue && f.severity == Severity::Warning),
        "{body}: {:?}",
        report.warnings
    );
}
fn clean(r: &VerifyRequest, body: &str) -> VerifyReport {
    let a = check(r, body);
    assert!(
        a.blocking_issues.is_empty(),
        "{body} => {:?}",
        a.blocking_issues
    );
    a
}
fn doc(file: &str, page: u32, body: &str) -> VerifyRequest {
    let mut r = base("根据年报原页核对披露数据");
    r.materials.insert(
        file.into(),
        Material {
            version: 2,
            sha256: "digest".into(),
        },
    );
    r.evidence.push(Receipt {
        name: "pdf_read".into(),
        ok: true,
        args: json!({"file":file,"mode":"page","page":page}),
        result: json!({"file":file,"version":2,"sha256":"digest","page":page,"text":body}),
        ..Default::default()
    });
    r
}
fn workbook() -> VerifyRequest {
    let file = "甲公司经营简表.xlsx";
    let mut r = base("根据附件，甲公司2024年营业收入是多少？请给出金额、单位和对应的单元格出处。");
    r.materials.insert(
        file.into(),
        Material {
            version: 1,
            sha256: "book".into(),
        },
    );
    let mut rows = Vec::new();
    for (metric, row, unit, vals) in [
        ("营业收入（亿元）", 2, "YiYuan", ["100", "120"]),
        ("毛利（亿元）", 3, "YiYuan", ["30", "42"]),
        ("毛利率", 4, "DecimalRatio", ["0.30", "0.35"]),
    ] {
        for (j, v) in vals.iter().enumerate() {
            rows.push(json!({"cell":format!("{}{row}",["IS!B","IS!C"][j]),"value":v,"unit":unit,"currency":"Cny","entity":"甲公司（虚构）","period":{"Annual":2024+j},"column_header":(2024+j).to_string(),"metric":metric}));
        }
    }
    r.evidence.push(Receipt {
        ok: true,
        name: "workbook_query".into(),
        result: json!({"file":file,"version":1,"sha256":"book","cells":rows}),
        ..Default::default()
    });
    r
}
#[test]
fn t05_r01_dividend_scale() {
    let r = doc(
        "五粮液.pdf",
        18,
        "2024年度每 10 股派发现金红利 31.69 元（含税）。",
    );
    rejects(
        &r,
        "五粮液每股31.69元（第18页）。",
        Code::DividendScaleMismatch,
    );
    clean(&r, "每10股派31.69元（第18页），折合每股3.169元。");
}
#[test]
fn t03_r01_magnitude_and_ip_numerator() {
    let r = doc("泡泡玛特.pdf", 83, "上年库存为904,700 千元。");
    let a = check(&r, "上年库存0.905亿元（第83页）。");
    assert!(a
        .blocking_issues
        .iter()
        .any(|f| f.code == Code::MagnitudeMismatch && f.correction.contains("9.047")));
    clean(&r, "上年库存约9.05亿元（第83页）。");
    let r = base("四大IP收入分别20、15、10、5。总收入100。");
    rejects(
        &r,
        "前四大IP占比：(20+15+10+5)/100=60%。",
        Code::ArithmeticMismatch,
    );
    clean(&r, "前四大IP占比：(20+15+10+5)/100=50%。");
}
#[test]
fn t03_r04_growth_bridge_and_rate() {
    let r = base(
        "虚构情景：总收入增长50%，第一大IP占比20%升至40%。原总收入100，能证明IP矩阵更健康吗？",
    );
    rejects(&r, "收入增量70亿元。", Code::ArithmeticMismatch);
    rejects(&r, "头部贡献40÷50=57.1%。", Code::ArithmeticMismatch);
    clean(&r, "总增量=50，贡献率40÷50=80%。");
    let mut changed = r.clone();
    changed.question = changed.question.replace("增长50%", "增长25%");
    rejects(&changed, "总增量=50", Code::ArithmeticMismatch);
}
#[test]
fn t07_r01_r03_dcf() {
    let r = base("已核实现金流133.1、资本化率0.09、折现因子1.12和期数3，计算终值现值。");
    unbound(&r, "企业价值为1780.43");
    let a = check(&r, "终值现值=133.1/0.09/(1.12^3)=1052.588");
    assert!(
        a.blocking_issues
            .iter()
            .any(|f| f.code == Code::ArithmeticMismatch && f.correction.contains("1052.644")),
        "{:?}",
        a.blocking_issues
    );
    clean(&r, "终值现值=133.1/0.09/(1.12³)≈1052.644");
}
#[test]
fn t01_r05_original_page22_columns_and_periods() {
    let r = doc("腾讯年报.pdf", 22, include_str!("fixtures/tencent-p22.txt"));
    review_only(
        &r,
        "2024年已报告经营利润率36%（第22页）",
        Code::ColumnMismatch,
    );
    review_only(&r, "2024年非国际准则经营利润率32%", Code::ColumnMismatch);
    review_only(
        &r,
        "已报告经营利润率32%→36%，非国际准则26%→32%（物理页22）。",
        Code::ColumnMismatch,
    );
    clean(&r,"|经营利润率|2024年已报告|2024年非国际准则|\n|---|---|---|\n|腾讯|32%|36%|\n\n2023年已报告经营利润率26%（第22页）。");
}
#[test]
fn accounting_failures_and_counterarguments() {
    let mut r = base(
        "虚构公司，收入100，存货15，应收中15来自已交付客户；跌价4，税率25%，当期可扣除。两年比较。",
    );
    r.scenario = true;
    for (bad, good, code) in [
        (
            "以营业收入为分母计算标准存货周转天数。",
            "不能用营业收入替代营业成本算标准存货周转。",
            Code::InventoryDenominator,
        ),
        (
            "2020年新增应收周转27天。",
            "题设只有第一年、第二年，缺少账龄和实际回款资料。",
            Code::InventedPremiseOrUnit,
        ),
        (
            "存货跌价当期可扣税，经营现金流必增1。",
            "若当期实际减少现金缴税，才会兑现现金税盾；仅凭可扣除不能断言当期现金流必增。",
            Code::TaxCashTiming,
        ),
        (
            "不能断言现金流减少，但经营现金流净增加1。",
            "减值为非现金项目，实际缴税时点仍需核实。",
            Code::TaxCashTiming,
        ),
        (
            "15笔应收已经收回。",
            "应收中的15为金额，笔数未披露。",
            Code::InventedPremiseOrUnit,
        ),
        (
            "提前确认收入会推高合同负债。",
            "不能说提前确认收入推高合同负债，履约确认通常冲减负债。",
            Code::ContractLiabilityDirection,
        ),
        (
            "期末应收余额/收入=当年未回款比例。",
            "期末应收余额/收入不能代表当年未回款比例。",
            Code::ReceivableStockFlow,
        ),
        (
            "应收余额限定虚构收入上限。",
            "应收余额不能限定虚构收入上限。",
            Code::ReceivableStockFlow,
        ),
        (
            "新客签约额等于当期已确认收入。",
            "签约额并不等于当期已确认收入，要核对履约与递延。",
            Code::BookingsRecognition,
        ),
    ] {
        review_only(&r, bad, code);
        clean(&r, good);
    }
}
#[test]
fn untrusted_sources_and_versions() {
    for name in [
        "deepseek_search",
        "SearchLead",
        "history_search",
        "assistant_message",
    ] {
        let mut r = doc("甲.pdf", 5, "库存9亿元，https://example.org/original");
        r.evidence[0].name = name.into();
        r.task = Task::Lookup;
        unbound(&r, "库存9亿元");
        rejects(
            &r,
            "来源[原件](https://example.org/original)",
            Code::UnverifiedUrl,
        );
    }
    for mode in [
        "failed",
        "partial",
        "stale",
        "search",
        "tables",
        "wrong_digest",
        "result_partial",
    ] {
        let mut r = doc("甲.pdf", 5, "营业收入9亿元");
        let t = &mut r.evidence[0];
        match mode {
            "failed" => t.ok = false,
            "partial" => t.partial = true,
            "stale" => t.result["version"] = 1.into(),
            "wrong_digest" => t.result["sha256"] = "other".into(),
            "result_partial" => t.result["partial"] = true.into(),
            x => t.args["mode"] = x.into(),
        }
        rejects(&r, "甲.pdf 第5页", Code::UnreadPage);
        unbound(&r, "营业收入9亿元");
    }
    let r = doc("甲.pdf", 5, "库存9亿元");
    rejects(&r, "甲.pdf 版本1", Code::StaleVersion);
    rejects(&r, "甲.pdf 第5-6页", Code::UnreadPage);
    rejects(
        &r,
        "[假链接](https://example.com/missing)",
        Code::UnverifiedUrl,
    );
    let mut x = r.clone();
    x.materials.insert(
        "乙.pdf".into(),
        Material {
            version: 2,
            sha256: "b".into(),
        },
    );
    rejects(&x, "乙.pdf 第5页", Code::UnreadPage);
}
#[test]
fn historical_reply_wording_against_recorded_original_pages() {
    let r = doc(
        "五粮液_2024年年度报告.pdf",
        35,
        include_str!("fixtures/dividend-p35.txt"),
    );
    // The page contains three distribution plans. The per-ten-shares
    // warning must survive, but a single plan cannot be chosen by value.
    let s = "五粮液：年度拟派31.69元/股（P35）。";
    review_only(&r, s, Code::DividendScaleMismatch);
    assert!(check(&r, s)
        .warnings
        .iter()
        .any(|f| f.code == Code::DividendScaleMismatch));
    clean(&r, "年度拟派3.169元/股（物理页35）。");
    let r = doc(
        "泡泡玛特_2024年年报.pdf",
        295,
        include_str!("fixtures/inventory-p295.txt"),
    );
    review_only(
        &r,
        "库存：存货总额15.560亿元、净额15.245亿元（上年为0.905亿元）。",
        Code::MagnitudeMismatch,
    );
    clean(&r, "2023年库存净额9.05亿元（第295页）。");
    let r = base("四大IP收入分别30.407、20.932、13.083、11.649；总收入130.377。");
    rejects(
        &r,
        "上述4个IP合计占58.3%（70.071÷130.377，派生值）。",
        Code::ArithmeticMismatch,
    );
    clean(&r, "(30.407+20.932+13.083+11.649)/130.377≈58.3%。");
}
#[test]
fn typed_formulas_roots_and_undeclared_operands() {
    let r = base("题设收入20亿元和100亿元，另有1万元。求占比。");
    clean(&r, "20亿元 ÷ 100亿元 = 0.2000。");
    rejects(&r, "20亿元 ÷ 100亿元 = 20。", Code::ArithmeticMismatch);
    clean(&r, "20亿元＋1万元=200001万元。");
    rejects(&r, "20亿元+1万元=21亿元。", Code::ArithmeticMismatch);
    unbound(&r, "781×2=1562。");
    let mut r = doc("甲.pdf", 22, "营业收入9亿元。");
    rejects(&r, "物理页22、24。", Code::UnreadPage);
    clean(&r, "营业收入9亿元（甲.pdf 第22页）。");
    let page = doc("甲.pdf", 23, "营业收入15亿元。");
    r.evidence.extend(page.evidence);
    rejects(
        &r,
        "营业收入9亿元（甲.pdf 第23页）。",
        Code::EvidenceMismatch,
    );
    let r = workbook();
    rejects(
        &r,
        "甲公司2024年营业收入100亿元（IS!C2）。",
        Code::EvidenceMismatch,
    );
}
#[test]
fn native_scope_identity_quarters_units_cells() {
    let r = workbook();
    for unmatched in [
        "乙公司2024年营业收入100亿元",
        "甲公司2024年Q1营业收入100亿元",
        "乙公司毛利增加42-30=12亿元",
        "2024年Q1毛利增加42-30=12亿元",
    ] {
        unbound(&r, unmatched);
    }
    for bad in [
        "甲公司2024年营业收入100万元",
        "甲公司2024年营业收入20亿元",
        "毛利增加42-30=12万元",
    ] {
        assert!(!check(&r, bad).blocking_issues.is_empty(), "{bad}");
    }
    rejects(
        &r,
        "甲公司2024年营业收入100亿元，IS!Z9。",
        Code::UnknownCell,
    );
    clean(&r, "毛利增加42-30=120000万元。");
    let r = doc("单位.pdf", 3, "内存容量8 Gb。单价为8元/GB。");
    clean(&r, "内存容量1 GB。单价为1元/Gb。");
    assert!(!check(&r, "内存容量8 GB。").blocking_issues.is_empty());
    assert!(!check(&r, "单价为8元/Gb。").blocking_issues.is_empty());
}
#[test]
fn unbound_equations_and_open_thresholds_are_review_leads() {
    let r = base("以腾讯年报为边界，建立未来3年的投资框架");
    let report = clean(
        &r,
        "12款增至14款。若毛利率连续两季低于50%，则下调研究假设。",
    );
    assert!(!report.warnings.is_empty() && !report.can_skip_llm_audit);
    let mut closed = base("计算题设金额5和6的关系");
    closed.task = Task::Calculation;
    let r = clean(&closed, "5+6=11。83×2=166。");
    assert!(!r.can_skip_llm_audit);
    assert_eq!(
        r.warnings.len(),
        1,
        "unbound equation must cover its operands and result"
    );
    assert_eq!(r.warnings[0].code, Code::UnsupportedValue);
}
#[test]
fn multi_turn_premises_propagate_without_treating_assistant_text_as_evidence() {
    let mut r = base("仅根据上述题设，计算同口径的新签约额增长。");
    r.prior_questions = vec![
        "新增客户数增60%，平均合同额降20%。".into(),
        "虚构情景基准每股15.71元。".into(),
    ];
    r.prior_answers = vec!["另有999999元已披露。".into()];
    let a = clean(&r, "按题设，1.6 × 0.8 = 1.28，基准每股15.71元。");
    for v in ["60", "20", "15.71"] {
        assert!(
            a.verified_facts
                .iter()
                .any(|f| f.kind == pe_verify::FactKind::UserInput
                    && f.value.to_string() == v
                    && f.hypothetical),
            "{v}: {:?}",
            a.verified_facts
        );
    }
    assert!(a
        .verified_facts
        .iter()
        .any(|f| f.value.to_string() == "1.28" && f.hypothetical && !f.parents.is_empty()));
    unbound(&r, "实际披露999999元。");
}
#[test]
fn subtraction_intercepts_wrong_totals_for_all_signs_units_and_markdown() {
    let r = base("按题设复算应收与减值。");
    rejects(&r, "EBITDA 18−3＝14。", Code::ArithmeticMismatch);
    for minus in ["−", "－", "-"] {
        for equal in ["＝", "="] {
            for unit in [
                "", "元", "万元", "亿元", "股", "天", "笔", "款", "件", "人", "台",
            ] {
                for (a, b, bad, expected) in [(18, 3, 14, 15), (40, 15, 5, 25), (25, 10, 13, 15)] {
                    let expr = format!(
                        "调整后为（{a}{unit} {minus} {b}{unit} {equal} **{bad}{unit}**）。"
                    );
                    let res = check(&r, &expr);
                    assert!(
                        res.blocking_issues
                            .iter()
                            .any(|f| f.code == Code::ArithmeticMismatch
                                && f.correction.contains(&format!("精确值 {expected}）"))),
                        "{expr} {:?}",
                        res.blocking_issues
                    );
                    clean(
                        &r,
                        &expr.replace(
                            &format!("**{bad}{unit}**"),
                            &format!("**{expected}{unit}**"),
                        ),
                    );
                }
            }
        }
    }
}
#[test]
fn compression_tracks_only_verified_normalized_origins() {
    let r = doc("甲.pdf", 22, "原文链接 https://example.org/a");
    let a=clean(&r,"在未来3年预计观察14款。结论：销量仍待核对（甲.pdf，PDF物理页22）。[出处](https://example.org/a)");
    let b = clean(&r, "销量待核（甲.pdf，P22）。https://example.org/a");
    assert_eq!(a.content_anchors, b.content_anchors);
    assert_eq!(a.content_anchors.len(), 2);
    assert!(a
        .content_anchors
        .contains("printed-link:https://example.org/a"));
    assert!(a.warnings.iter().any(|w| w.code == Code::UnverifiedUrl));
    let report = VerifyRequest {
        report: true,
        ..r.clone()
    };
    rejects(&report, "原件见 https://example.org/a", Code::UnverifiedUrl);
    let wrong = check(&r, "甲.pdf 第99页；https://example.org/missing");
    assert!(wrong.content_anchors.is_empty());
}
#[test]
fn q1_q2_natural_language_zero_audits() {
    let mut r = workbook();
    let body="甲公司2024年营业收入为 **100亿元**（人民币），对应的单元格出处是 [甲公司经营简表.xlsx]IS!B2。\n\n这是表中手工录入的硬编码固定值，不能视为经审计披露值。";
    let annotated = clean(&r, body);
    assert!(
        !annotated.can_skip_llm_audit,
        "An extra assertion about audit status needs review"
    );
    let first = clean(&r, body.lines().next().unwrap());
    assert!(first.can_skip_llm_audit, "{first:?}");
    for inference in ["毛利质量稳定。", "公司已盈利。", "可以加仓。"] {
        let reply = format!("{}{inference}", body.lines().next().unwrap());
        assert!(!clean(&r, &reply).can_skip_llm_audit);
    }
    r.previous_evidence = std::mem::take(&mut r.evidence);
    r.prior_questions.push(r.question.clone());
    r.question =
        "接着上一问，2025年营业收入同比增长多少？请列出两年的收入、计算过程和对应的单元格。".into();
    let body="甲公司2025年营业收入同比增长 **20.00%**。\n\n|期间|营业收入|出处|\n|---|---|---|\n|2024年|100亿元|IS!B2|\n|2025年|120亿元|IS!C2|\n\n计算：(120-100)÷100=0.2=20.00%。0.2按小数转百分比为20.00%。";
    let a = clean(&r, body);
    assert!(a.can_skip_llm_audit, "{a:?}");
    assert!(a.verified_facts.iter().any(|f| !f.parents.is_empty()));
    r.limit = Some(a.visible_chars - 2);
    let a = clean(&r, body);
    assert_eq!(a.over_limit_by, 2);
    assert!(!a.can_skip_llm_audit);
}
#[test]
fn q3_q4_markdown_and_derived_facts() {
    let mut r = workbook();
    r.question = "仅根据附件，核对毛利率变化，能否证明提价是原因？".into();
    let body="## 毛利变动\n\n|指标|2024年|2025年|\n|---|---:|---:|\n|营业收入|100亿元|120亿元|\n|毛利|30亿元|42亿元|\n|毛利率|30%|35%|\n\n按原表复算：30÷100=30%；42÷120=35%。毛利增加42-30=12亿元；毛利率提升35%-30%=5个百分点。\n\n收入增量按基期毛利率拆解：20×30%=6亿元。\n\n不能仅据此认定提价，需补充量价拆分。\n";
    let a = clean(&r, body);
    assert!(!a.can_skip_llm_audit);
    assert!(
        a.verified_facts
            .iter()
            .filter(|f| !f.parents.is_empty())
            .count()
            >= 5
    );
    r.report = true;
    clean(&r, body);
    let d = markdown::parse(body);
    assert_eq!(d.tables[0].headers, ["指标", "2024年", "2025年"]);
    assert_eq!(
        markdown::visible_char_count("# 标题\n\n- **甲** [年报](https://example.org/a)"),
        5
    );
}
#[test]
fn strict_audit_and_no_topic_instructions() {
    for (s, end) in [
        (r#"{"pass":false,"issues":[]}"#, "stop"),
        (r#"{"pass":false,"issues":[" "]}"#, "stop"),
        (r#"{"pass":true,"issues":[]}"#, "length"),
        ("{", "stop"),
    ] {
        assert_eq!(
            review_packet::parse_audit_verdict(s, Some(end)),
            AuditVerdict::Unavailable
        );
    }
    assert_eq!(
        review_packet::parse_audit_verdict(r#"{"pass":true,"issues":[]}"#, Some("stop")),
        AuditVerdict::Approved
    );
    assert!(matches!(
        review_packet::parse_audit_verdict(r#"{"pass":false,"issues":["期间错了"]}"#, None),
        AuditVerdict::Rejected(_)
    ));
    let mut r = base("年报分红与存货，设计投资证伪和制程密度监控");
    r.prior_questions = vec!["上周讨论过续费和波动率".into()];
    for packet in [
        serde_json::to_value(review_packet::audit_packet(&r, None, &[])).unwrap(),
        serde_json::to_value(review_packet::repair_packet(&r, None, &[], &[])).unwrap(),
    ] {
        assert_eq!(packet["question"], r.question);
        assert_eq!(packet["prior_questions"][0], r.prior_questions[0]);
        for key in ["domain_rules", "research_guidance", "unidentified_balances"] {
            assert!(packet.get(key).is_none(), "{key}");
        }
        for hint in [
            "每10股",
            "缴税",
            "观察窗口",
            "EV",
            "封装",
            "最大损失",
            "待核余额",
        ] {
            assert!(!packet.to_string().contains(hint), "{hint}");
        }
    }
}
#[test]
fn packet_prefix_on_original_readback() {
    let mut r = doc("腾讯年报.pdf", 22, include_str!("fixtures/tencent-p22.txt"));
    r.question = "核对已报告和非国际准则的经营利润率及期间。".into();
    r.draft = "2024年已报告经营利润率36%，非国际准则32%（物理页22）。".into();
    let a = serde_json::to_vec(&review_packet::audit_packet(&r, None, &[])).unwrap();
    r.draft = "请按年报口径理解。2024年已报告经营利润率32%，非国际准则36%（物理页22）。".into();
    let b = serde_json::to_vec(&review_packet::audit_packet(&r, None, &[])).unwrap();
    let common = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    assert!(common * 100 > 95 * a.len().max(b.len()));
    assert_eq!(
        b,
        serde_json::to_vec(&review_packet::audit_packet(&r, None, &[])).unwrap()
    );
}
#[test]
fn publish_approval_permissions_symlinks_and_collision() {
    use pe_verify::publish::{hash, publish_report};
    use std::{
        fs,
        os::unix::fs::{symlink, PermissionsExt},
    };
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let body = "# 审校通过\n\n正文。\n";
    let mut report = clean(&base("保存报告"), body);
    for v in [
        AuditVerdict::Unavailable,
        AuditVerdict::Rejected(vec!["错".into()]),
    ] {
        assert!(publish_report(root, "exports/a.md", body, &report, &v).is_err());
    }
    assert!(!root.join("exports").exists());
    let approved = AuditVerdict::Approved;
    let rec = publish_report(root, "exports/a.md", body, &report, &approved).unwrap();
    let p = root.join(&rec.path);
    assert_eq!(fs::read(&p).unwrap(), body.as_bytes());
    assert_eq!(rec.bytes, body.len());
    assert_eq!(rec.sha256, hash(body.as_bytes()));
    assert_eq!(
        fs::metadata(&p).unwrap().permissions().mode() & 0o777,
        0o600
    );
    for name in [
        "exports/a.md",
        "../outside.md",
        "exports/../outside.md",
        "exports/no.txt",
        "/outside.md",
    ] {
        assert!(publish_report(root, name, body, &report, &approved).is_err());
    }
    symlink(root, root.join("exports/link")).unwrap();
    assert!(publish_report(root, "exports/link/out.md", body, &report, &approved).is_err());
    assert!(!root.join("out.md").exists());
    report.blocking_issues = check(&base("计算"), "40÷50=57.1%").blocking_issues;
    assert!(publish_report(root, "exports/blocked.md", body, &report, &approved).is_err());
    assert_eq!(fs::read(p).unwrap(), body.as_bytes());
}

#[test]
fn m32_a_audit_decisions_accept_envelopes_but_require_a_meaningful_verdict() {
    use AuditVerdict::*;
    let parse = |s| review_packet::parse_audit_verdict(s, Some("stop"));
    for s in [
        "\x60\x60\x60json\n{\"pass\":true,\"notes\":\"已复核\"}\n\x60\x60\x60",
        "结论：{\"pass\":true,\"issues\":[],\"extra\":{\"audit\":1}}。以上。",
        r#"{"pass":true,"issues":["无实质错误。","备注：建议精简措辞"]}"#,
        r#"{"pass":true,"issues":[{"message":"未发现实质性错误"}]}"#,
    ] {
        assert_eq!(parse(s), Approved, "{s}");
    }
    assert_eq!(
        parse(
            r#"说明 {"pass":false,"issues":[{"claim":"应收 {A}","fix":"改为 25"},{"issue":"  错列  "},{"message":"原文有 \"引号\""}," ", " 核对口径 "]} 尾注"#
        ),
        Rejected(vec![
            "应收 {A}；改为 25".into(),
            "错列".into(),
            "原文有 \"引号\"".into(),
            "核对口径".into()
        ])
    );
    assert!(matches!(
        parse(r#"{"pass":true,"issues":["无实质错误，但分母错误，应为收入"]}"#),
        Rejected(_)
    ));
    assert!(matches!(
        parse(r#"{"pass":true,"issues":["建议精简措辞但分母错误"]}"#),
        Rejected(_)
    ));
    assert_eq!(
        parse(r#"{"pass":true,"issues":["非阻断性备注：建议适当精简措辞"]}"#),
        Approved
    );
    for s in [
        r#"{"pass":"true"}"#,
        r#"{"issues":[]}"#,
        r#"{"pass":false}"#,
        r#"{"pass":false,"issues":[{}]}"#,
        r#"{"pass":true,"issues":"无"}"#,
        r#"{"pass":true,"issues":[7]}"#,
        r#"[{"pass":true}]"#,
    ] {
        assert_eq!(parse(s), Unavailable, "{s}");
    }
    assert_eq!(
        review_packet::parse_audit_verdict(r#"{"pass":true}"#, Some("length")),
        Unavailable
    );
}

#[test]
fn m32_b_catl_page19_section_numbers_are_not_money() {
    let text = include_str!("fixtures/catl-p19.txt");
    assert!(
        text.contains("2、收入与成本")
            && text.contains("253,041,337")
            && text.contains("单位：千元")
    );
    let r = doc("宁德时代.pdf", 19, text);
    let checked = clean(
        &r,
        "动力电池系统收入为2,530.41亿元（宁德时代.pdf 第19页）。",
    );
    assert!(checked.verified_facts.is_empty());
    assert!(!checked.can_skip_llm_audit);
    assert_eq!(
        json!(review_packet::audit_packet(&r, None, &[]))["evidence"][0]["result"]["text"],
        text
    );
    for heading in [
        "2、营业收入",
        "1）营业收入",
        "（2）营业收入",
        "附注 （1） 营业收入",
        "附注 3. 营业收入",
        "附注 2．营业收入",
    ] {
        let r = doc(
            "样表.pdf",
            1,
            &format!("单位：千元\n{heading}\n营业收入 10.5"),
        );
        clean(&r, "营业收入10.5千元（第1页）。");
        let wrong = clean(&r, "营业收入2千元（第1页）。");
        assert!(wrong.verified_facts.is_empty() && wrong.matched_anchors.is_empty());
        assert!(!wrong.can_skip_llm_audit);
    }
}

#[test]
fn m32_c_contribution_percentage_and_total_growth_have_different_units() {
    let r = base("虚构情景：总收入增长50%，第一大IP占比20%升至40%。原总收入100，计算增量。");
    let s = "第一大IP由20增至60（40%×150），其增量40占总增量50的80%；其他IP合计由80增至90。";
    clean(&r, s);
    rejects(&r, "总增量为51。", Code::ArithmeticMismatch);
    let typed = base(&r.question.replace("原总收入100", "原总收入100亿元"));
    clean(&typed, "总增量为500000万元。");
    rejects(&typed, "总增量70亿元。", Code::ArithmeticMismatch);
}

#[test]
fn m32_d_receivables_and_disclosed_cash_are_period_specific() {
    let mut r = base("存货减值可在税前扣除，复核经营现金流与周转天数。");
    r.prior_questions
        .push("经营现金流12→6，存货15→25，资本开支均为5。".into());
    for text in [
        "存货另核；应收/收入约20%→30.8%，应收周转天数73→112天。",
        "已核实：经营现金流12→6、简化自由现金流7→1（6−5）。",
        "已核实：经营现金流由12降至6，自由现金流从7变为1。",
        "已核实：简化自由现金流为7，自由现金流为1。",
    ] {
        let result = check(&r, text);
        assert!(
            !result
                .blocking_issues
                .iter()
                .any(|f| matches!(f.code, Code::InventoryDenominator | Code::TaxCashTiming)),
            "{text} {:?}",
            result.blocking_issues
        );
    }
    review_only(
        &r,
        "标准存货周转天数用营业收入为分母。",
        Code::InventoryDenominator,
    );
    for wrong in [
        "经营现金流由6升至7（已核实）。",
        "经营现金流由6亿元变为7亿元（已核实）。",
        "经营现金流12→6、自由现金流1→2（已核实）。",
        "已核实：简化自由现金流为2。",
    ] {
        review_only(&r, wrong, Code::TaxCashTiming);
    }
    r.prior_questions = vec!["经营现金流12→6，资本开支分别为5和4。".into()];
    clean(&r, "已核实：自由现金流2。");
    review_only(&r, "已核实：自由现金流1。", Code::TaxCashTiming);
}

#[test]
fn m32_e_gross_margin_uses_scenario_revenue_and_ignores_examples() {
    let r = base("销量增30%、单价降20%，计算新的毛利率。");
    let bad="情景：收入'=0.8P×1.3Q=1.04P Q，即+4.0%\n成本'=0.91P Q\n毛利额'=（0.8−0.7）P×1.3Q=0.13P Q，基期0.30P Q，即−56.67%\n毛利率'=0.13/0.8=16.25%，−13.75个百分点";
    let f = check(&r, bad);
    assert!(
        f.blocking_issues
            .iter()
            .any(|f| f.code == Code::ArithmeticMismatch && f.correction.contains("12.50%")),
        "{:?}",
        f.blocking_issues
    );
    for text in [
        "收入'=1.04，毛利额'=0.13，毛利率'=12.50%。",
        "收入1.04，毛利额0.13，毛利率12.70%。",
        "收入1.04亿元，毛利额1300万元，毛利率12.50%。",
        "错误示范：收入1.04，毛利额0.13，毛利率16.25%。",
        "情景A：收入1.04，毛利额0.13。情景B：毛利率16.25%。",
        "反例：情景A：收入1.04，毛利额0.13，毛利率16.25%。",
        "2023年收入100，毛利额20；2024年毛利率30%。",
        "基期收入100，毛利额20；本期毛利率30%。",
        "收入为0，毛利额为0.13，毛利率暂缺。",
    ] {
        assert!(
            !check(&r, text)
                .blocking_issues
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch),
            "{text}"
        );
    }
    rejects(
        &r,
        "收入1.04，毛利额0.13，毛利率12.71%。",
        Code::ArithmeticMismatch,
    );
}

#[test]
fn m4_t09_r05_binds_each_amount_to_its_actual_metric() {
    let req: VerifyRequest =
        serde_json::from_str(include_str!("fixtures/m4-t09-r05.json")).unwrap();
    let report = check(&req, &req.draft);
    assert!(
        !report
            .blocking_issues
            .iter()
            .any(|f| f.code == Code::EvidenceMismatch),
        "{:?}",
        report.blocking_issues
    );
    rejects(&req, "题设数据!B5 收入为20。", Code::EvidenceMismatch);
}
#[test]
fn m4_t03_r02_growth_comparison_is_distinct_from_a_turnover_denominator() {
    let req = base("用下一期年报证伪库存传导命题。");
    for text in [
        "代理指标为周转天数及存货/收入增速差。",
        "比较存货周转天数及存货与收入增速。",
        "按营业收入给企业分组考察存货周转天数。",
    ] {
        clean(&req, text);
    }
    review_only(
        &req,
        "将营业收入用作标准存货周转天数的分母。",
        Code::InventoryDenominator,
    );
}

fn online_page(url: &str, page: u64, text: &str) -> Receipt {
    Receipt {
        name: "web_fetch".into(),
        ok: true,
        args: json!({"url":url, "page":page}),
        result: json!({"kind":"web_document", "url":url, "page":page, "text":text}),
        ..Default::default()
    }
}

#[test]
fn online_pdf_uses_the_linked_document_and_its_physical_page() {
    let url = "https://example.org/annual.pdf";
    let mut r = base("2025年营业收入多少？");
    r.evidence
        .push(online_page(url, 22, "2025年营业收入100万元"));
    let answer = format!("2025年营业收入100万元，见[年报]({url})第22页。");
    let checked = clean(&r, &answer);
    clean(&r, &answer.replace("[年报]", "[年报.pdf]"));
    assert!(!checked.can_skip_llm_audit, "{checked:?}");
    assert!(checked
        .content_anchors
        .contains(&format!("web-page:{url}#22")));
    assert!(checked.content_anchors.contains(&format!("url:{url}")));
    assert!(checked
        .matched_anchors
        .iter()
        .any(|f| f.file == url && f.locator == "p22"));
    let mut other = doc("其他文件.pdf", 33, "2025年营业收入200万元");
    r.materials.append(&mut other.materials);
    r.previous_evidence.append(&mut other.evidence);
    rejects(&r, &answer.replace("第22页", "第33页"), Code::UnreadPage);
    rejects(&r, &format!("第33页，见[年报]({url})。"), Code::UnreadPage);
    rejects(&r, &format!("见 {url} 第33页。"), Code::UnreadPage);
    rejects(
        &r,
        &format!("|出处|\n|---|\n|[年报]({url})第33页|"),
        Code::UnreadPage,
    );
    rejects(&r, &format!("见[年报]({url})第22-23页。"), Code::UnreadPage);
    r.evidence
        .push(online_page(url, 23, "2025年营业成本70万元"));
    clean(&r, &format!("见[年报]({url})第22-23页。"));
    clean(
        &r,
        &format!("见[年报]({url})第22页。另见其他文件.pdf 第33页。"),
    );
}

#[test]
fn unrelated_receipts_cannot_supply_a_linked_pdf_number_or_page() {
    let source = "https://example.org/first.pdf";
    let other = "https://example.org/second.pdf";
    let mut r = doc("其他文件.pdf", 22, "2025年营业收入200万元");
    r.evidence
        .push(online_page(source, 22, "2025年营业收入100万元"));
    r.evidence
        .push(online_page(other, 22, "2025年营业收入200万元"));
    let draft = format!("2025年营业收入200万元，见[第一份年报]({source})第22页。");
    rejects(&r, &draft, Code::EvidenceMismatch);
    clean(&r, &draft.replace(source, other));
    let attached = "2025年营业收入200万元，见其他文件.pdf 第22页。";
    clean(&r, &format!("[第一份年报]({source})第22页，{attached}"));
    rejects(&r, "年报第22页。", Code::UnreadPage);
    for mut invalid in [
        online_page(source, 22, "收入100万元"),
        online_page(source, 23, "收入100万元"),
    ] {
        if invalid.args["page"] == 22 {
            invalid.partial = true;
        } else {
            invalid.result["page"] = 22.into();
        }
        r.evidence[1] = invalid;
        rejects(&r, &draft, Code::UnreadPage);
    }
}

#[test]
fn same_scenario_headline_must_match_the_calculation() {
    let r = base("销量增加、单价下降，计算毛利额增长和新毛利率");
    let body="**结论：毛利额增28.75%，新毛利率20%。**\n\n- 毛利额：（0.12×1.25）÷0.2−1＝**−25.00%**\n- 新毛利率：0.12÷0.8＝**15.00%**";
    let report = check(&r, body);
    for label in ["毛利额增速", "新毛利率"] {
        assert!(
            report
                .blocking_issues
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch && f.claim.contains(label)),
            "{report:?}"
        );
    }
    clean(
        &r,
        &body
            .replace("增28.75%", "下降25%")
            .replace("率20%", "率15%"),
    );
    clean(&r, "新毛利率约13%。\n\n新毛利率：0.133×100%=13.30%。");
    clean(&r, "情景A新毛利率30%。\n\n情景B新毛利率：0.12÷0.8＝15%。");
    clean(
        &r,
        "原答毛利额增长40%是错误的。\n\n毛利额增速：8÷10−1＝−20%。",
    );
    let portfolio = base("已知相关系数和年化波动，请算组合波动率");
    rejects(
        &portfolio,
        "组合波动率为5%。\n\n组合波动率=√0.04=20%。",
        Code::ArithmeticMismatch,
    );
}

#[test]
fn missing_page_recovery_requires_unambiguous_local_binding() {
    let mut r = doc("alpha.pdf", 1, "已披露收入");
    let page = check(&r, "查阅 alpha.pdf 物理页1至3。");
    assert_eq!(
        page.missing_pages.into_iter().collect::<Vec<_>>(),
        vec![("alpha.pdf".into(), 2), ("alpha.pdf".into(), 3)]
    );
    assert!(
        check(&r, "[外部报告](https://example.com/else.pdf) 物理页3。")
            .missing_pages
            .is_empty()
    );
    r.materials.insert(
        "second.pdf".into(),
        Material {
            version: 1,
            sha256: "other".into(),
        },
    );
    assert!(check(&r, "另见物理页3。").missing_pages.is_empty());
    assert!(check(&r, "另见 second.pdf 物理页3。")
        .missing_pages
        .contains(&("second.pdf".into(), 3)));
}

#[test]
fn inventory_provision_and_wrapped_gross_balance_are_separate() {
    for (sheet,body) in [
        ("於2024年12月31日，貴集團的總存貨結餘為人民幣1,556百     • We evaluated internal controls\n   萬元，並計提存貨減值準備人民幣32百萬元。","总存货15.56亿元，存货减值准备0.32亿元（物理页8）。"),
        ("存货余额为人民幣890百\n万元，已计提存货跌价准备7百万元。","存货8.90亿元，存货跌价准备0.07亿元（第8页）。")
    ]{
        let r=doc("发行人.pdf",8,sheet);
        let good=clean(&r,body);
        assert!(good.verified_facts.is_empty());
        assert!(good.matched_anchors.iter().all(|f|f.period.is_none()&&f.metric.is_empty()));
        let swapped=clean(&r,"总存货0.07亿元（第8页）。");
        assert!(swapped.verified_facts.is_empty() && swapped.matched_anchors.is_empty());
        assert!(!swapped.can_skip_llm_audit);
    }
}
#[test]
fn unique_local_issuer_alias_is_nearer_than_an_earlier_peer() {
    let mut r = doc("南方飞燕_年报.pdf", 9, "本年经营稳健");
    let other = doc("鸿雁_年报.pdf", 14, "举措");
    r.materials.extend(other.materials);
    r.evidence.extend(other.evidence);
    let v = clean(&r, "鸿雁和飞燕的口径不同（飞燕p9；鸿雁p14）。");
    assert!(v.content_anchors.contains("page:南方飞燕_年报.pdf#9"));
    let extra = doc("北方飞燕_年报.pdf", 9, "其他");
    r.materials.extend(extra.materials);
    r.evidence.extend(extra.evidence);
    rejects(&r, "见（飞燕p9）。", Code::UnreadPage);
}

#[test]
fn resolve_a_list_of_pages_against_one_file_and_ignore_issue_numbers() {
    let mut r = doc("研究摘要.pdf", 1, "该页存在");
    for (file, page) in [("监管原文.pdf", 1), ("监管原文.pdf", 9)] {
        let other = doc(file, page, "原文内容");
        r.materials.extend(other.materials);
        r.evidence.extend(other.evidence);
    }
    let both = clean(&r, "根据文件 p1、p.9所述，需核对生效日。");
    assert!(both.content_anchors.contains("page:监管原文.pdf#1"));
    assert!(!both.content_anchors.contains("page:研究摘要.pdf#1"));
    let numbered = clean(&r, "详见监管原文公告2023-106页9。");
    assert!(numbered.content_anchors.contains("page:监管原文.pdf#9"));
    rejects(&r, "见监管原文公告2023-106页5。", Code::UnreadPage);
    rejects(&r, "详见 p1。", Code::UnreadPage);
}

#[test]
fn capacity_recomputes_only_an_explicit_single_bridge() {
    let r = base("名义产能增10%，利用率从75%降到60%，合格率由80%升至90%，求合格产出同比。");
    rejects(
        &r,
        "有效产出同比≈+2.17%，接近持平。\n\n后续更正为下降1.00%。",
        Code::ArithmeticMismatch,
    );
    clean(&r, "合格产出同比下降1.00%。合格产出不等于销量。");
    clean(&r, "原答称有效产出同比+17%是错误的。有效产出同比−1%。");
    let r = base("产能下降5%，开工率50%→60%，良率90%→90%，计算合格产出增幅。");
    clean(&r, "有效产出增长14%。");
    rejects(
        &r,
        "有效产出增速是未知数。合格产出增幅为13%。",
        Code::ArithmeticMismatch,
    );
    for q in [
        "产能增10%，利用率60%→70%，良率升至90%。",
        "两组产能增10%，利用率60%→70%，良率80%→90%。",
        "产能增10%，利用率60%→70%，利用率60%→65%，良率80%→90%。",
    ] {
        assert!(pe_verify::explicit_capacity(q).is_none());
    }
}

#[test]
fn existing_amounts_for_shortening_require_the_whole_visible_number() {
    let original = "利润率−12.75%，收入245万元，在[附件](https://example.org/12345)的第22页。";
    assert!(pe_verify::has_displayed_number(original, "245万元"));
    for claim in ["45万元", "12.75%", "245亿元", "12345", "22"] {
        assert!(!pe_verify::has_displayed_number(original, claim), "{claim}");
    }
}

#[test]
fn page_list_is_resolved_once_without_losing_range_or_issuer_checks() {
    let mut r = doc("海棠_年度报告.pdf", 3, "本年");
    for (name, p) in [
        ("海棠_年度报告.pdf", 9),
        ("蓝莓_年度报告.pdf", 9),
        ("蓝莓_年度报告.pdf", 11),
    ] {
        let peer = doc(name, p, "同页码");
        r.materials.extend(peer.materials);
        r.evidence.extend(peer.evidence);
    }
    let v = clean(&r, "据原文 p.3、p.9。另见蓝莓 p.11、p.9。");
    for s in [
        "page:海棠_年度报告.pdf#3",
        "page:海棠_年度报告.pdf#9",
        "page:蓝莓_年度报告.pdf#9",
        "page:蓝莓_年度报告.pdf#11",
    ] {
        assert!(v.content_anchors.contains(s), "{:?}", v.content_anchors);
    }
    for text in [
        "据原文 p.9。",
        "见海棠 p.3、p.9-10。",
        "海棠 p.3、p.11。",
        "见蓝莓 p.3、p.9。",
    ] {
        rejects(&r, text, Code::UnreadPage);
    }
}

#[test]
fn remaining_amounts_with_an_omitted_noun_require_matching_operands() {
    let mut r = base("请总结待核余额。");
    r.prior_questions = vec![
        "虚构公司应收从26增至48，存货从18增至39。".into(),
        "应收中17已到账。存货中12滞销。".into(),
    ];
    clean(
        &r,
        "17为应收金额非17笔。剩余应收31。存货39中12滞销，剩余27待核。",
    );
    for text in [
        "存货39中12滞销，剩余26待核。",
        "存货39中12滞销，剩余27万元待核。",
    ] {
        review_only(&r, &format!("剩余应收31。{text}"), Code::AccountingError);
    }
    // The question fixes the operands, but does not prove the subject of
    // an elided phrase. These remain review items, not arithmetic failures.
    for text in [
        "应收39中12滞销，剩余27待核。",
        "存货40中12滞销，剩余27待核。",
        "存货39中11滞销，剩余27待核。",
    ] {
        review_only(&r, &format!("剩余应收31。{text}"), Code::AccountingError);
    }
    review_only(
        &r,
        "17笔应收已到账。剩余应收31。剩余存货27。",
        Code::InventedPremiseOrUnit,
    );
}

fn typed_calc(mut inputs: serde_json::Value) -> Receipt {
    let args = inputs.clone();
    let mut result = json!({});
    if let Some(baseline) = inputs.as_object_mut().unwrap().remove("baseline") {
        result["baseline"] = baseline;
    }
    result["inputs"] = inputs;
    Receipt {
        name: "scenario_calc".into(),
        args,
        result,
        ok: true,
        ..Default::default()
    }
}

#[test]
fn rounded_ev_bridge_requires_the_same_two_present_values_and_current_inputs() {
    let mut r = base("折现率8%，企业自由现金流47，显式期两年不增长，永续增长2%。计算企业价值。");
    let receipt = typed_calc(
        json!({"kind":"dcf","fcff":47,"years":2,"growth_pct":0,"discount_pct":8,
        "terminal_pct":2,"shares":10,"net_debt":5}),
    );
    let answer = "企业价值=83.81+685.01=768.83。";
    rejects(&r, answer, Code::ArithmeticMismatch);
    r.evidence = vec![receipt.clone()];
    let ok = clean(&r, answer);
    assert!(
        !ok.can_skip_llm_audit
            && ok
                .warnings
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch)
    );
    let prepared = pe_verify::PreparedVerification::new(&r).verify(answer, None, false);
    assert!(prepared.blocking_issues.is_empty());
    for bad in [
        "企业价值=83.81+685.01=768.84。",
        "企业价值=83.82+685.02=768.83。",
        "成本=83.81+685.01=768.83。",
        "企业价值=83.81+685.01=768.83%。",
    ] {
        rejects(&r, bad, Code::ArithmeticMismatch);
    }
    r.evidence[0].result["inputs"]["fcff"] = json!(80);
    rejects(&r, answer, Code::ArithmeticMismatch);
    r.evidence = vec![receipt];
    r.evidence[0].partial = true;
    rejects(&r, answer, Code::ArithmeticMismatch);
}

#[test]
fn compare_volatility_with_original_inputs_not_a_later_negative_correlation() {
    let original = json!({"kind":"portfolio","correlation":1,"weight_a_pct":50,
        "return_a_pct":3,"return_b_pct":7,"volatility_a_pct":10,"volatility_b_pct":20});
    let mut alternative = original.clone();
    alternative["correlation"] = json!(-1);
    alternative["baseline"] = original.clone();
    let mut current = original.clone();
    current["volatility_a_pct"] = json!(60);
    current["baseline"] = original.clone();
    let mut r = base("计算新组合波动率，与最初情景比较。");
    r.previous_evidence = vec![typed_calc(original), typed_calc(alternative)];
    r.evidence = vec![typed_calc(current)];
    let wrong = "组合波动率40%。较最初情景（相关系数为−1，5%）升高35个百分点。";
    let right = "组合波动率40%。较最初情景15%升高25个百分点。";
    rejects(&r, wrong, Code::ArithmeticMismatch);
    let checked = pe_verify::PreparedVerification::new(&r).verify(wrong, Some(400), false);
    assert!(checked
        .blocking_issues
        .iter()
        .any(|f| f.correction.contains("25.00")));
    for text in [
        right,
        "波动率40%，较原组合升25个百分点。较上轮情景升35个百分点。",
        "波动率40%。相比原组合，资产A的波动率提高50个百分点。",
        "波动率40%，较原情景，权重增加了35个百分点。",
    ] {
        clean(&r, text);
    }
    for (q, rho) in [("与原始组合对比", 1), ("与上一轮情景对比", -1)] {
        let selected = pe_verify::comparison_base(q, &r.previous_evidence, "portfolio").unwrap();
        assert_eq!(json!(selected)["correlation"], rho.to_string());
    }
    for q in [
        "与原情景和上轮情景分别对比",
        "另一个组合与原组合",
        "更正原组合假设",
        "只重算",
    ] {
        assert!(pe_verify::comparison_base(q, &r.previous_evidence, "portfolio").is_none());
    }
    assert!(pe_verify::comparison_base("与原情景比较", &r.previous_evidence, "dcf").is_none());
    let mut candidate = r.evidence[0].args.clone();
    candidate["baseline"] = r.previous_evidence[1].result["inputs"].clone();
    pe_verify::bind_comparison(&r.question, &r.previous_evidence, &mut candidate);
    assert_eq!(candidate["baseline"]["correlation"], "1");
    candidate["baseline"]["correlation"] = json!(0.25);
    pe_verify::bind_comparison(&r.question, &r.previous_evidence, &mut candidate);
    assert_eq!(candidate["baseline"]["correlation"], 0.25);
    r.previous_evidence[0].ok = false;
    clean(&r, wrong);
    r.previous_evidence[0].ok = true;
    r.evidence[0].args["volatility_a_pct"] = json!(10);
    r.evidence[0].result["inputs"]["volatility_a_pct"] = json!(10);
    clean(&r, "压力波动率40%；原情景15%，升高25个百分点。");
}

#[test]
fn battery_share_needs_the_same_flow_on_both_sides() {
    let mut r = doc(
        "公告.pdf",
        1,
        "动力电池系统销量36GWh，市场装机量180GWh，同一市场出货量225GWh。",
    );
    r.question = "讨论电池市场份额".into();
    for text in [
        "市占率36GWh÷180GWh=20%。",
        "份额20%（36/180GWh），需要再核实。",
    ] {
        review_only(&r, text, Code::AccountingError);
    }
    for text in [
        "不得用销量和装机量的比值作为份额。",
        "不能用36GWh÷180GWh=20%说明装机份额。",
        "按出货量算36GWh÷225GWh=16%。",
    ] {
        assert!(!check(&r, text)
            .blocking_issues
            .iter()
            .any(|i| i.code == Code::AccountingError));
    }
    let old = r.evidence[0].clone();
    r.evidence[0].partial = true;
    assert!(!check(&r, "市占率36GWh÷180GWh=20%。")
        .blocking_issues
        .iter()
        .any(|i| i.code == Code::AccountingError));
    r.evidence.clear();
    r.previous_evidence.push(old);
    review_only(&r, "市占率36GWh÷180GWh=20%。", Code::AccountingError);
    r.question += "另一市场装机量36GWh。";
    assert!(!check(&r, "市占率36GWh÷180GWh=20%。")
        .blocking_issues
        .iter()
        .any(|i| i.code == Code::AccountingError));
}

#[test]
fn changes_in_stock_do_not_reconcile_receipts_from_customers() {
    let mut r = base("销售收现能否算出？");
    r.prior_questions
        .push("收入95，应收账款12→24，存货11→18。".into());
    for text in [
        "销售收现=95−(24−12)−(18−11)=76。",
        "销售收现≈收入-应收变化额-存货增加额。",
    ] {
        review_only(&r, text, Code::AccountingError);
    }
    for text in [
        "销售收现不能按收入减去存货增加额计算。",
        "经营现金流=95−(24−12)−(18−11)=76。",
        "假设无其他影响，销售收现=95−(24−12)=83。",
        "撤回销售收现=95−(24−12)−(18−11)=76的推算。",
    ] {
        assert!(!check(&r, text)
            .blocking_issues
            .iter()
            .any(|i| i.code == Code::AccountingError));
    }
    r.prior_questions.clear();
    assert!(!check(&r, "销售收现=95−(24−12)−(18−11)=76。")
        .blocking_issues
        .iter()
        .any(|i| i.code == Code::AccountingError));
}

#[test]
fn realized_return_uses_the_users_weights_even_if_the_wrong_equation_adds_up() {
    let mut r = base("负相关能保证组合不亏损吗？给一个不矛盾的亏损情景，不把预期收益当实现收益。");
    r.prior_questions = vec![
        "虚构组合A、B各50%，预期收益10%、6%，年波动20%、10%，相关系数0.5。".into(),
        "只改相关系数为-0.5。".into(),
    ];
    let wrong="设A年收益为－20%、B为+6%，组合实现收益=0.5×0.5×(−20%)+0.5×6%，即0.25×(−20%)+0.5×6%=−2.00%，与题设相关性无冲突。";
    let v = check(&r, wrong);
    assert!(
        v.blocking_issues
            .iter()
            .any(|f| f.code == Code::ArithmeticMismatch && f.correction.contains("-7.00%")),
        "{:?}",
        v.blocking_issues
    );
    clean(
        &r,
        "设 A 为 -20%、B 为 +6%，各占 50%，实现收益 = 0.5×(-20%) + 0.5×6% = -7.00%。",
    );
    clean(
        &r,
        "A 跌30%、B 跌10%，等权组合收益=0.5×(-30%)+0.5×(-10%)=-20.00%。",
    );
    rejects(
        &r,
        "A 跌30%、B 跌10%，等权组合收益为-15%。",
        Code::ArithmeticMismatch,
    );
    r.prior_questions = vec!["组合 A 权重为 60%，B 权重为 40%。".into()];
    rejects(
        &r,
        "A=-20%、B=+6%，组合实现收益=-7%。",
        Code::ArithmeticMismatch,
    );
    clean(&r, "A=-20%、B=+6%，组合实现收益=-9.60%。");
    clean(&r, "A=-20%、B=+6%，组合实现收益为-7%是错误的。");
    r.prior_questions.push("另一次调仓，权重未知。".into());
    clean(&r, "A=-20%、B=+6%，组合实现收益=-7%。");
    r.prior_questions.clear();
    clean(&r, "A=-20%、B=+6%，组合实现收益=-7%。");
}

#[test]
fn price_volume_and_cost_have_distinct_denominators() {
    let q="压力情景，储能销量增30%、单价降20%，单位成本不变，原毛利率30%。计算收入、毛利额、毛利率变化。";
    let r = base(q);
    assert!(pe_verify::explicit_margin(q).is_some());
    let shipment = "出货增30%，单价降20%，单位成本不变，基期毛利率30%。毛利率下降几个百分点？";
    assert!(pe_verify::explicit_margin(shipment).is_some());
    rejects(
        &base(shipment),
        "毛利率下降6个百分点。",
        Code::ArithmeticMismatch,
    );
    clean(
        &r,
        "收入+4.00%，毛利额−56.67%，新毛利率12.50%，毛利率下降17.50个百分点。",
    );
    clean(
        &r,
        "基期收入100，原毛利率30%，毛利额30。单位毛利额下降66.67%，新毛利率为12.5%。",
    );
    clean(&r, "若成本下降，毛利额增速可达20%。不能说收入增长30%。");
    for answer in [
        "收入增加10%。",
        "毛利额增长20.00%。",
        "毛利率降6个百分点。",
        "新毛利率=24%。",
    ] {
        rejects(&r, answer, Code::ArithmeticMismatch);
    }
    for q in [
        "销量增30%，单价降20%，总成本不变，原毛利率30%。",
        "销量增30%，单价降20%，原毛利率30%。",
        "销量增30%，单价降20%，单位成本不变，毛利率未知。",
        "销量增30%，单价降20%，单位成本不变，基期毛利率30%，另一种销量增12%。",
        "销量降至30%，单价降20%，单位成本不变，原毛利率30%。",
        "销量增30%，单价降100%，单位成本不变，原毛利率30%。",
    ] {
        assert!(pe_verify::explicit_margin(q).is_none(), "{q}");
    }
    let q =
        "销售量下降10%，售价上涨10%，单位成本减少20%，原毛利率为25%。计算收入、毛利额和毛利率。";
    let r = base(q);
    clean(
        &r,
        "收入下降1.00%，毛利额增长80.00%，新毛利率45.45%，毛利率上升20.45个百分点。",
    );
    rejects(&r, "毛利额增长40%。", Code::ArithmeticMismatch);
}

#[test]
fn quarter_table_needs_the_matching_header_and_cannot_support_an_annual_claim() {
    let head="示例公司2024 年度报告全文\n分季度主要财务指标\n单位：元\n第一季度 第二季度 第三季度 第四季度\n营业收入  500 400 300 200";
    let body="示例公司2024 年度报告全文\n归属于上市公司股东的净\n  14,045,140,540.62  5,011,688,988.25  5,873,953,027.68  6,922,389,977.43\n利润\n上述财务指标或其加总数是否与公司已披露季度报告、半年度报告相关财务指标存在重大差异";
    let mut r = doc("示例.pdf", 8, body);
    assert!(pe_verify::evidence::quarterly_continuation(body));
    let prev = doc("示例.pdf", 7, head).evidence.remove(0);
    r.previous_evidence.push(prev);
    for text in [
        "2024年归母净利润为140.45亿元（示例.pdf p.8）。",
        "年度归母净利140.45亿（示例.pdf p.8）。",
    ] {
        review_only(&r, text, Code::ColumnMismatch);
    }
    let report = clean(&r, "2024年第一季度归母净利润为140.45亿元（示例.pdf p.8）。");
    assert!(!report.can_skip_llm_audit);
    assert!(report.verified_facts.is_empty());
    let packet = json!(review_packet::audit_packet(&r, None, &[]));
    assert_eq!(packet["previous_evidence"][0]["result"]["text"], head);
    assert_eq!(packet["evidence"][0]["result"]["text"], body);
    clean(&r, "不能将140.45亿元当作年度归母净利润（示例.pdf p.8）。");
    let mut invalid = r.clone();
    invalid.previous_evidence[0].result["sha256"] = json!("different");
    let packet = serde_json::to_value(review_packet::audit_packet(&invalid, None, &[])).unwrap();
    assert!(!packet["disclosure_index"].to_string().contains("第一季度"));
    assert_eq!(packet["disclosure_index"], json!([]));
    let single = doc("示例.pdf", 1, head);
    review_only(
        &single,
        "2024年全年营业收入为500元（示例.pdf p.1）。",
        Code::ColumnMismatch,
    );
    clean(&single, "2024年第一季度营业收入为500元（示例.pdf p.1）。");
}

#[test]
fn segment_margin_columns_use_signed_yoy_changes_from_the_bound_annual_table() {
    let mut r = doc(
        "制造年报.pdf",
        19,
        "甲公司2023 年年度报告全文
    营业收入比上 营业成本比上 毛利率比上年
    营业收入 营业成本 毛利率
    年同期增减 年同期增减 同期增减
    分产品
    机电系统 1,000.00 630.00 37.00% 2.00% 3.00% 4.13%
    制冷系统 600.00 480.00 20.00% 3.00% 4.00% -1.24%",
    );
    r.question = "管理层提到降价，应该如何验证？".into();
    r.prior_questions = vec!["机电毛利率高吗？".into(), "虚构情景，制冷成本下降。".into()];
    r.previous_evidence = std::mem::take(&mut r.evidence);
    assert_eq!(pe_verify::segment_margins(&r).len(), 2);
    for wrong in [
        "毛利率升14.13pct，不能区分原因。",
        "机电毛利率为4.13%。",
        "制冷系统毛利率提高1.24个百分点。",
        "制冷毛利率降至18%。",
        "机电毛利率同比下降4.13个百分点。",
    ] {
        review_only(&r, wrong, Code::ColumnMismatch);
        let check = pe_verify::PreparedVerification::new(&r).verify(wrong, None, false);
        assert!(check
            .warnings
            .iter()
            .any(|f| f.code == Code::ColumnMismatch));
        assert!(check.verified_facts.is_empty());
    }
    for ok in [
        "毛利率升4.1pct。",
        "制冷系统毛利率20%，制冷系统毛利率同比下降1.24个百分点。",
        "机电系统毛利率为37%。",
        "机电毛利率为37%，若明年毛利率降至29%，需重新评估。",
        "制冷毛利率同比-1.24pct。",
        "集团毛利率为39%。",
        "海外收入2亿元，毛利率30%。",
        "海外收入2亿元，毛利率40%，国内毛利率38%。",
        "机电毛利率不是14.13%。",
        "2022年机电毛利率为32.87%。",
    ] {
        clean(&r, ok);
    }
    let mut multi = r.clone();
    multi.materials.insert(
        "另一家公司.pdf".to_owned(),
        r.materials["制造年报.pdf"].clone(),
    );
    let answer = "乙公司机电毛利率提升2.24个百分点。";
    clean(&multi, answer);
    assert!(pe_verify::PreparedVerification::new(&multi)
        .verify(answer, None, false)
        .blocking_issues
        .is_empty());
    let mut conflict = r.previous_evidence[0].clone();
    conflict.result["text"] = json!(conflict.result["text"]
        .as_str()
        .unwrap()
        .replace("4.13%", "9.21%"));
    r.previous_evidence.push(conflict);
    clean(&r, "机电毛利率提高9.21个百分点。");
    r.previous_evidence.pop();
    r.previous_evidence[0].partial = true;
    assert!(pe_verify::segment_margins(&r).is_empty());
    r.previous_evidence[0].partial = false;
    r.previous_evidence[0].result["sha256"] = json!("stale");
    assert!(pe_verify::segment_margins(&r).is_empty());
}

#[test]
fn do_not_subtract_price_and_cost_percentage_changes_as_margin_points() {
    let r = base("为什么会降价？");
    rejects(
        &r,
        "系统单价降幅−单位成本降幅=毛利率变动。",
        Code::AccountingError,
    );
    rejects(
        &r,
        "单位成本降幅-售价降幅等于毛利率变化。",
        Code::AccountingError,
    );
    clean(&r, "单价降幅−单位成本降幅=毛利率变动，这个公式不成立。");
    clean(
        &r,
        "毛利率变动要用新毛利率减去原毛利率，需核对产品组合变化。",
    );
}

#[test]
fn supplied_risk_levels_and_stress_are_recalculated_from_user_premises() {
    let first =
        "虚构组合A、B各50%，预期年收益4%、8%，年波动10%、20%，相关系数0。计算组合收益和波动率。";
    let mut r = base(first);
    assert!(pe_verify::explicit_portfolio(&r).is_some());
    clean(&r, "组合预期收益率6.00%，组合波动率11.18%。");
    rejects(&r, "组合预期收益率4%。", Code::ArithmeticMismatch);
    rejects(&r, "组合波动率15%。", Code::ArithmeticMismatch);
    clean(&r, "若权重改变，组合波动率15%也可能出现。");
    r.prior_questions.push(first.into());
    r.question = "仅改相关系数为−1，重算波动率。".into();
    clean(&r, "组合波动率降至5.00%。原组合波动率11.18%。");
    rejects(&r, "组合波动率为11.18%。", Code::ArithmeticMismatch);
    r.prior_questions.push(r.question.clone());
    r.question =
        "压力期相关系数升至1，两资产波动率都翻倍，权重不变。算压力波动率，与原情景比较。".into();
    let (now, base) = pe_verify::explicit_portfolio(&r).unwrap();
    let value = |s: pe_core::scenario::Scenario| {
        s.calculate()
            .unwrap()
            .value("volatility_pct")
            .unwrap()
            .round_dp(2)
    };
    assert_eq!(value(now), pe_core::Decimal::from(30));
    assert_eq!(value(base.unwrap()), pe_core::Decimal::new(1118, 2));
    clean(&r, "压力波动率30%，较原情景升高18.82个百分点。");
    rejects(&r, "压力波动率35%。", Code::ArithmeticMismatch);
    rejects(
        &r,
        "压力波动率30%，较原情景升高25个百分点。",
        Code::ArithmeticMismatch,
    );
    r.prior_questions.push("调仓后，A权重80%。".into());
    assert!(pe_verify::explicit_portfolio(&r).is_none());
    for q in [
        first.replace("各50%", "各40%"),
        first.replace("相关系数0", "相关系数20%"),
        first.replace("相关系数0", "相关系数0至1"),
        first.replace("10%、20%", "10%"),
    ] {
        assert!(pe_verify::explicit_portfolio(&VerifyRequest {
            question: q,
            ..Default::default()
        })
        .is_none());
    }
}

#[test]
fn model_extracted_dcf_inputs_cannot_silently_approve_a_different_headline() {
    let mut r = base("按年末现金流测算企业价值、每股价值。");
    r.evidence.push(typed_calc(
        json!({"kind":"dcf","fcff":47,"years":2,"growth_pct":0,
        "discount_pct":8,"terminal_pct":2,"shares":10,"net_debt":5}),
    ));
    let report = check(&r, "企业价值768.83，每股价值80.00。");
    assert!(report
        .warnings
        .iter()
        .any(|a| a.code == Code::ArithmeticMismatch && a.correction.contains("76.38")));
    assert!(!report.can_skip_llm_audit);
    let ok = clean(
        &r,
        "企业价值768.83，每股价值76.38。若参数变化，每股价值80.00。",
    );
    assert!(!ok
        .warnings
        .iter()
        .any(|a| a.code == Code::ArithmeticMismatch));
}

#[test]
fn report_names_require_one_issuer_and_matching_year_even_if_only_one_page_was_read() {
    let mut r = doc("南方飞燕_2024年年度报告.pdf", 13, "原文");
    let other = doc("鸿雁_2024年年度报告.pdf", 13, "其他内容");
    r.materials.extend(other.materials);
    r.evidence.extend(other.evidence);
    for cite in [
        "飞燕年报p.13",
        "《飞燕年度報告》p.13",
        "飞燕 2024 年年报第13页",
        "南方飞燕2024年年度报告p13",
    ] {
        let v = clean(&r, cite);
        assert!(
            v.content_anchors
                .contains("page:南方飞燕_2024年年度报告.pdf#13"),
            "{cite}"
        );
    }
    rejects(&r, "飞燕2023年报p.13", Code::UnreadPage);
    r.materials
        .extend(doc("南方飞燕_2023年年度报告.pdf", 3, "旧年报").materials);
    for cite in ["飞燕年报p.13", "南方飞燕年报p.13", "南方飞燕2023年报p.13"] {
        rejects(&r, cite, Code::UnreadPage);
    }
    clean(&r, "南方飞燕_2024年年度报告.pdf p.13");
    clean(&r, "飞燕2024年报p.13");
    r.materials
        .extend(doc("北方飞燕_2024年年度报告.pdf", 3, "其他公司").materials);
    rejects(&r, "飞燕2024年报p.13", Code::UnreadPage);
    clean(&r, "南方飞燕2024年报p.13");
}

#[test]
fn segment_page_break_binds_to_its_own_file_version_period_and_header() {
    let head = "某公司2025 年年度报告全文\n 营业收入比上 营业成本比上 毛利率比上年\n 项目 营业收入 营业成本 毛利率\n 年同期增减 年同期增减 同期增减\n分业务\n19";
    let body = "某公司2025 年年度报告全文\n机电及器材\n1000 450 55% 1% 3% 5%\n制造业\n分产品\n冰箱系统 1000 620 38% 1% 2% -3.20%";
    let mut r = doc("甲年报.pdf", 20, body);
    assert!(pe_verify::segment_margins(&r).is_empty());
    assert!(!pe_verify::segment_header_at_end(&format!(
        "{head}\n冰箱系统 1000 620 38% 1% 2% -3.20%"
    )));
    for bad in [
        doc("乙年报.pdf", 19, head),
        doc("甲年报.pdf", 18, head),
        doc("甲年报.pdf", 19, &head.replace("2025", "2024")),
    ] {
        r.previous_evidence = bad.evidence;
        assert!(pe_verify::segment_margins(&r).is_empty());
    }
    r.previous_evidence = doc("甲年报.pdf", 19, head).evidence;
    let rows = serde_json::to_value(pe_verify::segment_margins(&r)).unwrap();
    assert_eq!(rows[0]["page"], 20);
    assert_eq!(rows[0]["header_page"], 19);
    clean(&r, "冰箱系统毛利率下降3.20个百分点（物理页19、20）。");
    let wrong = "冰箱系统毛利率为3.20%。";
    review_only(&r, wrong, Code::ColumnMismatch);
    let warning = check(&r, wrong);
    assert!(warning
        .warnings
        .iter()
        .any(|f| f.code == Code::ColumnMismatch
            && f.correction.contains("19")
            && f.correction.contains("20")));
    assert!(warning.verified_facts.is_empty());
    for (k, v) in [
        ("version", json!(3)),
        ("nextOffset", json!(9999)),
        ("sha256", json!("old")),
    ] {
        let mut stale = r.clone();
        stale.previous_evidence[0].result[k] = v;
        assert!(pe_verify::segment_margins(&stale).is_empty());
    }
}

#[test]
fn quarter_in_annual_report_prose_cannot_supply_yearly_free_cash_flow() {
    for cue in ["二零二四年第四季", "二〇二四年第4季", "2024年第四季度"] {
        let r = doc(
            "企业年报.pdf",
            15,
            &format!("2024 年年度报告\n於{cue}，本集團產生的自由現金流為人民幣36億元。"),
        );
        review_only(
            &r,
            "2024年全年自由现金流为36亿元（第15页）。",
            Code::ColumnMismatch,
        );
        clean(
            &r,
            "2024年第四季自由现金流为36亿元（第15页），全年需另取证。",
        );
        clean(&r, "2024Q4自由现金流为36亿元（第15页）。");
    }
}

#[test]
fn stock_scope_does_not_depend_on_one_model_phrasing() {
    let mut r = base("给出待核实事项和结论");
    r.prior_questions = vec![
        "应收28→47，存货15→31。".into(),
        "应收中17已核实且期后到账。".into(),
        "存货中9滞销，计提减值4。".into(),
    ];
    clean(&r, "回款风险与存货可变现净值仍需核对。");
    for s in [
        "待核实，应收余30，其余存货22。",
        "剩余30应收及22存货待核。存货剩余22。",
        "应收账款剩余30，存货待核22。计提后存货账面27。",
        "待核应收47-17=30，存货余22。",
    ] {
        clean(&r, s);
    }
    review_only(
        &r,
        "待核应收余30；计提后存货账面27。",
        Code::AccountingError,
    );
    review_only(&r, "应收余30，存货余27。", Code::AccountingError);
    // A stated equation is different from deciding what is still in scope.
    rejects(&r, "存货余额31-9=27。", Code::ArithmeticMismatch);
    r.prior_questions.push("应收中19已确认收回。".into());
    // Two different collections: no unique receivable lot, so do not guess.
    clean(&r, "其余存货22，回款需分批核实。");
    review_only(&r, "存货余27。", Code::AccountingError);
}

#[test]
fn deductibility_does_not_tell_when_cash_was_saved() {
    let r = base("减值可当期扣除，税率20%，影响经营现金流吗？");
    for s in [
        "若减值当期税务可扣除，应交税费减少2，经营现金流反而较不计减值多约2。需核实实际缴税时点。",
        "经营现金流比未计提减值少2。",
    ] {
        review_only(&r, s, Code::TaxCashTiming);
    }
    for s in [
        "若当期实际少缴税款2，经营现金流较不计减值多2。",
        "不能推断经营现金流较不计减值多2。",
        "经营现金流较去年同期多2，但实际缴税时点不明。",
    ] {
        clean(&r, s);
    }
}

#[test]
fn evaluate_the_written_variance_before_the_final_square_root() {
    let mut r = base("虚构组合A、B各50%，预期年收益10%、6%，年波动20%、10%，相关系数0.5。算组合预期收益与波动率，列公式。");
    for body in [
        "组合年波动率为约13.23%：σp=√(0.5²×20%²+0.5²×10%²+2×0.5×0.5×20%×10%)=√0.01750≈13.23%。",
        "σp = sqrt(0.01+0.04) = sqrt(0.0175) = 13.23%。",
    ] {
        rejects(&r, body, Code::ArithmeticMismatch);
    }
    clean(
        &r,
        "组合年波动率为约13.23%：σp=√(0.5²×20%²+0.5²×10%²+2×0.5×0.5×20%×10%×0.5)=√0.01750≈13.23%。",
    );
    clean(
        &r,
        "组合波动率=√（0.01＋0.0025＋0.005）=√（0.0175）≈13.23%。",
    );
    r.prior_questions.push(r.question);
    r.question = "只改相关系数为-0.5，重算组合波动率。".into();
    clean(
        &r,
        "组合波动率降至8.66%：σp=√(0.5²×20%²+0.5²×10%²+2×0.5×0.5×20%×10%×(-0.5))=√0.00750≈8.66%。",
    );
    r.prior_questions.push(r.question);
    r.question =
        "压力期相关系数升至1，两资产波动率都翻倍，权重不变。算压力波动率，与原情景比较。".into();
    let lead = "压力情景波动率为30.00%：两资产波动率翻倍至40%、20%。";
    rejects(&r,&format!("{lead}相对原情景（ρ=-0.5、波动率20%/10%，σp≈8.66%）上升21.34个百分点；相对ρ=0.5的原情景上升16.77个百分点。"),Code::ArithmeticMismatch);
    rejects(
        &r,
        &format!("{lead}相对原情景（σp≈8.66%）上升21.34个百分点。"),
        Code::ArithmeticMismatch,
    );
    rejects(
        &r,
        "原情景（ρ=−0.5）的波动率为8.66%。",
        Code::ArithmeticMismatch,
    );
    clean(
        &r,
        &format!("{lead}较原情景（ρ=0.5）上升16.77个百分点。较上一轮（ρ=-0.5）上升21.34个百分点。"),
    );
}

#[test]
fn explicit_wrapped_money_unit_overrides_preceding_table_scale() {
    let r=doc("制造公司.pdf",45,"单位：百万元\n表内利息收入 253\n於二零二二年第三季，經營活動所產生的現金流量淨額人民幣739 億\n\n元。");
    clean(&r, "第三季经营现金流净额739亿元（物理页45）。");
    review_only(
        &r,
        "第三季经营现金流净额7.39亿元（物理页45）。",
        Code::MagnitudeMismatch,
    );
    review_only(
        &r,
        "2022年全年经营现金流净额739亿元（物理页45）。",
        Code::ColumnMismatch,
    );
}

#[test]
fn risk_changes_allow_unequal_weights_and_other_scales_without_guessing() {
    let first = "组合A权重35%，B权重65%，预期年收益4%、9%，年波动13%、28%，相关系数0.2。";
    let mut r =
        base("相关系数调整为0.4，两项资产波动率均变为原来的1.6倍，仓位保持不变。与初始组合比较。");
    r.prior_questions = vec![first.into()];
    let result = |r: &VerifyRequest| {
        let (current, baseline) = pe_verify::explicit_portfolio(r).unwrap();
        assert_eq!(
            Some(baseline.unwrap()),
            Some(pe_verify::explicit_portfolio(&base(first)).unwrap().0)
        );
        let pe_core::scenario::Scenario::Portfolio {
            weight_a_pct,
            volatility_a_pct,
            volatility_b_pct,
            ..
        } = current
        else {
            panic!("portfolio")
        };
        assert_eq!(weight_a_pct, pe_core::Decimal::from(35));
        (
            volatility_a_pct.normalize().to_string(),
            volatility_b_pct.normalize().to_string(),
        )
    };
    assert_eq!(result(&r), ("20.8".into(), "44.8".into()));
    r.question = "相关系数降至-0.2，两者年波动率减半，配比不变。与原始组合相比如何？".into();
    assert_eq!(result(&r), ("6.5".into(), "14".into()));
    r.question = "ρ=0.47，其余假设不变，求组合波动率。".into();
    assert_eq!(result(&r), ("13".into(), "28".into()));
    for q in [
        "两者年波动率减半或翻倍，权重不变。相关系数降至0，与初始组合比较。",
        "仅调整相关系数为0.1或0.4，重算。",
        "相关系数变为0，A波动率减半，B加倍，与初始组合比较。",
        "调仓后两者波动率都减半，相关系数调整为0.3，权重不变，与原组合比较。",
    ] {
        r.question = q.into();
        assert!(pe_verify::explicit_portfolio(&r).is_none(), "{q}");
    }
}

#[test]
fn original_page_is_immutable_and_wrapped_labels_keep_numbers_and_page_indices() {
    let text = "海通 2021 年年度报告\n营业收入 营业成本 毛利率 毛利率比上年\n分产品\n机场旅客\n转运服务 800 600 25.00% 1% 2% 3%\n分地区\n南部（含\n600 300 50.00% 2% 2% -5%\n沿海）";
    let mut r = doc("物流样表.pdf", 64, text);
    r.evidence[0].result["wrapped_rows"] = json!([[3, 4, 5, true], [6, 7, 9, false]]);
    let v = &r.evidence[0].result;
    let aligned = pe_verify::aligned_page(text, v);
    assert_eq!(v["text"], text);
    assert_eq!(
        aligned.lines().nth(4).unwrap(),
        "机场旅客转运服务 800 600 25.00% 1% 2% 3%"
    );
    assert_eq!(
        aligned.lines().nth(7).unwrap(),
        "南部（含沿海） 600 300 50.00% 2% 2% -5%"
    );
    let rows = serde_json::to_value(pe_verify::segment_margins(&r)).unwrap();
    assert_eq!(rows[0]["segment"], "机场旅客转运服务");
    assert_eq!(rows[1]["segment"], "南部（含沿海）");
    assert_eq!(rows[1]["page"], 64);
    for layout in [
        json!([[3, 4, 5, true], [4, 5, 6, false]]),
        json!([[3, 1, 5, false]]),
        json!([[0, 1, 900, true]]),
        json!([["invalid"]]),
    ] {
        assert_eq!(
            pe_verify::aligned_page(text, &json!({"wrapped_rows":layout})),
            text
        );
    }
}

#[test]
fn independent_multiline_column_headers_need_the_same_period_and_order() {
    let table="运输公司2022年年度报告\n营业收入比上 营业成本比上 毛利率比上\n营业收入 营业成本 毛利率\n年同期增减 年同期增减 年同期增减\n分地区\n北区（含沿海） 600 300 50% 10% 5% 2%";
    let count = |s: &str| pe_verify::segment_margins(&doc("年报.pdf", 6, s)).len();
    assert_eq!(count(table), 1);
    assert_eq!(count(&table.replace("年同期增减", "季度增减")), 0);
    assert_eq!(
        count(&table.replace("年同期增减 年同期增减 年同期增减", "年同期增减 年同期增减")),
        0
    );
    assert_eq!(
        count(&table.replace("营业收入比上 营业成本比上", "营业成本比上 营业收入比上")),
        0
    );
}

#[test]
fn monetary_products_convert_from_the_stated_price_not_from_the_answer() {
    let q = base("图册每本47元，发出3200本，每本另有装订成本3元。");
    clean(&q, "货值47×3200=15.04万元。");
    clean(&q, "货值3200×47=150.4千元。");
    clean(&q, "货值47×3200÷10000=15.04万元。");
    clean(&q, "货值47×3200=150400元。");
    clean(&q, "净额(47-3)×3200=14.08万元。");
    for bad in [
        "47×3200=150400万元。",
        "47×3200=1.504万元。",
        "47×3200=15.04亿元。",
        "47×3200=15.04元。",
    ] {
        rejects(&q, bad, Code::ArithmeticMismatch);
    }
    let q = base("首批167套，每套23万元。");
    clean(&q, "订单金额167×23=0.3841亿元。");
    clean(&q, "订单金额167×23=38410000元。");
    rejects(&q, "订单金额167×23=3841亿元。", Code::ArithmeticMismatch);
    let q = base("抄录数值17与2300，无计量单位。");
    rejects(&q, "17×2300=3.91万元。", Code::ArithmeticMismatch);
}

#[test]
fn monetary_scales_respect_bound_receipts_and_do_not_certify_unknown_inputs() {
    let mut q = doc(
        "定价摘录.pdf",
        12,
        "基础费用每件43元，发货7500件。附加费每件2元，指数从0.04元变为0.12元。",
    );
    q.previous_evidence = std::mem::take(&mut q.evidence);
    clean(&q, "金额=43×7500+7500×(0.12/0.04)×2=36.75万元。");
    rejects(
        &q,
        "金额=43×7500+7500×(0.12/0.04)×2=36.57万元。",
        Code::ArithmeticMismatch,
    );
    unbound(&q, "试算=43×8910=38.313万元。");
    q.materials.get_mut("定价摘录.pdf").unwrap().version += 1;
    rejects(&q, "43×7500=32.25万元。", Code::ArithmeticMismatch);
}

#[test]
fn duplicate_scales_and_explicit_units_cannot_be_selected_to_fit_a_result() {
    let q = base("品种一单价23元，品种二单价23万元。数量均为450。");
    for answer in ["23×450=1.035万元。", "23×450=10350万元。"] {
        unbound(&q, answer);
        assert!(!check(&q, answer)
            .verified_facts
            .iter()
            .any(|f| f.kind == pe_verify::FactKind::VerifiedDerivedFact));
    }
    clean(&q, "23元×450=1.035万元。");
    clean(&q, "23万元×450=1.035亿元。");
    rejects(&q, "23万元×450=1.035万元。", Code::ArithmeticMismatch);
}

#[test]
fn equal_conversion_factors_and_real_quantities_are_not_interchangeable() {
    let q = base("购入1000台仪器，每台售价7.5千元。");
    clean(&q, "采购额7.5×1000=7500000元。");
    clean(&q, "采购额7.5千元×1000台=7500000元。");
    clean(&q, "采购额7.5×1000×1000=7500000元。");
    rejects(&q, "采购额7.5×1000=7500元。", Code::ArithmeticMismatch);
    rejects(
        &q,
        "采购额7.5千元×1000台=7500元。",
        Code::ArithmeticMismatch,
    );
    let q = base("服务费72000元，客户有10000人。");
    clean(&q, "人均72000÷10000=0.00072万元。");
    rejects(&q, "人均72000÷10000=7.2万元。", Code::ArithmeticMismatch);
    let q = base("购进21件，每件500元。");
    clean(&q, "采购额21件×500元÷10000=1.05万元。");
    rejects(
        &q,
        "采购额21件×500元÷10000=0.000105万元。",
        Code::ArithmeticMismatch,
    );
}

#[test]
fn line_links_only_target_the_bound_text_and_require_an_unbroken_read() {
    let mut r = base("请核对制度原文。");
    let source = |name: &str| Receipt {
        name: "text_read".into(),
        ok: true,
        args: json!({"file":name,"start":3,"count":4}),
        result: json!({"file":name,"version":1,"sha256":"original","lines":[
            {"line":3,"text":"餐补限工作日。"},{"line":4,"text":"节日另计。"},
            {"line":6,"text":"特殊情况另议。"}]}),
        ..Default::default()
    };
    let material = Material {
        version: 1,
        sha256: "original".into(),
    };
    r.materials.insert("制度.txt".into(), material.clone());
    r.previous_evidence.push(source("制度.txt"));
    for text in [
        "见制度.txt 第3—4行。",
        "依据 L3-L4。",
        "原文（L3–4）。",
        "《制度》第3–4行。",
    ] {
        let a = clean(&r, text);
        assert!(a.content_anchors.contains("line:制度.txt#L3–4"), "{text}");
    }
    let missing = check(&r, "详见制度.txt L3–6。");
    assert!(missing.missing_lines.contains(&("制度.txt".into(), 3, 4)));
    assert!(missing
        .blocking_issues
        .iter()
        .any(|f| f.code == Code::UnreadLine));
    assert!(missing.content_anchors.is_empty());
    for text in [
        "见《手册.txt》L3–4。",
        "见《旧制度.txt》L3–4。",
        "见《旧制度》第3–4行。",
        "《历史记录.xlsx》第3–4行。",
        "见《业绩.pdf》第3–4行。",
        "道路标记L3。",
        "表单!L3",
        "AXL3–4",
        "等级（L3级）",
        "预计L3–L6级渗透率上升。",
        "标准为L3–L4自动驾驶。",
        "见 https://example.com/L3–L4",
    ] {
        let result = check(&r, text);
        assert!(result.missing_lines.is_empty(), "{text}");
        assert!(
            !result
                .content_anchors
                .iter()
                .any(|a| a.starts_with("line:")),
            "{text}"
        );
    }
    r.materials.insert("乙.txt".into(), material);
    r.evidence.push(source("乙.txt"));
    assert!(clean(&r, "见 L3–L4。").content_anchors.is_empty());
    assert!(clean(&r, "见《制度》L3–L4。")
        .content_anchors
        .contains("line:制度.txt#L3–4"));
    assert!(clean(&r, "见《乙.txt》第3行。")
        .content_anchors
        .contains("line:乙.txt#L3"));
    r.evidence[0].partial = true;
    assert!(check(&r, "乙.txt L3–L4。").content_anchors.is_empty());
    r.evidence[0].partial = false;
    r.evidence[0].result["sha256"] = json!("old");
    assert!(check(&r, "乙.txt L3–L4。").content_anchors.is_empty());
}

#[test]
fn unrounded_intermediates_preserve_displayed_money_scales() {
    let q = base("总额45元，分成3份，取1份。");
    clean(&q, "比例=1/3≈0.33。实得45×0.33=15元。");
    rejects(
        &q,
        "比例=1/3≈0.33。实得45×0.33=15万元。",
        Code::ArithmeticMismatch,
    );
    let q = base("总额45万元，分成3份，取1份。");
    clean(&q, "比例=1/3≈0.33。实得45×0.33=150000元。");
    rejects(
        &q,
        "比例=1/3≈0.33。实得45×0.33=15元。",
        Code::ArithmeticMismatch,
    );
}

#[test]
fn stock_units_scale_both_sides_of_per_share_calculations() {
    let q = base("股权总额12亿元，已发行3000万股，发行价每股40元。");
    for s in [
        "每股12亿元÷3000万股=40元/股。",
        "每股12÷3000=40元。",
        "每股12亿元÷3000=40元。",
        "每股12÷3000万股=40元/股。",
        "筹资3000万股×40元/股=12亿元。",
        "筹资3000×40元/股=12亿元。",
        "筹资40×3000=12亿元。",
    ] {
        clean(&q, s);
    }
    for s in [
        "每股12亿元÷3000万股=4000元/股。",
        "每股12÷3000=0.004元。",
        "每股12亿元÷3000=400000元。",
        "每股12÷3000万股=0.004元/股。",
        "筹资3000万股×40元/股=1200亿元。",
        "筹资3000×40元/股=1200亿元。",
        "筹资40×3000=120000元。",
    ] {
        rejects(&q, s, Code::ArithmeticMismatch);
    }
}

#[test]
fn share_count_declaration_does_not_scale_people_or_leak_to_other_materials() {
    let q = doc(
        "利润分配.pdf",
        11,
        "金额单位为万元，股数单位为百万股。\n可分配金额9600万元，普通股12，获奖员工16人。",
    );
    clean(&q, "每股分配9600÷12=8元。员工人均9600÷16=600万元。");
    rejects(&q, "每股分配9600÷12=8000000元。", Code::ArithmeticMismatch);
    rejects(&q, "员工人均9600÷16=6元。", Code::ArithmeticMismatch);
    let q = base("股数单位为万股。普通股17，原有库存19件，单价4元。");
    clean(&q, "股款17×4=68万元。库存价值19×4=76元。");
    rejects(&q, "股款17×4=68元。", Code::ArithmeticMismatch);
}

#[test]
fn text_receipt_preserves_the_header_and_checks_explicit_assumed_shares_without_certifying_them() {
    let mut q = doc("认购说明.txt", 1, "");
    let src = &mut q.evidence[0];
    src.name = "text_read".into();
    src.args = json!({"file":"认购说明.txt","count":3});
    src.result = json!({"file":"认购说明.txt","version":2,"sha256":"digest","lines":[
        {"line":1,"text":"本表金额单位为百万元，股数单位为百万股。"},
        {"line":2,"text":"总市值462百万元。普通股77，另有11份权利，认购价9元。"}
    ]});
    clean(&q, "每股462÷77=6元。");
    rejects(&q, "每股462÷77=6000000元。", Code::ArithmeticMismatch);
    unbound(&q, "若新增11百万股，缴款11×9=99百万元。");
    rejects(
        &q,
        "若新增11百万股，缴款11×9=99元。",
        Code::ArithmeticMismatch,
    );
    clean(
        &q,
        "若新增11百万股，缴款11×9=99百万元。发行后每股(462+99)÷(77+11)≈6.38元。",
    );
    q.evidence[0].args["start"] = json!(2);
    unbound(&q, "总市值462÷77=6元。");
    unbound(&q, "总市值462÷77=6000000元。");
    unbound(&q, "总市值462百万元÷77百万股=6元。");
    rejects(
        &q,
        "总市值462百万元÷77百万股=6000000元。",
        Code::ArithmeticMismatch,
    );
    q.evidence[0].args["start"] = json!(1);
    q.evidence[0].result["lines"][1]["line"] = json!(3);
    unbound(&q, "总市值462÷77=6元。");
}

#[test]
fn reminders_preserve_user_wording_and_ignore_equivalent_quantities_and_metadata() {
    let mut r = doc("分配原件.pdf", 6, "每年拨款153万元，库存41件。");
    r.prior_questions = vec![
        "看2026年1月1日第8页，限120字。".into(),
        "投入13万元，另有6笔。".into(),
        "假设转让18%，随后撤回。".into(),
    ];
    r.prior_input_turns =
        review_packet::input_turns(r.prior_questions.iter().map(String::as_str).enumerate());
    assert_eq!(r.prior_input_turns, vec![1, 2]);
    r.prior_answers = vec!["".into(), "初值166万元。".into(), "旧答41。".into()];
    r.draft = "投入130000元，另有6笔。".into();
    assert!(json!(review_packet::audit_packet(&r, None, &[]))
        .get("input_check")
        .is_none());
    r.draft = "拨款153万元。".into();
    let mut unitless = r.clone();
    unitless.prior_answers[1] = "初值166。".into();
    assert!(json!(review_packet::audit_packet(&unitless, None, &[]))
        .get("input_check")
        .is_none());
    let audit = json!(review_packet::audit_packet(&r, None, &[]));
    assert_eq!(
        audit["input_check"]["check_by_turn"],
        json!([[2, ["13万元"]]])
    );
    assert_eq!(audit["prior_questions"][2], r.prior_questions[2]);
    let repair = review_packet::repair_packet(&r, None, &[], &[]);
    assert_eq!(json!(repair)["input_check"], audit["input_check"]);
    assert_eq!(json!(repair)["draft"], r.draft);
    for s in [
        "拨款153万元，已另计130000元。",
        "拨款153万元，合计166万元。",
        "股数153万股。",
        "改为139万元。",
    ] {
        r.draft = s.into();
        assert!(
            json!(review_packet::audit_packet(&r, None, &[]))
                .get("input_check")
                .is_none(),
            "{s}"
        );
    }
    r.draft = "拨款153万元。".into();
    assert!(
        json!(review_packet::audit_packet(&r, Some("另加13万元。"), &[]))
            .get("input_check")
            .is_none()
    );
    r.prior_answers[1].clear();
    assert!(json!(review_packet::audit_packet(&r, None, &[]))
        .get("input_check")
        .is_none());
    r.prior_answers[1] = "166万元".into();
    r.materials.get_mut("分配原件.pdf").unwrap().version += 1;
    assert!(json!(review_packet::audit_packet(&r, None, &[]))
        .get("input_check")
        .is_none());
    let many = vec!["每笔400元"; 20];
    assert_eq!(
        review_packet::input_turns(many.into_iter().enumerate()),
        (12..20).collect::<Vec<_>>()
    );
    let long = format!("{}，12元。", "很长".repeat(601));
    assert!(review_packet::input_turns([(0, long.as_str())].into_iter()).is_empty());
    let sequence = ["按比例分摊。", "若转让10%呢？", "撤回上轮假设。"];
    assert_eq!(
        review_packet::input_turns(sequence.into_iter().enumerate()),
        vec![1, 2]
    );
    let with_gap = ["若转让10%呢？", long.as_str(), "恢复原口径。"];
    assert!(review_packet::input_turns(with_gap.into_iter().enumerate()).is_empty());
}

#[test]
fn an_input_repeated_by_the_old_answer_is_not_an_independent_change() {
    let mut r = doc("采购清单.pdf", 1, "仓储费86万元。");
    r.prior_questions = vec!["假定额外运输费43万元。".into()];
    r.prior_answers = vec!["仍待确认运输费43万元。".into()];
    r.prior_input_turns = vec![0];
    r.draft = "仓储费86万元。".into();
    assert!(json!(review_packet::audit_packet(&r, None, &[]))
        .get("input_check")
        .is_none());
}

#[test]
fn equally_spelled_counts_shares_and_prices_require_explicit_units() {
    let q = base("团队有29人，持有29万股，每股3元。");
    unbound(&q, "总额29×3=87万元。");
    unbound(&q, "总额29×3=87元。");
    clean(&q, "总额29万股×3元=87万元。");
    rejects(&q, "总额29万股×3元=87元。", Code::ArithmeticMismatch);
}
