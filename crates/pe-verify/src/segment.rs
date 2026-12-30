//! Annual disclosure tables give a margin level and its change in distinct
//! columns. Accept only a complete row with a corroborating revenue/cost pair.
use crate::{markdown::Document, numbers, patterns, Code, VerifyReport, VerifyRequest};
use pe_core::{Decimal, Unit};
use serde::Serialize;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SegmentMargin {
    file: String,
    page: u64,
    header_page: u64,
    year: String,
    segment: String,
    margin_pct: Decimal,
    change_pp: Decimal,
}

fn amount(s: &str) -> Option<Decimal> {
    s.replace(',', "").replace(['−', '－'], "-").parse().ok()
}

fn is_header(s: &str) -> bool {
    let compact = s.split_whitespace().collect::<String>();
    if !compact.contains("营业收入营业成本毛利率") {
        return false;
    }
    if compact.contains("毛利率比上年") || compact.contains("毛利率同比") {
        return true;
    }
    // PDF reading order can alternate the top of a group of headers,
    // another group of labels, and the bottom of the original headers.
    // Only join complete, ordered columns with a common annual basis.
    let mut heads = Vec::new();
    let metrics = ["营业收入", "营业成本", "毛利率"];
    for line in s.lines() {
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.len() != metrics.len() {
            continue;
        }
        if fields.iter().all(|part| part.contains("比上")) {
            heads = fields;
        } else if heads.len() == fields.len()
            && heads
                .iter()
                .zip(&fields)
                .zip(metrics)
                .all(|((head, tail), name)| {
                    format!("{head}{tail}") == format!("{name}比上年同期增减")
                })
        {
            return true;
        }
    }
    false
}

/// A disclosure table can begin on the last lines before a page break.
/// A year or a margin keyword in an unrelated paragraph is insufficient.
pub fn segment_header_at_end(text: &str) -> bool {
    if !patterns::annual_title().is_match(text) {
        return false;
    }
    let mut lines = text
        .lines()
        .rev()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(8)
        .collect::<Vec<_>>();
    lines.reverse();
    let compact: String = lines
        .concat()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let Some((_, tail)) = compact.rsplit_once("营业收入营业成本毛利率") else {
        return false;
    };
    is_header(&lines.join("\n"))
        && tail.chars().count() < 70
        && !tail.contains(['%', '％', '。', '；'])
}

/// Only attach a preceding heading to a page beginning with table rows.
pub fn segment_continuation(text: &str) -> bool {
    if !patterns::annual_title().is_match(text) {
        return false;
    }
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(7)
    {
        if line.contains("毛利率") || line.starts_with(['注', '（', '(']) || line.contains('。')
        {
            return false;
        }
        if patterns::segment_row().is_match(line) {
            return true;
        }
    }
    false
}

fn rows(file: &str, page: u64, text: &str, previous_header: bool, out: &mut Vec<SegmentMargin>) {
    if !previous_header && !text.contains("毛利率") {
        return;
    }
    let Some(year) = patterns::annual_title().captures(text) else {
        return;
    };
    let mut header = String::new();
    let mut active = previous_header;
    let mut header_page = if previous_header { page - 1 } else { page };
    for line in text.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if line.contains("营业收入")
            || line.contains("营业成本")
            || line.contains("毛利率")
            || (!header.is_empty() && line.contains("增减") && !line.contains('%'))
        {
            header.push_str(line);
            header.push('\n');
            active = is_header(&header);
            header_page = page;
            continue;
        }
        if !active || line.starts_with(['注', '（', '(']) {
            if !line.contains("增减") {
                header.clear();
                active = false;
            }
            continue;
        }
        let Some(c) = patterns::segment_row().captures(line) else {
            continue;
        };
        let (Some(revenue), Some(cost), Some(margin_pct), Some(change_pp)) =
            (amount(&c[2]), amount(&c[3]), amount(&c[4]), amount(&c[5]))
        else {
            continue;
        };
        if revenue <= Decimal::ZERO || cost < Decimal::ZERO {
            continue;
        }
        let calculated = revenue
            .checked_sub(cost)
            .and_then(|s| s.checked_div(revenue))
            .and_then(|v| v.checked_mul(Decimal::ONE_HUNDRED));
        if calculated.is_none_or(|n| numbers::display(n, margin_pct.scale()) != margin_pct) {
            continue;
        }
        let item = SegmentMargin {
            file: file.into(),
            page,
            header_page,
            year: year[1].into(),
            segment: c[1].into(),
            margin_pct,
            change_pp,
        };
        if !out.contains(&item) {
            out.push(item);
        }
    }
}

