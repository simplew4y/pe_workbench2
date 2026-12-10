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
            rows.push(json!({"cell":format!("{}{row}",["IS!B","IS!C"][j]),"value":v,"unit":unit,"entity":"甲公司（虚构）","period":{"Annual":2024+j},"metric":metric}));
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
    rejects(
        &r,
        "2024年已报告经营利润率36%（第22页）",
        Code::ColumnMismatch,
    );
    rejects(&r, "2024年非国际准则经营利润率32%", Code::ColumnMismatch);
    rejects(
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
        rejects(&r, bad, code);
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
    rejects(
        &r,
        "五粮液：年度拟派31.69元/股（P35）。",
        Code::DividendScaleMismatch,
    );
    clean(&r, "年度拟派3.169元/股（物理页35）。");
    let r = doc(
        "泡泡玛特_2024年年报.pdf",
        295,
        include_str!("fixtures/inventory-p295.txt"),
    );
    rejects(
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
                .any(|f| f.kind == pe_verify::FactKind::RootFact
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
    let wrong = check(&r, "甲.pdf 第99页；https://example.org/missing");
    assert!(wrong.content_anchors.is_empty());
}
#[test]
fn q1_q2_natural_language_zero_audits() {
    let mut r = workbook();
    let body="甲公司2024年营业收入为 **100亿元**（人民币），对应的单元格出处是 [甲公司经营简表.xlsx]IS!B2。\n\n这是表中手工录入的硬编码固定值，不能视为经审计披露值。";
    assert!(clean(&r, body).can_skip_llm_audit);
    r.previous_evidence = std::mem::take(&mut r.evidence);
    r.prior_questions.push(r.question.clone());
    r.question =
        "接着上一问，2025年营业收入同比增长多少？请列出两年的收入、计算过程和对应的单元格。".into();
    let body="甲公司2025年营业收入同比增长 **20.00%**。\n\n|期间|营业收入|出处|\n|---|---|---|\n|2024年|100亿元|IS!B2|\n|2025年|120亿元|IS!C2|\n\n计算：(120-100)÷100=0.2=20.00%。0.2按小数转百分比为20.00%。";
    let a = clean(&r, body);
    assert!(a.can_skip_llm_audit);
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
fn strict_audit_and_domains() {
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
    let r = base("查出单元格数值");
    assert!(review_packet::domains(&r).is_empty());
    let r = base("年报分红与存货，设计投资证伪和制程密度监控");
    let s = review_packet::domains(&r).join(" ");
    for x in ["每10股", "缴税", "观察窗口", "EV", "封装"] {
        assert!(s.contains(x));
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
    assert!(checked
        .verified_facts
        .iter()
        .any(|f| f.value.to_string() == "253041337"));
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
        rejects(&r, "营业收入2千元（第1页）。", Code::EvidenceMismatch);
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
    rejects(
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
        rejects(&r, wrong, Code::TaxCashTiming);
    }
    r.prior_questions = vec!["经营现金流12→6，资本开支分别为5和4。".into()];
    clean(&r, "已核实：自由现金流2。");
    rejects(&r, "已核实：自由现金流1。", Code::TaxCashTiming);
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
    rejects(
        &req,
        "将营业收入用作标准存货周转天数的分母。",
        Code::InventoryDenominator,
    );
}
