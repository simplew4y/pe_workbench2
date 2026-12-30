use crate::{patterns, Code, VerifyReport};
use pe_core::Decimal;
fn denies(s: &str) -> bool {
    patterns::denial().is_match(s)
}

/// A difference to a cap is not necessarily money still available. Without
/// the evidence we cannot rule out a separately disclosed balance, so ask the
/// reviewer to reconcile the two statements rather than blocking publication.
pub(crate) fn uncertain_balance(text: &str, out: &mut VerifyReport) {
    if !(text.contains("预算") || text.contains("上限"))
        || !patterns::unresolved_cost().is_match(text)
    {
        return;
    }
    for clause in text.split(['，', '。', '；', '\n']) {
        if denies(clause)
            || ["假设", "如果", "若", "至多", "最多", "不是", "不含", "仅按"]
                .iter()
                .any(|s| clause.contains(s))
        {
            continue;
        }
        for amount in patterns::stated_balance().find_iter(clause) {
            out.issue(
                crate::Severity::Warning,
                Code::AccountingError,
                amount.as_str(),
                "同段有尚未确定的金额。请核对余额是否有独立依据，若只知道部分金额，删除余额断言，保留已知数和判断缺口。",
            );
        }
    }
}

/// Compare a stated two-company ranking against the answer's own explicitly labelled ratios.
pub(crate) fn coverage_ranking(doc: &crate::markdown::Document, out: &mut VerifyReport) {
    use std::collections::BTreeMap;
    let mut values = BTreeMap::new();
    for line in doc.blocks.iter().flat_map(|b| b.text.lines()) {
        let Some(company) = patterns::coverage_entity().captures(line) else {
            continue;
        };
        let Some(r) = patterns::stated_coverage().captures(line) else {
            continue;
        };
        let Ok(mut n) = r[1].parse::<Decimal>() else {
            continue;
        };
        if matches!(&r[2], "%" | "％") {
            n /= Decimal::ONE_HUNDRED;
        }
        let prev = values.insert(company[1].to_owned(), n);
        if prev.is_some_and(|v| v != n) {
            return;
        } // Multiple periods or scenarios are ambiguous.
    }
    if values.len() != 2 {
        return;
    }
    for clause in doc
        .blocks
        .iter()
        .flat_map(|b| b.text.split(['。', '，', ',', '；', ';', '\n']))
    {
        if denies(clause)
            || ["若", "如果", "假如", "未必", "不一定"]
                .iter()
                .any(|s| clause.contains(s))
        {
            continue;
        }
        for c in patterns::coverage_winner().captures_iter(clause) {
            if let Some(v) = values.get(&c[1]) {
                if let Some((other, higher)) = values.iter().find(|(_, n)| *n > v) {
                    // Printed ratios are comparable. A statement of preference
                    // may involve a different period or investment criterion.
                    out.issue(
                        crate::Severity::Warning,
                        Code::AccountingError,
                        &c[0],
                        format!(
                            "正文列出 {} 为 {} 倍、{} 为 {} 倍，请核对覆盖排序使用的期间和指标。",
                            &c[1], v, other, higher
                        ),
                    );
                }
            }
        }
    }
}
pub(crate) fn internal_meta(text: &str, question: &str, out: &mut VerifyReport) {
    const CORRECTION: &str =
        "请只保留面向研究员的结论、依据与边界，去除内部工具名、台账和核验自白。";
    let question = question.to_ascii_lowercase();
    for tool in patterns::internal_tool().find_iter(text) {
        if !patterns::internal_tool()
            .find_iter(&question)
            .any(|q| q.as_str().eq_ignore_ascii_case(tool.as_str()))
        {
            out.block(Code::InternalMetaLeak, tool.as_str(), CORRECTION);
        }
    }
    // “materials” also occurs in ordinary investment prose (e.g. raw materials).
    if !question.contains("materials") && patterns::material_tool_use().is_match(text) {
        out.block(Code::InternalMetaLeak, "materials", CORRECTION);
    }
    for captures in patterns::internal_template().captures_iter(text) {
        if let Some(term) = captures.iter().skip(1).flatten().next() {
            if !question.contains(term.as_str()) {
                out.block(Code::InternalMetaLeak, term.as_str(), CORRECTION);
            }
        }
    }
}

/// Remove only the process labels already identified by the verifier. Work
/// against the original markdown. Never rewrite a link, call payload or amount.
/// The caller must verify the new bytes again before displaying anything.
pub fn strip_process_markers(text: &str, triggers: &[crate::Finding]) -> Option<String> {
    let marked = |s: &str| triggers.iter().any(|f| f.claim.eq_ignore_ascii_case(s));
    let mut cleaned = Vec::new();
    for original in text.lines() {
        let mut line = original;
        if let Some(c) = patterns::internal_template().captures(line) {
            if c.iter().skip(1).flatten().any(|m| marked(m.as_str())) {
                if c.get(1).is_some() {
                    line = line[c[0].len()..].trim_start_matches(['*', ' ', '\t']);
                } else {
                    line = line.split_once('。').map_or("", |(_, tail)| tail);
                }
            }
        }
        let mut row = String::new();
        let mut rest = line;
        let mut tokens: Vec<_> = patterns::internal_tool()
            .find_iter(line)
            .filter(|m| marked(m.as_str()))
            .collect();
        if marked("materials") {
            tokens.extend(patterns::material_tool_use().find_iter(line));
            tokens.sort_by_key(|m| m.start());
        }
        for token in tokens {
            let left = line.len() - rest.len();
            let mut prefix =
                rest[..token.start().checked_sub(left)?].trim_end_matches(['`', ' ', '\t']);
            let mut suffix = line[token.end()..].trim_start_matches(['`', ' ', '\t']);
            if prefix.ends_with(['/', '=', '{', '"']) || suffix.starts_with(['/', '{', '"', '(']) {
                return None;
            }
            for label in ["调用", "使用", "通过", "来自", "经", "用"] {
                if let Some(head) = prefix.strip_suffix(label) {
                    prefix = head.trim_end();
                    break;
                }
            }
            if let Some(tail) = suffix.strip_prefix("工具") {
                suffix = tail.trim_start();
            }
            let bracket = match prefix.chars().next_back() {
                Some('（') => Some('）'),
                Some('(') => Some(')'),
                Some('【') => Some('】'),
                _ => None,
            };
            if let Some(end) = bracket {
                let tail = suffix.strip_prefix('。').unwrap_or(suffix).trim_start();
                if let Some(next) = tail.strip_prefix(end) {
                    prefix = prefix.trim_end_matches(['（', '(', '【']);
                    suffix = next;
                }
            }
            if prefix.ends_with(|c: char| c.is_ascii_digit())
                && suffix.starts_with(|c: char| c.is_ascii_digit())
            {
                return None;
            }
            row.push_str(prefix);
            rest = suffix;
        }
        row.push_str(rest);
        if !row.trim().is_empty() || original.trim().is_empty() {
            cleaned.push(row);
        }
    }
    let body = cleaned.join("\n");
    let body = body.trim();
    (body != text && crate::readable_body(body)).then(|| body.to_owned())
}
