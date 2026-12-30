//! Turn-local checks on the rendered answer, independent of the reviewer's
//! suggested rewrite. Never infer the number of outputs from the number of facts.
use super::*;
use pe_verify::Severity;
use regex::Regex;
use std::sync::LazyLock;

fn request(q: &str) -> &str {
    q.rsplit("\n\n用户本次问题\n").next().unwrap_or(q)
}

fn number(s: &str) -> Option<usize> {
    match s {
        "两" => Some(2),
        _ => s.parse().ok().or_else(|| {
            "一二三四五六七八九十"
                .chars()
                .position(|c| s.starts_with(c))
                .map(|i| i + 1)
        }),
    }
}

// Match counted pairs of labels, regardless of the terms chosen by the user.
// Only apply to a positive request for a specific presentation, not a quoted
// example, a fact, a per-item instruction or a range.
fn pairs(q: &str) -> Option<[(char, usize); 2]> {
    static PAIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?:用|按|以|写成|整理成|输出|给出|采用)\s*",
            r"([一二两三四五六七八九十]|[1-9]\d?)\s*(\p{Han})\s*",
            r"([一二两三四五六七八九十]|[1-9]\d?)\s*(\p{Han})",
            r"(?:的?(?:形式|格式|结构|方式|体例)|[，。；,、\s]|$)"
        ))
        .unwrap()
    });
    let mut matches = PAIR.captures_iter(request(q));
    let c = matches.next()?;
    let prefix = &request(q)[..c.get(0)?.start()];
    let head = prefix
        .rsplit(['。', '\n', '，', ',', '；'])
        .next()?
        .trim_end();
    if matches.next().is_some()
        || head.contains(['每', '各', '非', '不', '勿', '别', '无', '“', '「'])
        || c[2] == c[4]
    {
        return None;
    }
    Some([
        (c[2].chars().next()?, number(&c[1])?),
        (c[4].chars().next()?, number(&c[3])?),
    ])
}

fn list_size(q: &str) -> Option<usize> {
    static COUNTS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:[一二两三四五六七八九十]|\d+)\s*(?:条|点|项|段|份|组|张)").unwrap()
    });
    static LIST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?:^|[。！？；，,\s])(?:请)?(?:只|仅|总共|共|严格)?(?:给出|分成|列出|分为|列成|写成|输出|写|用|分)\s*([一二两三四五六七八九十]|[1-9]\d?)\s*(?:条|点)(?:[^\d至到]|$)"
    ).unwrap()
    });
    let q = request(q);
    if COUNTS.find_iter(q).count() != 1
        || [
            "另", "分别", "每项", "每个", "各自", "至少", "以上", "左右", "多于", "任选",
        ]
        .iter()
        .any(|w| q.contains(w))
    {
        return None;
    }
    let mut counts = LIST.captures_iter(q);
    let c = counts.next()?;
    if counts.next().is_some() {
        return None;
    }
    number(&c[1])
}

pub(super) fn guide(q: &str) -> String {
    if let Some([(left, n), (right, m)]) = pairs(q) {
        return format!("按原文限定的数量交付，整篇「{left}」{n} 个、「{right}」{m} 个。将相关内容合在对应部分，修订时保持数量。");
    }
    if let Some(n) = list_size(q) {
        return format!("按指定数量列为 {n} 条，每条另起一行。不增加额外的列表项。");
    }
    String::new()
}

fn mismatch(q: &str, body: &str) -> Option<String> {
    static BULLET: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?m)^(?:[-+*•]\s+|[（(]?\d{1,2}(?:[.]\s+|[)）、]))").unwrap()
    });
    if let Some(n) = list_size(q) {
        let items = BULLET.find_iter(body).count();
        if items > n {
            return Some(format!(
                "用户要求 {n} 条，正文包含 {items} 个顶层列表项。合并同类内容，保留各问必要条件。"
            ));
        }
    }
    let [(left, n), (right, m)] = pairs(q)?;
    // A heading or paired label can be separated by a line break or by
    // punctuation in a compact paragraph. Do not count mentions in prose.
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
        r"(?m)(?:^|[。？！?!；;])\s*(?:[-#>]+\s*)?(\p{Han})\s*(?:[0-9]+|[一二三四五六七八九十])?\s*[:：]"
    ).unwrap()
    });
    let plain = body.replace(['*', '_', '`'], "");
    let (mut a, mut b) = (0, 0);
    for c in LABEL.captures_iter(&plain) {
        if c[1].starts_with(left) {
            a += 1
        }
        if c[1].starts_with(right) {
            b += 1
        }
    }
    // Implicit or differently named sections need semantic review. When both
    // labels are used, their actual counts are independently checkable.
    (a>0 && b>0 && (a!=n || b!=m)).then(||format!(
        "用户要求整篇「{left}」{n} 个、「{right}」{m} 个，当前分别为 {a} 和 {b} 个。按原始份数组织所有问项，不得用审校建议替代用户要求。"))
}

