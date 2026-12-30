use pe_verify::{
    review_packet::looks_like_audit_json, verify_draft, Code, VerifyReport, VerifyRequest,
};

fn verify(question: &str, text: &str) -> VerifyReport {
    verify_draft(&VerifyRequest {
        question: question.into(),
        draft: text.into(),
        ..Default::default()
    })
}

fn hits(report: &VerifyReport, code: Code) -> bool {
    report.blocking_issues.iter().any(|f| f.code == code)
}

#[test]
fn m31_a_recognizes_fenced_malformed_and_reordered_verdicts() {
    for body in [
        r#"{"pass":true,"issues":[]}"#,
        r#"{ "issues": ["unfinished""#,
        r#"{"views":[{"id":0,"change":"提出","quote":"原句"}]}"#,
        r#"{"x":1,"issues":[]}"#,
        "\x60\x60\x60JSON\r\n { \"pass\":true } \n\x60\x60\x60",
    ] {
        assert!(looks_like_audit_json(body), "{body}");
        assert!(hits(&verify("评价风险", body), Code::InternalMetaLeak));
    }
    for body in [
        "完整正文。",
        r#"{"结论":"待核"}"#,
        r#"{"views":5231,"visitors":813}"#,
        "“pass” 是本题问到的字段。",
    ] {
        assert!(!looks_like_audit_json(body));
    }
}

#[test]
fn m31_d_tax_cash_timing_and_reported_balances() {
    let q = "已知存货减值4、税率25%、税务当期可扣除，原净利18。审计委员会应如何看待现金影响？";
    for s in [
        "已核实：经营现金流从 6 升至 7、自由现金流 2。",
        "OCF 6→7。",
        "税务可扣使现金税少4×25%=1，现金影响为税盾+1。",
        "可扣除使当期现金税支出减少1。",
        "FCF 1->2。",
        "调整后经营现金流抬升至7。",
        "已核实：FCF 2。",
        "列入已核实：OCF 7。",
        "确定：OCF 7。",
        "减值非现金，间接法加回4；可扣除致当期少缴税1。OCF=6+4−3=7。",
        "税前可扣除，经营现金流因此增加1，应收账龄待核实。",
    ] {
        let report = verify(q, s);
        assert!(
            !hits(&report, Code::TaxCashTiming) && !report.can_skip_llm_audit,
            "{s}"
        );
    }
    for s in [
        "若当期实际少缴现金税，经营现金流可从 6 升至 7，但实际缴税时点仍待核实。",
        "不能断言 OCF 6→7。",
        "若当期实际少付税款，现金影响为税盾+1。",
        "减值可扣，潜在税盾为1，实缴时点待核。",
        "若当期实际少缴税款，OCF 6→7。",
        "OCF 6→7，实际缴税时点仍待核实。",
        "根据当期完税凭证确认，经营现金流增加1。",
        "根据当期完税凭证确认，已核实：OCF 7。",
        "若当期实际少付现金税，经营现金流可增至7。",
        "不确定：OCF 7。",
        "不能说减值可扣除致当期少缴税1。",
        "减值4为非现金项目，调整后净利为15。",
    ] {
        assert!(!hits(&verify(q, s), Code::TaxCashTiming), "{s}");
    }
    assert!(!hits(
        &verify("企业交付真实项目后现金如何变化？", "经营现金流从6升至7。"),
        Code::TaxCashTiming
    ));
}

#[test]
fn m31_d_remaining_receivables_and_inventory_use_original_premises() {
    let mut r = VerifyRequest {
        question: "给审计委员会最终结论：已核实、待核实、不能推出的事项。".into(),
        prior_questions: vec![
            "虚构公司两年：应收20→40，存货15→25。".into(),
            "应收中15来自真实交付，次年全额到账。".into(),
            "存货中10属于滞销品，可变现净值6。".into(),
        ],
        prior_answers: vec!["其余存货13。".into()],
        ..Default::default()
    };
    for (answer, disputed) in [
        ("剩余25应收，库存情况待核。", false),
        ("剩余应收5，其余存货15。", true),
        ("其余应收25，存货剩余15。", false),
        (
            "剩余应收25及增量5的账龄与回款（15/40=37.5%已到账）；待核存货25−10=15。",
            false,
        ),
        ("剩余应收5（15+10=25），待核存货25−10=15。", true),
        ("应收待核40-15=25，剩余存货25−10=12。", true),
        ("应收待核余额25，存货待核余额15。", false),
        ("|项目|待核余额|\n|---|---:|\n|应收|25|\n|存货|15|", false),
    ] {
        r.draft = answer.into();
        let result = verify_draft(&r);
        assert!(!hits(&result, Code::AccountingError));
        if disputed {
            // A recovered lot and the outstanding balance may refer to
            // different dates. Send the original premises for interpretation.
            assert!(!result.can_skip_llm_audit);
            let packet = serde_json::json!(pe_verify::review_packet::audit_packet(
                &r,
                None,
                &result.warnings
            ));
            assert_eq!(
                packet["prior_questions"],
                serde_json::json!(r.prior_questions)
            );
            assert_eq!(packet["draft"], answer);
        }
        if answer.contains("25−10=12") {
            assert!(hits(&result, Code::ArithmeticMismatch));
        }
    }
    r.prior_questions[0] = "应收20→54，存货15→30。".into();
    r.draft = "剩余39应收及其余存货20。".into();
    assert!(!hits(&verify_draft(&r), Code::AccountingError));
}

