use pe_verify::{verify_draft, Code, VerifyRequest};

fn issues(text: &str) -> Vec<pe_verify::Finding> {
    verify_draft(&VerifyRequest {
        draft: text.into(),
        ..Default::default()
    })
    .blocking_issues
}

#[test]
fn propositions_are_not_pdf_pages() {
    for text in [
        "P1：需求；P2：供给；P3：竞争。",
        "支持 P1、P2 和 P3，命题P1仍成立。",
        "优先级 P1（重要）",
    ] {
        assert!(
            !issues(text).iter().any(|f| f.code == Code::UnreadPage),
            "{text}"
        );
    }
    for text in [
        "p.10",
        "p10",
        "第10页",
        "物理页10",
        "P.10",
        "[p.6]",
        "PDF P10",
        "P10页",
    ] {
        assert!(
            issues(text).iter().any(|f| f.code == Code::UnreadPage),
            "{text}"
        );
    }
}

#[test]
fn roots_and_fractional_powers_use_decimal_precision() {
    for left in [
        "√0.0075",
        "sqrt(0.0075)",
        "0.0075^0.5",
        "对0.0075开方",
        "开方(0.0075)",
        "√(0.005+0.0025)",
    ] {
        let wrong = issues(&format!("波动率：{left} = 10%"));
        assert!(
            wrong
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch && f.correction.contains("8.66%")),
            "{left}: {wrong:?}"
        );
        assert!(
            !issues(&format!("{left} ≈ 8.66%"))
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch),
            "{left}"
        );
    }
    assert!(issues("对0.0075开方后约为10%。")
        .iter()
        .any(|f| f.code == Code::ArithmeticMismatch));
    assert!(!issues("0.0075的平方根为8.66%。")
        .iter()
        .any(|f| f.code == Code::ArithmeticMismatch));
    assert!(issues("2^3=9")
        .iter()
        .any(|f| f.code == Code::ArithmeticMismatch));
}

#[test]
fn reported_coverage_ranking_agrees_with_its_own_ratios() {
    let body="分红覆盖B优（1.25x vs 0.80x）。\n\n- A：FCF＝100；分红/FCF＝0.80x；FCF/分红＝1.25x。\n- B：FCF＝80；分红/FCF＝1.25x；FCF/分红＝0.80x。";
    let review = verify_draft(&VerifyRequest {
        question: "比较分红覆盖能力".into(),
        draft: body.into(),
        ..Default::default()
    });
    assert!(review.blocking_issues.is_empty() && !review.can_skip_llm_audit);
    assert!(review
        .warnings
        .iter()
        .any(|f| f.code == Code::AccountingError && f.correction.contains("1.25")));
    assert!(!issues(&body.replace("分红覆盖B优", "分红覆盖A优"))
        .iter()
        .any(|f| f.code == Code::AccountingError));
    assert!(
        issues("σ_p=√(0.01+0.0025−0.005)=√0.0075=**10.0%**（calc）。")
            .iter()
            .any(|f| f.code == Code::ArithmeticMismatch)
    );
}

#[test]
fn dividend_coverage_is_distinct_from_payout() {
    for text in [
        "简化计算（净利覆盖=分红÷归母净利；FCF覆盖=分红÷FCF）",
        "分红覆盖倍数 = 分红 ÷ 自由现金流。",
        "派息 / FCF 即分红覆盖倍数。",
        "支付率越高，分红覆盖能力越强。",
        "FCF < 分红，因此覆盖能力更优。",
    ] {
        let result = verify_draft(&VerifyRequest {
            question: "比较分红覆盖能力".into(),
            draft: text.into(),
            ..Default::default()
        });
        assert!(
            result.blocking_issues.is_empty() && !result.can_skip_llm_audit,
            "{text}"
        );
    }
    for text in [
        "分红覆盖倍数 = 自由现金流 ÷ 分红。",
        "支付率 = 分红/FCF，分红覆盖倍数为 FCF/分红。",
        "分红覆盖倍数不是分红/自由现金流。",
        "支付率越高，未必覆盖能力越强。",
    ] {
        assert!(
            !issues(text).iter().any(|f| f.code == Code::AccountingError),
            "{text}"
        );
    }
}
