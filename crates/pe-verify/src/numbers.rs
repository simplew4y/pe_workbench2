use crate::patterns;
use pe_core::{Currency, Decimal, Quantity, Unit};
use rust_decimal::RoundingStrategy;

#[derive(Debug, Clone)]
pub struct Number {
    pub value: Decimal,
    pub unit: Unit,
    pub places: u32,
    pub start: usize,
    pub end: usize,
    pub raw: String,
}
impl Number {
    pub(crate) fn unresolved_scale(&self, text: &str) -> bool {
        self.unit == Unit::Unknown
            && text[self.end..]
                .trim_start()
                .starts_with(['百', '千', '万', '亿'])
    }
    pub(crate) fn count_label(&self) -> Option<char> {
        if self.unit != Unit::Count {
            return None;
        }
        self.raw
            .chars()
            .last()
            .map(|c| if c == '筆' { '笔' } else { c })
    }
}
/// Only count units carry a separate multiplier. Currency and shares retain
/// their native Unit scales throughout the verifier.
pub(crate) fn count_multiplier(s: &str) -> Option<Decimal> {
    let suffix = patterns::count_suffix().find(s)?.as_str();
    let magnitude = suffix.trim_end_matches(suffix.chars().last()?);
    let factor: i64 = match magnitude {
        "百" => 100,
        "千" => 1_000,
        "万" => 10_000,
        "十万" => 100_000,
        "百万" => 1_000_000,
        "千万" => 10_000_000,
        "亿" => 100_000_000,
        "万亿" => 1_000_000_000_000,
        _ => return None,
    };
    Some(Decimal::from(factor))
}
pub(crate) fn written_unit(s: &str) -> Unit {
    match s {
        "千元" => Unit::QianYuan,
        "萬元" => Unit::WanYuan,
        "百萬元" => Unit::BaiWanYuan,
        "億元" => Unit::YiYuan,
        "百分點" | "個百分點" | "百分点" => Unit::PercentagePoints,
        x if x.eq_ignore_ascii_case("pct") => Unit::PercentagePoints,
        "笔" | "筆" | "天" | "行" | "列" | "件" | "款" | "人" | "台" => Unit::Count,
        x if patterns::count_suffix().is_match(x) => Unit::Count,
        "GB" => Unit::Gigabyte,
        "Gb" => Unit::Gigabit,
        x => Unit::parse(x),
    }
}
pub fn scan(text: &str) -> impl Iterator<Item = Number> + '_ {
    patterns::number_with_unit()
        .captures_iter(text)
        .filter_map(|c| {
            let literal = c.name("n")?;
            let s = literal.as_str().replace(',', "").replace(['－', '−'], "-");
            let mut value = s.parse::<Decimal>().ok()?;
            // A count classifier cannot be the first character of a currency.
            let u = c
                .name("u")
                .filter(|m| !m.as_str().ends_with('人') || !text[m.end()..].starts_with("民币"));
            let before = text[..literal.start()].trim_end();
            if value.is_sign_negative()
                && (before
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_digit() || "%％)）元股".contains(c))
                    || patterns::count_suffix().is_match(before))
            {
                value = -value;
            }
            let end = u.map_or(literal.end(), |m| m.end());
            let unit = written_unit(u.map_or("", |m| m.as_str()));
            if let Some(scale) = u.and_then(|u| count_multiplier(u.as_str())) {
                value = value.checked_mul(scale)?;
            }
            Some(Number {
                value,
                unit,
                places: s.split_once('.').map_or(0, |(_, f)| f.len() as u32),
                start: literal.start(),
                end,
                raw: text[literal.start()..end].to_string(),
            })
        })
}
pub fn is_money(u: Unit) -> bool {
    matches!(
        u,
        Unit::Yuan
            | Unit::QianYuan
            | Unit::WanYuan
            | Unit::BaiWanYuan
            | Unit::YiYuan
            | Unit::WanYiYuan
    )
}
pub fn is_shares(u: Unit) -> bool {
    matches!(
        u,
        Unit::Shares | Unit::WanShares | Unit::BaiWanShares | Unit::YiShares
    )
}
pub fn rounded(n: Decimal, shown: &Number) -> bool {
    display(n, shown.places) == shown.value
}
pub(crate) fn display(value: Decimal, places: u32) -> Decimal {
    value.round_dp_with_strategy(places, RoundingStrategy::MidpointAwayFromZero)
}
pub fn converted(value: Decimal, from: Unit, to: Unit) -> Option<Decimal> {
    if from == to {
        return Some(value);
    }
    Quantity {
        value,
        unit: from,
        currency: Currency::Unknown,
    }
    .converted(to)
}
pub fn matches(value: Decimal, unit: Unit, n: &Number) -> bool {
    if unit == Unit::Unknown || n.unit == Unit::Unknown {
        return unit == n.unit && n.value == value;
    }
    converted(value, unit, n.unit).is_some_and(|x| rounded(x, n))
}
/// Document addresses and calendar dates have their own checks. Exclude
/// complete spans, never a number just because it looks like a long ID.
pub(crate) fn metadata_spans(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut spans = patterns::source_url()
        .find_iter(text)
        .map(|m| m.range())
        .collect::<Vec<_>>();
    // Q1, H2 and their Chinese equivalents refer to subperiods. The
    // final digit must not become an independent financial claim.
    spans.extend(
        patterns::financial_period()
            .find_iter(text)
            .filter(|m| {
                matches!(
                    pe_core::Period::parse(m.as_str()),
                    pe_core::Period::Quarter(..)
                        | pe_core::Period::Half(..)
                        | pe_core::Period::NineMonth(_)
                )
            })
            .map(|m| m.range()),
    );
    for m in patterns::calendar_token().find_iter(text) {
        if text[..m.start()].ends_with(|ch: char| ch.is_ascii_digit())
            || text[m.end()..].starts_with(|ch: char| ch.is_ascii_digit())
        {
            continue;
        }
        let token = m.as_str();
        if token.ends_with('年')
            || matches!(
                pe_core::Period::parse(&token.replace(['/', '.'], "-")),
                pe_core::Period::Date(_)
            )
        {
            spans.push(m.range());
        }
    }
    spans
}

pub fn metadata(text: &str, n: &Number) -> bool {
    let before = &text[..n.start];
    let after = &text[n.end..];
    if n.unit == Unit::Unknown && patterns::address_prefix().is_match(before) {
        return true;
    }
    if n.unit != Unit::Unknown {
        return false;
    }
    if after
        .trim_start()
        .starts_with(['年', '月', '日', '页', '頁', '季'])
    {
        return true;
    }
    before.ends_with(['第', '页', '頁'])
        || before.trim_end().ends_with("版本")
        || (before.trim().is_empty() && after.starts_with(['.', '、', ')', '）']))
        || (n.value >= Decimal::from(1900)
            && n.value <= Decimal::from(2199)
            && after.starts_with(['Q', 'H']))
}
