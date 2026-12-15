//! A scalar without unambiguous source axes is never a reusable table fact.
use crate::{CellRef, Decimal, Period, Unit};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Measure {
    Amount,
    Ratio,
    YoY,
    Points,
    Quantity,
    PerShare,
    Multiple,
}
impl Measure {
    pub fn from_unit(unit: Unit) -> Option<Self> {
        use Unit::*;
        Some(match unit {
            Yuan | QianYuan | WanYuan | BaiWanYuan | YiYuan | WanYiYuan => Self::Amount,
            Percent | DecimalRatio => Self::Ratio,
            PercentagePoints => Self::Points,
            Unit::PerShare => Self::PerShare,
            Unit::Multiple => Self::Multiple,
            // A generic count cannot distinguish people, days and goods.
            Count | Unknown | PricePerGB | PricePerGb => return None,
            _ => Self::Quantity,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellOrigin {
    /// None for a workbook. PDF coordinates count physical pages from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<u64>,
    pub table: String,
    pub row: u32,
    pub col: u32,
    pub row_label: String,
    pub headers: Vec<String>,
    /// Printed reporting period for relative PDF columns, never from a filename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_period: Option<Period>,
    pub measure: Measure,
    pub raw_text: String,
    /// PDF rectangle in tenths of a point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[i32; 4]>,
}
impl CellOrigin {
    pub fn pdf_locator(&self) -> Option<String> {
        Some(format!(
            "p{}#{}:R{}C{}",
            self.page?, self.table, self.row, self.col
        ))
    }
    fn column_period(&self, header: &str) -> Option<Period> {
        let heading: String = header.split_whitespace().collect();
        let (p, basis) = Period::with_basis(&heading);
        if basis == crate::BasisType::Forecast {
            return None;
        }
        if !matches!(p, Period::Raw(_)) {
            return Some(p);
        }
        self.page?;
        let report = self.report_period.as_ref()?;
        match (heading.as_str(), report) {
            ("本报告期", Period::Annual(_) | Period::Half(_, 1)) => Some(report.clone()),
            ("上年同期", Period::Annual(_) | Period::Half(_, 1)) => report.previous_year(),
            (col, Period::Annual(year)) => ["第一季度", "第二季度", "第三季度", "第四季度"]
                .iter()
                .position(|&q| q == col)
                .map(|i| Period::Quarter(*year, i as u8 + 1)),
            _ => None,
        }
    }
    pub fn has_axes(&self, metric: &str, period: &Period) -> bool {
        let Some(suffix) = self.row_label.strip_prefix(metric) else {
            return false;
        };
        let tail = suffix.trim();
        if metric.trim().is_empty()
            || !tail.is_empty()
                && !tail
                    .strip_prefix(['（', '('])
                    .and_then(|s| s.strip_suffix(['）', ')']))
                    .is_some_and(|s| Unit::declared(s) != Unit::Unknown)
        {
            return false;
        }
        match (self.measure, self.headers.as_slice()) {
            (Measure::YoY, [this, prior, label]) if self.page.is_some() => {
                self.column_period(this).as_ref() == Some(period)
                    && period
                        .previous_year()
                        .is_some_and(|p| self.column_period(prior) == Some(p))
                    && matches!(
                        label
                            .split_whitespace()
                            .collect::<String>()
                            .to_ascii_lowercase()
                            .as_str(),
                        "同比增减" | "同比增长" | "本年比上年增减" | "本期比上年同期增减" | "yoy"
                    )
            }
            (Measure::YoY, _) => false,
            (_, [header]) => self.column_period(header).as_ref() == Some(period),
            _ => false,
        }
    }
    pub fn matches(&self, locator: &str, unit: Unit, value: Decimal) -> bool {
        if self.row == 0
            || self.col == 0
            || self.table.trim().is_empty()
            || self.row_label.trim().is_empty()
            || self.headers.is_empty()
            || self.headers.iter().any(|h| h.trim().is_empty())
            || !(Measure::from_unit(unit) == Some(self.measure)
                || self.measure == Measure::YoY
                    && matches!(unit, Unit::Percent | Unit::DecimalRatio))
        {
            return false;
        }
        if let Some(page) = self.page {
            let raw = self
                .raw_text
                .replace([',', ' '], "")
                .replace(['−', '－'], "-");
            let bracketed = raw
                .strip_prefix(['(', '（'])
                .and_then(|x| x.strip_suffix([')', '）']));
            let value_text = bracketed.unwrap_or(&raw);
            let amount = match unit {
                Unit::Percent => value_text.strip_suffix(['%', '％']),
                Unit::PercentagePoints => value_text.strip_suffix("个百分点"),
                _ => Some(value_text),
            };
            let number = amount.and_then(|s| s.parse::<Decimal>().ok()).map(|v| {
                if bracketed.is_some() {
                    -v
                } else {
                    v
                }
            });
            return page != 0
                && self.pdf_locator().as_deref() == Some(locator)
                && self.bbox.is_some_and(|[x, y, r, b]| x < r && y < b)
                && number == Some(value);
        }
        self.bbox.is_none()
            && self.raw_text.parse::<Decimal>().ok() == Some(value)
            && locator.parse::<CellRef>().is_ok_and(|c| {
                c.sheet == self.table && c.coord.row == self.row && c.coord.col == self.col
            })
    }
}
