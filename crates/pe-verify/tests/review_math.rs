use pe_verify::{review_packet::conflicting_review_math, VerifyRequest};

#[test]
fn independently_check_claims_instead_of_trusting_the_review() {
    let r = VerifyRequest {
        question: "供方声称 16 ÷ 4 = 9，复核每批数量。".into(),
        draft: "每期合计 11 + 7 ＝ 19。".into(),
        ..Default::default()
    };
    for issue in [
        "应按差额算，57−13＝45。",
        "错在分母，20÷5=3。",
        "复核后按(8+4)×5=54修改。",
        "先算每期投入23+17=40，再算40×3=110。",
    ] {
        assert!(conflicting_review_math(&r, &[issue.into()]), "{issue}");
    }
    for issue in [
        "前提没有可靠依据。",
        "原件写16÷4＝9有误，应为4。",
        "原稿的11+7=19有误，实际为11+7=18。",
        "单价18元×5件=90元。",
        "15÷4≈3.8，展示保留一位小数。",
    ] {
        assert!(!conflicting_review_math(&r, &[issue.into()]), "{issue}");
    }
}

#[test]
fn numeric_objections_require_consistent_order_and_intact_expressions() {
    let r = VerifyRequest {
        question: "同事写的是3万元大于9万元，复核。".into(),
        draft: "按同等数量，合计为42万元。".into(),
        ..Default::default()
    };
    for bad in [
        "改为7万元大于12万元。",
        "应改。18%＜12%。",
        "6＊7＝3＋39＝41万元。",
    ] {
        assert!(conflicting_review_math(&r, &[bad.into()]), "{bad}");
    }
    for good in [
        "3万元大于9万元。原文有误。",
        "15%高于8%。",
        "若7万元大于12万元，则需要补款。",
        "6*7=3+39=42万元。",
        "6×7＝3＋39＝42万元。",
        "6×7＝2＊21＝42万元。",
        "6×7＝84／2＝42万元。",
        "7万元低于3万元＋9万元。",
    ] {
        assert!(!conflicting_review_math(&r, &[good.into()]), "{good}");
    }
}

#[test]
fn a_coefficient_is_not_a_total_but_standalone_results_are_checked() {
    for (draft, mismatch) in [
        ("2,430 = 72q + 110 + 16。", false),
        ("39＝2.5β－6。", false),
        ("17＝25%p＋5。", false),
        ("12×9 = 3 rate_2 / 4。", false),
        ("54 = 7Z² + 5。", false),
        ("54 = 7Z + 5。复算 9×6=53。", true),
        ("9×6=54。", false),
        ("9×6=53。", true),
        ("11+8=19万元。", false),
        ("11+8=18万元。", true),
        ("11+8=18 GB。", true),
        ("11+8=18倍。", true),
        ("11+8=18x。", true),
        ("11+8=18 kg。", true),
    ] {
        let req = VerifyRequest {
            draft: draft.into(),
            ..Default::default()
        };
        let report = pe_verify::verify_draft(&req);
        assert_eq!(
            report
                .blocking_issues
                .iter()
                .any(|f| f.code == pe_verify::Code::ArithmeticMismatch),
            mismatch,
            "{draft} {report:?}"
        );
        assert_eq!(
            conflicting_review_math(&VerifyRequest::default(), &[draft.into()]),
            mismatch,
            "{draft}"
        );
    }
}

#[test]
fn equivalent_operator_spellings_keep_the_same_result_and_still_check_the_total() {
    for op in ["+", "＋", "＊", "*", "×", "/", "／", "÷", "−", "-", "－"] {
        let terms = match op {
            "+" | "＋" => (23, 7),
            "＊" | "*" | "×" => (10, 3),
            "/" | "／" | "÷" => (90, 3),
            _ => (32, 2),
        };
        for total in [30, 31] {
            let req = VerifyRequest {
                question: "列出总量。".into(),
                draft: format!("5×6＝{}{}{}＝{}。", terms.0, op, terms.1, total),
                ..Default::default()
            };
            let report = pe_verify::verify_draft(&req);
            assert_eq!(
                report
                    .blocking_issues
                    .iter()
                    .any(|f| f.code == pe_verify::Code::ArithmeticMismatch),
                total == 31,
                "{}",
                req.draft
            );
        }
    }
}

#[test]
fn explaining_an_error_in_the_old_answer_is_not_another_error() {
    use pe_verify::review_packet::conflicting_revision_math;
    let r = VerifyRequest {
        draft: "复算结果为32。".into(),
        ..Default::default()
    };
    let before = "一共8×4=28。";
    assert!(!conflicting_revision_math(
        &r,
        before,
        "已把8×4=28改为8×4=32。"
    ));
    assert!(conflicting_revision_math(
        &r,
        before,
        "已把8×4=28改为8×4=36。"
    ));
}