/// Use layout only to join fragments of a single cell. All words and all
/// values come from the original page. Keep line indices for page focus.
pub fn aligned_page<'a>(text: &'a str, page: &serde_json::Value) -> std::borrow::Cow<'a, str> {
    use std::borrow::Cow;
    let Some(layout) = page.get("wrapped_rows") else {
        return Cow::Borrowed(text);
    };
    let Ok(spans) = serde_json::from_value::<Vec<(usize, usize, usize, bool)>>(layout.clone())
    else {
        return Cow::Borrowed(text);
    };
    let mut lines = text.split('\n').map(Cow::Borrowed).collect::<Vec<_>>();
    let mut last = 0;
    for (start, middle, end, named) in spans {
        if start < last || start > middle || middle >= end || end > lines.len() {
            return Cow::Borrowed(text);
        }
        let (piece, values) = if named {
            let Some(pair) = lines[middle].trim().split_once(char::is_whitespace) else {
                return Cow::Borrowed(text);
            };
            pair
        } else {
            ("", lines[middle].trim())
        };
        let mut name = String::new();
        for (i, s) in lines[start..end].iter().enumerate() {
            let word = if i + start == middle { piece } else { s.trim() };
            if word.contains(char::is_whitespace) {
                return Cow::Borrowed(text);
            }
            name.push_str(word);
        }
        let row = format!("{name} {}", values.trim());
        lines[start..end].fill(Cow::Borrowed(""));
        lines[middle] = Cow::Owned(row);
        last = end;
    }
    Cow::Owned(lines.join("\n"))
}

/// A page-bound reading aid, never a RootFact. Rely on the original text
/// for interpretation, including the header when the row spans pages.
pub fn segment_margins(r: &VerifyRequest) -> Vec<SegmentMargin> {
    let mut pages = std::collections::BTreeMap::new();
    for t in r.evidence.iter().chain(&r.previous_evidence) {
        let v = &t.result;
        let (Some(file), Some(page), Some(text)) =
            (v["file"].as_str(), v["page"].as_u64(), v["text"].as_str())
        else {
            continue;
        };
        if t.name == "pdf_read"
            && crate::evidence::valid_receipt(t)
            && t.args["mode"] == "page"
            && t.args["page"] == page
            && t.args["file"] == file
            && page > 0
            && r.materials
                .get(file)
                .is_some_and(|m| v["version"] == m.version && v["sha256"] == m.sha256)
        {
            // The first chunk is the only one containing the page heading.
            if t.args["offset"].as_u64().unwrap_or(0) == 0 {
                pages.insert(
                    (file, page),
                    (aligned_page(text, v), v["nextOffset"].is_null()),
                );
            }
        }
    }
    let mut out = Vec::new();
    for (&(file, page), (text, _)) in &pages {
        let previous_header = pages
            .get(&(file, page - 1))
            .is_some_and(|(prev, complete)| {
                let year = |s: &str| {
                    patterns::annual_title()
                        .captures(s)
                        .map(|c| c[1].to_owned())
                };
                *complete
                    && segment_header_at_end(prev)
                    && segment_continuation(text)
                    && year(prev) == year(text)
            });
        rows(file, page, text, previous_header, &mut out);
    }
    out
}

fn topic(row: &SegmentMargin, text: &str) -> bool {
    if text.contains(&row.segment) {
        return true;
    }
    ["行业", "系统", "业务", "产品", "板块"].iter().any(|s| {
        row.segment
            .strip_suffix(s)
            .is_some_and(|k| k.chars().count() >= 2 && text.contains(k))
    })
}

