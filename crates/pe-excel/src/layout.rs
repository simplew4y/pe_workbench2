use crate::{Error, Result, Sheet, Style, Value, Workbook};
use pe_core::{BasisType, CellCoord, CellRange, CellRef, Currency, Decimal, Period, Unit};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
#[derive(Clone, Debug, Default)]
pub struct RowLayout {
    pub metric: String,
    /// Present only below an explicit header, with a literal label to the left.
    pub source_label: Option<String>,
    pub unit: Unit,
    pub entity: Option<String>,
    pub currency: Currency,
    pub section: Option<String>,
    pub indent: u32,
    pub assumption: bool,
    pub balance_check: bool,
}
#[derive(Clone, Debug, Default)]
pub struct Header {
    pub columns: BTreeMap<u32, (Period, BasisType)>,
}
#[derive(Default)]
pub(crate) struct LayoutContext {
    entity: Option<String>,
    currency: Currency,
    unit: Unit,
    section: Option<String>,
    in_table: bool,
}
fn issuer(title: &str) -> Option<String> {
    let (first, _) = title
        .split_once(['（', '(', '·', '|'])
        .unwrap_or((title, ""));
    let first = first.trim();
    let marked = first
        .split_once([':', '：'])
        .filter(|(key, _)| matches!(key.trim(), "主体" | "公司名称" | "Entity" | "Issuer"));
    let value = marked.map_or(first, |(_, name)| name).trim();
    let titled = ["经营数据", "经营模型", "经营简表", "财务模型", "财务报表"]
        .iter()
        .find_map(|tail| value.strip_suffix(tail));
    let entity = titled.unwrap_or(value).trim();
    (!entity.is_empty()
        && !entity.contains(['：', ':', '\n', '\r'])
        && (entity.ends_with("公司") || marked.is_some() || titled.is_some()))
    .then(|| entity.to_owned())
}
fn metric_unit(s: &str) -> (String, Unit) {
    if let Some(i) = s.rfind(['（', '(']) {
        if let Some(tag) = s[i..]
            .trim_start_matches(['（', '('])
            .strip_suffix(['）', ')'])
        {
            let u = Unit::declared(tag);
            if u != Unit::Unknown {
                return (s[..i].trim().into(), u);
            }
        }
    }
    (s.trim().into(), Unit::Unknown)
}
pub(crate) fn layout_row(
    sheet: &mut Sheet,
    styles: &[Style],
    ctx: &mut LayoutContext,
    row: u32,
    cols: &[CellCoord],
    outline: u32,
) {
    let first = cols
        .iter()
        .filter_map(|k| sheet.cells.get(k).map(|c| (*k, c)))
        .find(|(_, c)| matches!(&c.value,Value::Text(t) if !t.trim().is_empty()));
    let Some((label_coord, first_c)) = first else {
        let mut years = Header::default();
        if cols.len() < 2 {
            return;
        }
        for coord in cols {
            let cell = &sheet.cells[coord];
            let Some(d) = cell.value.decimal() else {
                return;
            };
            if cell.formula.is_some()
                || !d.fract().is_zero()
                || d < Decimal::from(1900)
                || d > Decimal::from(2199)
            {
                return;
            }
            years
                .columns
                .insert(coord.col, Period::with_basis(&d.to_string()));
        }
        if years
            .columns
            .values()
            .collect::<std::collections::HashSet<_>>()
            .len()
            > 1
        {
            // Number-only rows can also be data. Preserve the tentative period
            // for navigation but never use it for an authoritative binding.
            ctx.in_table = false;
            sheet.headers.insert(row, years);
        }
        return;
    };
    let Value::Text(title) = &first_c.value else {
        return;
    };
    let title = title.trim();
    let mut header = Header::default();
    let maybe_number_year =
        matches!(title, "指标" | "项目" | "年份" | "期间" | "年度") || issuer(title).is_some();
    for k in cols {
        let Some(cell) = sheet.cells.get(k) else {
            continue;
        };
        let raw = match &cell.value {
            Value::Text(t)
                if t.as_bytes()
                    .first()
                    .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'F' | b'f')) =>
            {
                t.clone()
            }
            Value::Number(n)
                if maybe_number_year
                    && n.fract().is_zero()
                    && *n >= Decimal::from(1900)
                    && *n <= Decimal::from(2199) =>
            {
                n.to_string()
            }
            _ => continue,
        };
        let (p, b) = Period::with_basis(&raw);
        if !matches!(p, Period::Raw(_)) {
            header.columns.insert(k.col, (p, b));
        }
    }
    let data = cols.iter().any(|k| {
        sheet
            .cells
            .get(k)
            .is_some_and(|c| c.formula.is_some() || matches!(c.value, Value::Number(_)))
    });
    if !data || !header.columns.is_empty() {
        // A section, sub-header or new issuer interrupts a simple table.
        ctx.in_table = false;
        for coord in cols {
            if let Value::Text(label) = &sheet.cells[coord].value {
                if let Some(e) = issuer(label) {
                    if ctx.entity.as_ref() != Some(&e) {
                        ctx.unit = Unit::Unknown;
                        ctx.currency = Currency::Unknown;
                    }
                    ctx.entity = sheet.cells[coord].formula.is_none().then_some(e)
                }
                let currency = Currency::parse(label);
                if currency != Currency::Unknown {
                    ctx.currency = currency
                }
                if let Some((_, declaration)) = label.rsplit_once("单位") {
                    let unit = declaration
                        .split(['；', ';', '\n'])
                        .next()
                        .unwrap_or_default();
                    ctx.unit = Unit::declared(unit.trim().trim_start_matches([':', '：']));
                }
            }
        }
        if !header.columns.is_empty() {
            ctx.in_table = maybe_number_year
                && header.columns.keys().all(|&col| col > label_coord.col)
                && cols.iter().all(|k| sheet.cells[k].formula.is_none())
                && header.columns.values().collect::<HashSet<_>>().len() == header.columns.len();
            sheet.headers.insert(row, header);
            return;
        }
        if !title.contains("单位") && issuer(title).is_none() {
            ctx.section = Some(title.to_string())
        }
        return;
    }
    let (metric, unit) = metric_unit(title);
    let row_currency = Currency::parse(title);
    let balance_check = cols.iter().any(|coord| {
        matches!(&sheet.cells[coord].value, Value::Text(label)
            if matches!(label.trim().to_ascii_lowercase().as_str(),
            "check" | "balance check" | "平衡校验" | "勾稽校验"))
    });
    let indent = styles.get(first_c.style).map_or(0, |s| s.indent)
        + outline
        + if let Value::Text(raw) = &first_c.value {
            (raw.len() - raw.trim_start().len()) as u32
        } else {
            0
        };
    sheet.rows.insert(
        row,
        RowLayout {
            source_label: (ctx.in_table
                && first_c.formula.is_none()
                && !title.contains(['\n', '\r'])
                && cols.iter().all(|k| {
                    k.col > label_coord.col || !matches!(sheet.cells[k].value, Value::Number(_))
                }))
            .then(|| title.to_string()),
            metric,
            unit: if unit == Unit::Unknown {
                ctx.unit
            } else {
                unit
            },
            entity: ctx.entity.clone(),
            currency: if row_currency == Currency::Unknown {
                ctx.currency
            } else {
                row_currency
            },
            balance_check,
            section: ctx.section.clone(),
            indent,
            assumption: title.contains("假设") || title.to_ascii_lowercase().contains("assumption"),
        },
    );
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CellFact {
    #[serde(rename = "ref")]
    pub reference: CellRef,
    pub entity: Option<String>,
    pub metric: String,
    pub period: Option<Period>,
    #[serde(default)]
    pub column_header: Option<String>,
    #[serde(default)]
    pub row_label: Option<String>,
    pub basis_type: BasisType,
    pub raw_value: Value,
    pub display_value: String,
    pub unit: Unit,
    pub display_unit: Unit,
    pub currency: Currency,
    pub formula: Option<String>,
    pub is_hardcoded: bool,
    pub upstream_refs: Vec<CellRef>,
    pub downstream_refs: Vec<CellRef>,
    pub section: Option<String>,
    pub indent: u32,
}
impl Workbook {
    pub fn fact(&self, r: &CellRef) -> Option<CellFact> {
        self.fact_with_value(r, &self.cell(r)?.value)
    }
    /// Format a freshly calculated value with its original style and metadata.
    pub fn fact_with_value(&self, r: &CellRef, value: &Value) -> Option<CellFact> {
        let resolved = self.resolved(r);
        let r = resolved.as_ref();
        let sh = self.sheets.get(&r.sheet)?;
        let c = sh.cells.get(&r.coord)?;
        let layout = sh.rows.get(&r.coord.row);
        let period = sh
            .headers
            .range(..=r.coord.row)
            .next_back()
            .and_then(|(row, h)| {
                let col = if h.columns.contains_key(&r.coord.col) {
                    r.coord.col
                } else {
                    sh.merges
                        .iter()
                        .find(|m| {
                            m.start.row == *row && (m.start.col..=m.end.col).contains(&r.coord.col)
                        })?
                        .start
                        .col
                };
                let key = CellCoord { row: *row, col };
                let header = sh.cells.get(&key)?;
                let title = (col == r.coord.col
                    && header.formula.is_none()
                    && !sh.merges.iter().any(|m| {
                        m.start.row <= *row
                            && m.end.row >= *row
                            && (m.start.col..=m.end.col).contains(&col)
                    }))
                .then(|| header.value.text());
                Some((h.columns.get(&col)?, title))
            });
        let style = self.styles.get(c.style);
        let mut unit = layout.map_or(Unit::Unknown, |x| x.unit);
        let (mut display, mut display_unit) = (value.text(), unit);
        if let Value::Number(n) = *value {
            if let Some(dp) = style.and_then(|s| s.percent_places) {
                unit = Unit::DecimalRatio;
                display_unit = Unit::Percent;
                if let Some(v) = n.checked_mul(Decimal::ONE_HUNDRED) {
                    let rounded = v.round_dp_with_strategy(
                        dp,
                        rust_decimal::RoundingStrategy::MidpointAwayFromZero,
                    );
                    display = format!("{rounded:.dp$}%", dp = dp as usize)
                }
            } else if let Some(dp) = style.and_then(|s| s.decimal_places) {
                let rounded = n.round_dp_with_strategy(
                    dp,
                    rust_decimal::RoundingStrategy::MidpointAwayFromZero,
                );
                display = format!("{rounded:.dp$}", dp = dp as usize)
            }
        }
        let label = layout.and_then(|l| l.source_label.clone());
        let numeric = matches!(c.value, Value::Number(_))
            && c.formula.is_none()
            && !sh.merges.iter().any(|m| {
                m.start.row <= r.coord.row && m.end.row >= r.coord.row && m.start.col <= r.coord.col
            });
        let literal_header = period
            .as_ref()
            .and_then(|(_, title)| title.clone())
            .filter(|_| label.is_some() && numeric);
        Some(CellFact {
            reference: r.clone(),
            entity: layout.and_then(|x| x.entity.clone()),
            metric: layout.map(|x| x.metric.clone()).unwrap_or_default(),
            period: period.as_ref().map(|((p, _), _)| p.clone()),
            column_header: literal_header,
            row_label: label,
            basis_type: if layout.is_some_and(|l| l.assumption) {
                BasisType::Assumption
            } else {
                period.map_or(BasisType::Unknown, |((_, b), _)| *b)
            },
            raw_value: value.clone(),
            display_value: display,
            unit,
            display_unit,
            currency: layout.map_or(Currency::Unknown, |l| l.currency),
            formula: c.formula.as_ref().map(|f| f.text.clone()),
            is_hardcoded: c.formula.is_none() && !matches!(c.value, Value::Blank | Value::Error(_)),
            upstream_refs: self.upstream.get(r).cloned().unwrap_or_default(),
            downstream_refs: self.downstream.get(r).cloned().unwrap_or_default(),
            section: layout.and_then(|x| x.section.clone()),
            indent: layout.map_or(0, |x| x.indent),
        })
    }
    pub fn query_ref(&self, address: &str) -> Result<Vec<CellFact>> {
        let mut range: CellRange = address
            .parse()
            .map_err(|e: &str| Error::Invalid(e.into()))?;
        if let Some(name) = self.sheet_name(&range.sheet) {
            if name != range.sheet {
                range.sheet = name.into()
            }
        }
        let sh = self
            .sheets
            .get(&range.sheet)
            .ok_or_else(|| Error::Invalid(format!("unknown sheet {}", range.sheet)))?;
        if range.start == range.end {
            return Ok(self
                .fact(&CellRef {
                    sheet: range.sheet,
                    coord: range.start,
                })
                .into_iter()
                .collect());
        }
        let area = u64::from(range.end.row - range.start.row + 1)
            * u64::from(range.end.col - range.start.col + 1);
        if area <= sh.cells.len() as u64 {
            let mut out = Vec::new();
            for row in range.start.row..=range.end.row {
                for col in range.start.col..=range.end.col {
                    if let Some(cell) = self.fact(&CellRef {
                        sheet: range.sheet.clone(),
                        coord: CellCoord { row, col },
                    }) {
                        out.push(cell)
                    }
                }
            }
            return Ok(out);
        }
        let mut keys: Vec<_> = sh
            .cells
            .keys()
            .filter(|c| {
                c.row >= range.start.row
                    && c.row <= range.end.row
                    && c.col >= range.start.col
                    && c.col <= range.end.col
            })
            .copied()
            .collect();
        keys.sort_unstable();
        Ok(keys
            .into_iter()
            .filter_map(|coord| {
                self.fact(&CellRef {
                    sheet: range.sheet.clone(),
                    coord,
                })
            })
            .collect())
    }
    pub fn query_keyword(&self, query: &str, max_cells: usize) -> Vec<CellFact> {
        self.query_keyword_with_neighbors(query, max_cells, false)
    }
    pub fn query_keyword_with_neighbors(
        &self,
        query: &str,
        max_cells: usize,
        neighbors: bool,
    ) -> Vec<CellFact> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || max_cells == 0 {
            return vec![];
        }
        let groups: &[&[&str]] = &[
            &["收入", "营业收入", "revenue", "sales"],
            &["毛利率", "gross margin"],
            &["毛利", "gross profit"],
            &["净利", "净利润", "net profit", "net income"],
            &["现金流", "fcf", "cfo", "cash flow"],
            &["资本开支", "capex"],
            &["估值", "valuation", "pe", "pb"],
            &["目标价", "target price"],
            &["销量", "volume"],
            &["单价", "asp"],
            &["成本", "cogs", "cost"],
        ];
        let group = groups
            .iter()
            .filter(|a| a.iter().any(|s| q == *s))
            .copied()
            .next();
        let mut ranked = Vec::new();
        for (name, sh) in &self.sheets {
            let sheet_score = i32::from(matches!(
                name.to_ascii_lowercase().as_str(),
                "is" | "income statement" | "经营模型" | "利润表" | "估值"
            ));
            for (k, c) in &sh.cells {
                if !matches!(c.value, Value::Number(_)) && c.formula.is_none() {
                    continue;
                }
                let Some(l) = sh.rows.get(&k.row) else {
                    continue;
                };
                let m = l.metric.to_lowercase();
                let score = if m == q {
                    10
                } else if group.is_some_and(|g| g.contains(&m.as_str())) {
                    8
                } else if m.contains(&q) {
                    5
                } else if group.is_some_and(|g| g.iter().any(|s| m.contains(s))) {
                    3
                } else {
                    continue;
                };
                ranked.push((
                    std::cmp::Reverse((score, sheet_score)),
                    CellRef {
                        sheet: name.clone(),
                        coord: *k,
                    },
                ));
            }
        }
        ranked.sort_unstable();
        let mut seen = HashSet::new();
        let mut refs = vec![];
        for (_, r) in ranked {
            if seen.insert(r.clone()) {
                refs.push(r.clone())
            }
            if neighbors {
                for n in self
                    .upstream
                    .get(&r)
                    .into_iter()
                    .flatten()
                    .chain(self.downstream.get(&r).into_iter().flatten())
                {
                    if seen.insert(n.clone()) {
                        refs.push(n.clone())
                    }
                }
            }
            if refs.len() >= max_cells {
                break;
            }
        }
        refs.iter()
            .filter_map(|r| self.fact(r))
            .take(max_cells)
            .collect()
    }
}
pub(crate) fn format_style(id: u32, custom: Option<&str>, indent: u32) -> Style {
    let code = custom.unwrap_or(match id {
        9 => "0%",
        10 => "0.00%",
        1 | 3 => "0",
        2 | 4 => "0.00",
        _ => "",
    });
    let mut numeric = String::new();
    let (mut quoted, mut bracket, mut escaped) = (false, false, false);
    for c in code.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '"' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        match c {
            '\\' | '_' | '*' => escaped = true,
            '[' => bracket = true,
            ']' => bracket = false,
            ';' if !bracket => break,
            _ if !bracket => numeric.push(c),
            _ => {}
        }
    }
    let places = numeric.split_once('.').map_or(0, |(_, s)| {
        s.chars().take_while(|c| *c == '0' || *c == '#').count() as u32
    });
    Style {
        num_fmt: id,
        percent_places: numeric.contains('%').then_some(places),
        decimal_places: numeric.contains('0').then_some(places),
        indent,
    }
}
