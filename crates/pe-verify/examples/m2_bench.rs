//! Offline benchmark with the pages recorded by M1. No source padding.
use pe_verify::{
    review_packet::audit_packet, verify_draft, Material, PreparedVerification, Receipt,
    VerifyRequest,
};
use serde_json::json;
use std::{hint::black_box, time::Instant};
fn distribution(label: &str, n: usize, mut f: impl FnMut()) {
    let mut ms = Vec::with_capacity(n);
    for _ in 0..n {
        let start = Instant::now();
        f();
        ms.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    ms.sort_by(f64::total_cmp);
    let q = |p: usize| ms[(n * p).div_ceil(100) - 1];
    println!(
        "{label} n={n} p50={:.3} ms p95={:.3} ms p99={:.3} ms max={:.3} ms",
        q(50),
        q(95),
        q(99),
        ms[n - 1]
    );
    assert!(q(99) < 5.0, "L0 p99 exceeds 5ms on this recorded input");
}
fn overlap(r: &VerifyRequest, other: &str, label: &str) {
    let first = verify_draft(r);
    let a = serde_json::to_vec(&audit_packet(r, None, &first.blocking_issues)).unwrap();
    let second = VerifyRequest {
        draft: other.into(),
        ..r.clone()
    };
    let local = verify_draft(&second);
    let b = serde_json::to_vec(&audit_packet(&second, None, &local.blocking_issues)).unwrap();
    println!(
        "{label} L0 before={:?} after={:?}",
        first
            .blocking_issues
            .iter()
            .map(|f| (&f.code, &f.claim))
            .collect::<Vec<_>>(),
        local
            .blocking_issues
            .iter()
            .map(|f| (&f.code, &f.claim))
            .collect::<Vec<_>>()
    );
    let k = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    println!(
        "{label} shared={k} first={} second={} common/max={:.3}%",
        a.len(),
        b.len(),
        100.0 * k as f64 / a.len().max(b.len()) as f64
    );
    if label.starts_with("L0 correction stress") {
        assert!(local.blocking_issues.is_empty());
        assert!(100 * k > 95 * a.len().max(b.len()));
    }
    if matches!(
        label,
        "independent follow-up review" | "short independent revision"
    ) {
        assert!(first.blocking_issues.is_empty() && local.blocking_issues.is_empty());
        assert!(100 * k > 95 * a.len().max(b.len()));
    }
}
fn main() {
    let mut r=VerifyRequest{question:"参考原始年报，复核腾讯经营利润率、泡泡玛特库存和五粮液每股分红。".into(), draft:"腾讯2024年已报告经营利润率36%（腾讯年报.pdf 第22页）。\n\n泡泡玛特上年库存0.905亿元（库存年报.pdf 第295页）。\n\n五粮液年度拟派31.69元/股（五粮液.pdf 第35页）。".into(),..Default::default()};
    for (file, page, text) in [
        (
            "腾讯年报.pdf",
            22,
            include_str!("../tests/fixtures/tencent-p22.txt"),
        ),
        (
            "库存年报.pdf",
            295,
            include_str!("../tests/fixtures/inventory-p295.txt"),
        ),
        (
            "五粮液.pdf",
            35,
            include_str!("../tests/fixtures/dividend-p35.txt"),
        ),
    ] {
        let digest = pe_verify::publish::hash(text.as_bytes());
        r.materials.insert(
            file.to_owned(),
            Material {
                version: 1,
                sha256: digest.clone(),
            },
        );
        r.evidence.push(Receipt {
            name: "pdf_read".into(),
            ok: true,
            args: json!({"mode":"page","file":file,"page":page}),
            result: json!({"page":page,"file":file,"text":text,"version":1,"sha256":digest}),
            ..Default::default()
        });
    }
    let startup = Instant::now();
    pe_verify::initialize();
    println!(
        "worker initialization (compiled checks) {:.3} ms",
        startup.elapsed().as_secs_f64() * 1000.0
    );
    let now = Instant::now();
    let cold = verify_draft(&r);
    println!(
        "first verify after worker initialization {:.3} ms; {} blocking",
        now.elapsed().as_secs_f64() * 1000.0,
        cold.blocking_issues.len()
    );
    let now = Instant::now();
    let prepared = PreparedVerification::new(&r);
    println!(
        "prepare evidence index {:.3} ms; real page text {} UTF-8 bytes",
        now.elapsed().as_secs_f64() * 1000.0,
        r.evidence
            .iter()
            .map(|e| e.result["text"].as_str().unwrap().len())
            .sum::<usize>()
    );
    distribution("rebuild index and verify", 300, || {
        black_box(verify_draft(black_box(&r)));
    });
    distribution("reuse index and verify", 500, || {
        black_box(prepared.verify(black_box(&r.draft), None, false));
    });
    overlap(&r,"更正如下。腾讯2024年已报告经营利润率32%（腾讯年报.pdf 第22页）。\n\n泡泡玛特上年库存9.05亿元（库存年报.pdf 第295页）。\n\n五粮液每股3.169元（五粮液.pdf 第35页）。","L0 correction stress (before independent review)");
    r.draft =
        "需要核对原页年度和口径。腾讯2024年已报告经营利润率32%（腾讯年报.pdf 第22页）。".into();
    overlap(
        &r,
        "投资判断仍需检验。腾讯2024年已报告经营利润率32%（腾讯年报.pdf 第22页）。",
        "independent follow-up review",
    );
    let short = VerifyRequest {
        question: "计算占比。题设40与50。".into(),
        draft: "以同一口径列式，40÷50=57.1%。".into(),
        ..Default::default()
    };
    overlap(
        &short,
        "复算后，40÷50=80%。",
        "short question without attachments",
    );
    let brief = VerifyRequest {
        question: "评价履约风险。".into(),
        draft: "核对履约凭证。".into(),
        ..Default::default()
    };
    overlap(
        &brief,
        "判断应附验收期限和基期。",
        "short independent revision",
    );
}