// Fall back to a user's topic only for a bare "毛利率…" in the same
// discussion. An unrelated entity or a hypothetical never inherits a row.
fn select<'a>(
    rows: &'a [SegmentMargin],
    prefix: &str,
    r: &VerifyRequest,
) -> Option<&'a SegmentMargin> {
    // A product label can occur in several issuers' reports. Do not
    // silently give one of them ownership of the other issuer's assertion.
    if r.materials
        .keys()
        .filter(|f| f.to_ascii_lowercase().ends_with(".pdf"))
        .count()
        > 1
    {
        return None;
    }
    let bare = prefix.trim().is_empty()
        || matches!(prefix.trim(), "本期" | "本年" | "该业务" | "其" | "该分部");
    let mut scopes = std::iter::once(prefix).chain(
        std::iter::once(&r.question)
            .chain(r.prior_questions.iter().rev().take(3))
            .filter(|q| bare && !patterns::scenario().is_match(q))
            .map(String::as_str),
    );
    let scope = scopes.find(|s| rows.iter().any(|row| topic(row, s)))?;
    let explicit = rows.iter().any(|row| scope.contains(&row.segment));
    let mut found = rows.iter().filter(|row| {
        if explicit {
            scope.contains(&row.segment)
        } else {
            topic(row, scope)
        }
    });
    let first = found.next()?;
    if found.any(|x| {
        x.file != first.file
            || x.year != first.year
            || x.margin_pct != first.margin_pct
            || x.change_pp != first.change_pp
    }) {
        return None;
    }
    if patterns::financial_period()
        .find_iter(scope)
        .any(|y| !y.as_str().contains(&first.year))
    {
        return None;
    }
    Some(first)
}

pub(crate) fn check(
    doc: &Document,
    r: &VerifyRequest,
    rows: &[SegmentMargin],
    out: &mut VerifyReport,
) {
    for s in doc
        .blocks
        .iter()
        .flat_map(|b| b.text.split(['。', '；', ';', '\n', '？', '！']))
    {
        if !s.contains("毛利率") || patterns::valuation_example().is_match(s) {
            continue;
        }
        let compact = s.split_whitespace().collect::<String>();
        if let Some(m) = patterns::margin_shortcut().find(&compact) {
            if !patterns::denial().is_match(&compact) && !compact.contains("不成立") {
                out.block(Code::AccountingError,m.as_str(),"两个降幅之差不能直接当作毛利率的百分点变化。同口径下，新毛利率 = 1 − (1 − 原毛利率) × (1 + 单位成本变动率) ÷ (1 + 售价变动率)，再减原毛利率。需排除产品组合变化。");
            }
        }
        if rows.is_empty()
            || patterns::scenario().is_match(&r.question)
            || r.scenario
            || patterns::conditional_margin().is_match(s)
        {
            continue;
        }
        for c in patterns::stated_margin().captures_iter(s) {
            let m = c.get(0).unwrap();
            let prefix = s[..m.start()].rsplit(['：', ':']).next().unwrap_or("");
            if patterns::denial().is_match(prefix)
                || patterns::denial().is_match(s[m.end()..].split('，').next().unwrap_or(""))
            {
                continue;
            }
            let Some(row) = select(rows, prefix, r) else {
                continue;
            };
            let Some(mut n) = numbers::scan(&c["amount"]).next() else {
                continue;
            };
            let verb = c.name("verb").map_or("", |v| v.as_str());
            let (expected, kind) = match n.unit {
                Unit::PercentagePoints if !verb.ends_with('至') => {
                    if verb.starts_with(['下', '减', '降', '回']) {
                        n.value = -n.value.abs();
                    }
                    (row.change_pp, "同比变化（百分点）")
                }
                Unit::Percent
                    if (verb.is_empty() && !m.as_str().contains("同比"))
                        || verb.ends_with('至') =>
                {
                    (row.margin_pct, "毛利率（%）")
                }
                _ => continue,
            };
            if !numbers::rounded(expected, &n) {
                // Text columns (particularly continued tables) cannot
                // independently establish the financial scope of the claim.
                out.issue(crate::Severity::Warning, Code::ColumnMismatch, m.as_str(),
                    format!("请对照{} 物理页{}的列头和第{}页的{}年{}原行，复核{}是否为{}。原行候选为{}%、变动{}个百分点。",
                        row.file,row.header_page,row.page,row.year,row.segment,kind,expected,row.margin_pct,row.change_pp));
            }
        }
    }
}