#[test]
fn m31_e_process_notes_and_tool_names_require_an_explicit_question() {
    for text in [
        "**核验结论：**台账有 53 条 calc 记录。",
        "读数来自 \x60pdf_read\x60。",
        "调用 workbook_trace。",
        "证据：scenario_calc。",
        "计算记录为 read-1841021136407931000-5086-91。",
        "本轮为聊天回答，未生成文档。",
        "本轮未生成文档。",
        "核查结论：数据齐全。",
        "自查覆盖情况如下。",
        "价格仍需查验。\n\n**改写：**对照竞品调价日期。",
        "审校稿：成本仍有压力。",
        "台账中有 3 条。",
        "spreadsheet_range 已返回。",
        "依赖 UNIT_CONVERT。",
        "materials 工具返回了本轮附件。",
    ] {
        assert!(
            hits(&verify("给投委会结论", text), Code::InternalMetaLeak),
            "{text}"
        );
    }
    for (q, a) in [
        (
            "给投委会结论",
            "审计委员会应核对该批货物的期后回款与完税凭证。",
        ),
        ("解释 pdf_read 的用途", "pdf_read 支持逐页读取。"),
        ("按核验结论作标题", "核验结论：应收账龄待查。"),
        ("请改写这段话", "改写：产品降价仍在持续。"),
        ("对比披露", "公告修订稿：取消原有折扣。"),
        ("讨论产品", "示例函数 my_pdf_reader 涉及 PDF。"),
        (
            "Why did costs rise?",
            "Raw materials became more expensive.",
        ),
    ] {
        assert!(!hits(&verify(q, a), Code::InternalMetaLeak), "{a}");
    }
    assert!(hits(
        &verify("如何用 pdf_read？", "需 pdf_read 和 workbook_trace。"),
        Code::InternalMetaLeak
    ));
}

#[test]
fn m31_f_enterprise_equity_and_per_share_reconcile_within_a_scenario() {
    let q = "检查虚构公司的估值桥。";
    let bad = "EV = 1771.43、净债务 = 200、股数 = 100、每股价值 = 20.58";
    let good = bad.replace("20.58", "15.71");
    let r = verify(q, bad);
    assert!(
        r.blocking_issues
            .iter()
            .any(|f| f.code == Code::ArithmeticMismatch && f.correction.contains("15.7143")),
        "{:?}",
        r.blocking_issues
    );
    for text in [
        good,
        format!("公式错误情景：{bad}"),
        "企业价值1771.43亿元，净债务200亿元，总股数100亿股，每股价值15.71元。".into(),
        "估值未知，仅给出 EV - 净债务 = 股权价值。".into(),
    ] {
        assert!(!hits(&verify(q, &text), Code::ArithmeticMismatch), "{text}");
    }
    let table =
        "|情景|EV|净债务|股数|每股价值|\n|---|---:|---:|---:|---:|\n|基准|1771.43|200|100|20.58|";
    assert!(hits(&verify(q, table), Code::ArithmeticMismatch));
    assert!(!hits(
        &verify(q, &table.replace("基准", "误算对比")),
        Code::ArithmeticMismatch
    ));
    assert!(hits(
        &verify(q, "EV = 1771.43，净债务 = 200，股权价值 = 1400。"),
        Code::ArithmeticMismatch
    ));
}

#[test]
fn m31_d_declared_historical_cash_and_unrelated_conditions() {
    let q = "虚构公司两年，经营现金流12→6，计提减值4。提交审计委员会结论。";
    for s in [
        "已核实：经营现金流6。",
        "已核实：经营现金流（OCF）6。",
        "OCF 6→7；实际缴税时点尚待核实。",
    ] {
        assert!(!hits(&verify(q, s), Code::TaxCashTiming), "{s}");
    }
    let s = "应收账龄待核实，但已核实：经营现金流从6升至7。";
    let report = verify(q, s);
    assert!(!hits(&report, Code::TaxCashTiming) && !report.can_skip_llm_audit);
}

#[test]
fn bookings_growth_and_recognized_revenue_need_a_bridge() {
    let q = "新增客户数和平均合同额的变化可以解释总收入增速吗？";
    for (s, bad) in [
        (
            "客户数×1.60与合同额×0.80相乘=1.28，收入应为+28.00%，与30%差2.00个百分点。",
            true,
        ),
        ("新客签约额增加16%，总收入应增长16%。", true),
        ("可比口径新客签约额增16%，不能认定总收入应增长16%。", false),
        ("若过去只做新客户，合同额全部确认，收入应增长16%。", false),
        (
            "新客签约额增长16%，总收入增长18%，分母和确认期不同，不能直接相减。",
            false,
        ),
    ] {
        let report = verify(q, s);
        assert!(!hits(&report, Code::BookingsRecognition), "{s}");
        if bad {
            assert!(!report.can_skip_llm_audit, "{s}");
        }
    }
}
