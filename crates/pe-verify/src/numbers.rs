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
pub(crate) fn written_unit(s: &str) -> Unit {
    match s {
        "千元" => Unit::QianYuan,
        "萬元" => Unit::WanYuan,
        "百萬元" => Unit::BaiWanYuan,
        "億元" => Unit::YiYuan,
        "百分點" | "個百分點" | "百分点" => Unit::PercentagePoints,
        x if x.eq_ignore_ascii_case("pct") => Unit::PercentagePoints,
        "笔" | "筆" | "天" | "行" | "列" | "件" | "款" | "人" | "台" => Unit::Count,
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
            let u = c.name("u");
            if value.is_sign_negative()
                && text[..literal.start()]
                    .trim_end()
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_ascii_digit() || "%％)）元股".contains(c))
            {
                value = -value;
            }
            let end = u.map_or(literal.end(), |m| m.end());
            let unit = written_unit(u.map_or("", |m| m.as_str()));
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
pub fn rounded(n: Decimal, shown: &Number) -> bool {
    n.round_dp_with_strategy(shown.places, RoundingStrategy::MidpointAwayFromZero) == shown.value
}
pub fn converted(value: Decimal, from: Unit, to: Unit) -> Option<Decimal> {
    if from == to || to == Unit::Unknown || from == Unit::Unknown {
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
    converted(value, unit, n.unit).is_some_and(|x| rounded(x, n))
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