// A phrase missing literally is a lead for review, never proof of an error.
// Check compact textual qualifications that a numerical ledger cannot bind.
fn unsupported_labels(req: &VerifyRequest, body: &str) -> Vec<String> {
    static NOTES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"[（(“「【]([^()（）”」】\n]{2,100})[)）”」】]"#).unwrap());
    let mut labels = Vec::new();
    for span in NOTES.captures_iter(body) {
        for item in span[1].split(['，', ',', '、', '；', ';', ':', '：']) {
            let label = item.trim().trim_matches('*');
            if (3..=20).contains(&label.chars().count())
                && label.chars().all(char::is_alphabetic)
                && !labels.iter().any(|x| x == label)
            {
                labels.push(label.to_owned());
                if labels.len() == 12 {
                    break;
                }
            }
        }
        if labels.len() == 12 {
            break;
        }
    }
    if labels.is_empty() {
        return labels;
    }
    let mut seen = false;
    for r in req
        .evidence
        .iter()
        .chain(&req.previous_evidence)
        .filter(|r| research::read(r))
    {
        let Some(text) = r.result["text"].as_str() else {
            continue;
        };
        seen = true;
        let compact = text.split_whitespace().collect::<String>();
        labels.retain(|s| !compact.contains(s));
        if labels.is_empty() {
            break;
        }
    }
    if !seen {
        labels.clear()
    }
    labels
}

pub(super) fn check(
    req: &VerifyRequest,
    form: prompts::ReplyForm,
    body: &str,
    report: &mut VerifyReport,
) {
    let problem = if form == prompts::ReplyForm::Paragraph
        && form.needs_rewrite(body, report.visible_chars)
    {
        Some("用户要求整篇为一个自然段。将各项必要依据和出处合入成稿，移除独立标题、列表、表格和段外说明。".to_owned())
    } else {
        mismatch(&req.question, body)
    };
    if let Some(correction) = problem {
        report.blocking_issues.push(Finding {
            code: Code::DeliveryFormat,
            severity: Severity::Blocking,
            claim: "交付结构".into(),
            correction,
        });
        report.can_skip_llm_audit = false;
    }
    let labels = unsupported_labels(req, body);
    if !labels.is_empty() {
        report.warnings.push(Finding {
            code: Code::UnboundQualifier,
            severity: Severity::Warning,
            claim: labels.join("、"),
            correction: "这些文字未在可读正文中逐字匹配。逐项核对是否为有根据的概括、题设或推导。若只是惯例、推测或来自范围外的口径，不得作为已披露事实。不要仅凭字面差异退回。".into()
        });
        report.can_skip_llm_audit = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paragraph_applies_to_whole_deliverable_only() {
        use prompts::ReplyForm;
        for q in [
            "请写一段给仓库的说明，分别列明入库和出库数量。",
            "给我一段简评。",
            "只用一段话介绍展品。",
        ] {
            let form = ReplyForm::requested(q, false);
            assert_eq!(form, ReplyForm::Paragraph, "{q}");
            for (body, valid) in [
                ("**甲**增加。\n见[附录](#ref)。", true),
                ("甲。\n\n乙。", false),
                ("## 甲\n丙", false),
                ("|甲|乙|\n|---|---|\n|一|二|", false),
                ("- 甲\n- 乙", false),
            ] {
                let req = VerifyRequest {
                    question: q.into(),
                    ..Default::default()
                };
                let mut out = VerifyReport::default();
                check(&req, form, body, &mut out);
                assert_eq!(out.blocking_issues.is_empty(), valid, "{body}");
            }
        }
        for q in [
            "不要写一段话。",
            "给每个班组写一段说明。",
            "先写一段导语，再附表格。",
            "请解释“写一段话”的意思。",
            "各用一段话介绍。",
            "写一段代码。",
            "用一段话介绍，并给一张表。",
        ] {
            assert_ne!(ReplyForm::requested(q, false), ReplyForm::Paragraph, "{q}");
        }
    }
    #[test]
    fn local_counts_use_the_request_not_facts_or_editor_suggestions() {
        assert!(mismatch("请按一因两策的格式拟稿。", "因：简化。策：清点。策：抽检。").is_none());
        assert!(mismatch(
            "写成1因2策的形式",
            "因：简化。策：清点。因：误差。策：抽检。"
        )
        .is_some());
        assert!(mismatch("请采用两例两评的形式。", "例一：原件。评一：可验。").is_some());
        assert!(mismatch("请写两条风险。", "- 季节\n- 需求\n- 供给").is_some());
        assert!(mismatch("列出3点。", "1. 甲\n2. 乙\n   - 举例\n3. 丙").is_none());
        for q in [
            "不要用一因两策的格式",
            "每个事项按一因两策的方式处理",
            "请解释“一因两策”",
            "用一因两策的形式。\n\n用户本次问题\n另起草一封信。",
            "至少写两条",
            "请写两条风险，另附三条建议",
            "列出两条预警和三条正面催化",
            "请列出两条风险，再列出三条机会",
        ] {
            assert!(guide(q).is_empty(), "{q}");
        }
    }

    #[test]
    fn language_cues_are_nonblocking_and_partial_sources_are_not_proof() {
        let mut req = VerifyRequest::default();
        let receipt = |t: &str, partial| Receipt {
            id: "r".into(),
            name: "pdf_read".into(),
            ok: true,
            partial,
            args: json!({}),
            result: json!({"text":t}),
        };
        req.evidence.push(receipt("经销\n客户", false));
        req.previous_evidence.push(receipt("全资关联方", true));
        let mut report = VerifyReport {
            can_skip_llm_audit: true,
            ..Default::default()
        };
        check(
            &req,
            prompts::ReplyForm::Standard,
            "渠道（经销客户，全资关联方）",
            &mut report,
        );
        assert_eq!(report.warnings.len(), 1);
        assert_eq!(report.warnings[0].claim, "全资关联方");
        assert!(!report.can_skip_llm_audit && report.blocking_issues.is_empty());
    }
}
