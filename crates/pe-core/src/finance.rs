use regex::Regex;
use rust_decimal::{Decimal, RoundingStrategy};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum BasisType {
    Actual,
    Forecast,
    Assumption,
    #[default]
    Unknown,
}
#[derive(Clone, Debug, Eq, PartialEq, Hash, Serialize, Deserialize)]
pub enum Period {
    Annual(i32),
    Quarter(i32, u8),
    Half(i32, u8),
    NineMonth(i32),
    Date(String),
    Raw(String),
}
static YEAR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?:FY)?((?:19|20|21)\d{2})(?:年)?(.*)$").unwrap());
static US_Q: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([1-4])Q(\d{2}|\d{4})$").unwrap());
static ISO: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\d{4}-(0[1-9]|1[0-2])-(0[1-9]|[12]\d|3[01])$").unwrap());
impl Period {
    pub fn parse(s: &str) -> Self {
        Self::with_basis(s).0
    }
    pub fn is_same_period(&self, other: &Self) -> bool {
        self == other
    }
    pub fn with_basis(input: &str) -> (Self, BasisType) {
        let upper = input.trim().to_ascii_uppercase().replace(' ', "");
        if ISO.is_match(&upper) {
            return (Self::Date(upper), BasisType::Unknown);
        }
        let (s, basis) = [
            ("预测", BasisType::Forecast),
            ("实际", BasisType::Actual),
            ("E", BasisType::Forecast),
            ("A", BasisType::Actual),
        ]
        .iter()
        .find_map(|(suffix, b)| upper.strip_suffix(suffix).map(|s| (s, *b)))
        .unwrap_or((&upper, BasisType::Unknown));
        if let Some(c) = US_Q.captures(s) {
            let mut y: i32 = c[2].parse().unwrap();
            if c[2].len() == 2 {
                y += 2000
            }
            return (Self::Quarter(y, c[1].parse().unwrap()), basis);
        }
        if let Some(c) = YEAR.captures(s) {
            let y = c[1].parse().unwrap();
            let period = match &c[2] {
                "" | "全年" => Self::Annual(y),
                "Q1" | "第一季度" | "一季度" => Self::Quarter(y, 1),
                "Q2" | "第二季度" | "二季度" => Self::Quarter(y, 2),
                "Q3" | "第三季度" | "三季度" => Self::Quarter(y, 3),
                "Q4" | "第四季度" | "四季度" => Self::Quarter(y, 4),
                "H1" | "上半年" => Self::Half(y, 1),
                "H2" | "下半年" => Self::Half(y, 2),
                "前三季度" | "前九个月" | "9M" => Self::NineMonth(y),
                _ => return (Self::Raw(input.into()), BasisType::Unknown),
            };
            return (period, basis);
        }
        (Self::Raw(input.into()), BasisType::Unknown)
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Currency {
    Cny,
    Hkd,
    Usd,
    #[default]
    Unknown,
}
impl Currency {
    pub fn parse(s: &str) -> Self {
        let s = s.to_uppercase();
        for (names, c) in [
            (&["港元", "港币", "HKD", "HK$"][..], Self::Hkd),
            (&["人民币", "RMB", "CNY"][..], Self::Cny),
            (&["美元", "美金", "USD", "US$"][..], Self::Usd),
        ] {
            if names.iter().any(|n| s.contains(n)) {
                return c;
            }
        }
        Self::Unknown
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Unit {
    Yuan,
    QianYuan,
    WanYuan,
    BaiWanYuan,
    YiYuan,
    WanYiYuan,
    Percent,
    DecimalRatio,
    PercentagePoints,
    Multiple,
    Shares,
    WanShares,
    BaiWanShares,
    YiShares,
    PerShare,
    Gigabit,
    Gigabyte,
    PricePerGb,
    PricePerGB,
    Count,
    #[default]
    Unknown,
}
impl Unit {
    pub fn parse(s: &str) -> Self {
        let s = s.replace(' ', "");
        for (names, unit) in [
            (&["元/GB"][..], Self::PricePerGB),
            (&["元/Gb"][..], Self::PricePerGb),
            (&["GB"][..], Self::Gigabyte),
            (&["Gb"][..], Self::Gigabit),
            (&["元/股", "每股"][..], Self::PerShare),
            (&["万亿元"][..], Self::WanYiYuan),
            (&["百万元"][..], Self::BaiWanYuan),
            (&["亿元"][..], Self::YiYuan),
            (&["万元"][..], Self::WanYuan),
            (&["千元"][..], Self::QianYuan),
            (&["元"][..], Self::Yuan),
            (&["百万股"][..], Self::BaiWanShares),
            (&["亿股"][..], Self::YiShares),
            (&["万股"][..], Self::WanShares),
            (&["股"][..], Self::Shares),
            (&["个百分点", "p.p."][..], Self::PercentagePoints),
            (&["%", "％", "百分比"][..], Self::Percent),
            (&["ratio"][..], Self::DecimalRatio),
            (&["倍"][..], Self::Multiple),
            (&["个", "件"][..], Self::Count),
        ] {
            if names.iter().any(|n| s.contains(n)) {
                return unit;
            }
        }
        Self::Unknown
    }
    fn dimension(self) -> Option<(u8, Decimal)> {
        use Unit::*;
        let (d, m): (u8, i64) = match self {
            Yuan => (0, 1),
            QianYuan => (0, 1_000),
            WanYuan => (0, 10_000),
            BaiWanYuan => (0, 1_000_000),
            YiYuan => (0, 100_000_000),
            WanYiYuan => (0, 1_000_000_000_000),
            Percent => return Some((1, Decimal::new(1, 2))),
            DecimalRatio => (1, 1),
            PercentagePoints => (2, 1),
            Multiple => (3, 1),
            Shares => (4, 1),
            WanShares => (4, 10_000),
            BaiWanShares => (4, 1_000_000),
            YiShares => (4, 100_000_000),
            PerShare => (5, 1),
            PricePerGb => (6, 8),
            PricePerGB => (6, 1),
            Count => (7, 1),
            Gigabit => (8, 1),
            Gigabyte => (8, 8),
            Unknown => return None,
        };
        Some((d, Decimal::from(m)))
    }
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Quantity {
    pub value: Decimal,
    pub unit: Unit,
    pub currency: Currency,
}
impl Quantity {
    pub fn converted(&self, unit: Unit) -> Option<Decimal> {
        let (a, f) = self.unit.dimension()?;
        let (b, g) = unit.dimension()?;
        if a != b {
            return None;
        }
        if self.unit == unit {
            return Some(self.value);
        }
        self.value.checked_mul(f)?.checked_div(g)
    }
    pub fn equivalent(&self, other: &Self) -> bool {
        self.currency == other.currency && self.converted(other.unit) == Some(other.value)
    }
    pub fn matches_display(&self, shown: &Self, places: u32) -> bool {
        self.currency == shown.currency
            && places <= 28
            && self.converted(shown.unit).is_some_and(|n| {
                n.round_dp_with_strategy(places, RoundingStrategy::MidpointAwayFromZero)
                    == shown.value
            })
    }
}
