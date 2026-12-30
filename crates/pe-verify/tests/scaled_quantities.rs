use pe_verify::{verify_draft, Code, FactKind, VerifyReport, VerifyRequest};

fn check(question: &str, draft: &str) -> VerifyReport {
    verify_draft(&VerifyRequest {
        question: question.into(),
        draft: draft.into(),
        ..Default::default()
    })
}

#[test]
fn scaled_quantities_and_unit_prices_work_in_both_orders() {
    for (q, good, bad) in [
        (
            "票价48元，每张服务费3元，售出7万张。",
            "(48−3)×7=315万元。",
            "(48−3)×7=315元。",
        ),
        (
            "购入2.5千台，每台12万元。",
            "2.5×12=3亿元。",
            "2.5×12=30万元。",
        ),
        (
            "按每户8元，覆盖3百万户。",
            "8元×3百万户=2400万元。",
            "8元×3百万户=24万元。",
        ),
        (
            "加工4亿吨，每吨0.25元。",
            "4亿吨×0.25元=1亿元。",
            "4亿吨×0.25元=10亿元。",
        ),
        (
            "奖金共96万元，分给1.5万人。",
            "96÷1.5=64元。",
            "96÷1.5=64万元。",
        ),
        (
            "每册收费21元，印了6万册。",
            "21×60000=126万元。",
            "21×60000=126元。",
        ),
        ("合同用户9万人，流失3万人。", "9−3=6万人。", "9−3=6人。"),
        (
            "每人收费18元，会员9万人，注销3万人。",
            "(9万人−3万人)×18=108万元。",
            "(9万人−3万人)×18=108元。",
        ),
    ] {
        let v = check(q, good);
        assert!(v.blocking_issues.is_empty(), "{q} {good} {v:?}");
        assert!(
            v.verified_facts
                .iter()
                .any(|f| f.kind == FactKind::VerifiedDerivedFact),
            "{q} {good} {v:?}"
        );
        let v = check(q, bad);
        assert!(
            v.blocking_issues
                .iter()
                .any(|f| f.code == Code::ArithmeticMismatch),
            "{q} {bad} {v:?}"
        );
    }
}

#[test]
fn ambiguous_counts_do_not_certify_compatible_answers() {
    for q in [
        "票价42元，剧场甲售出8千张，乙售出8万张。",
        "每人补贴42元，总部8人，分部8万人。",
        "收费42元，表中另列8万，未注明单位。",
        "单价42元，预计面积8万平方米。",
    ] {
        for r in ["42×8=336万元。", "42×8=336元。"] {
            let v = check(q, r);
            assert!(v.blocking_issues.is_empty(), "{q} {r} {v:?}");
            assert!(
                v.warnings.iter().any(|f| f.code == Code::UnsupportedValue),
                "{q} {r} {v:?}"
            );
            assert!(!v
                .verified_facts
                .iter()
                .any(|f| f.kind == FactKind::VerifiedDerivedFact));
        }
    }
}
