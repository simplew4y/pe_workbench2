mod anchors;
mod claims;
mod references;
use references::CellCitation;
mod cells;
mod lines;
use crate::{
    arithmetic, markdown,
    numbers::{self, Number},
    patterns, Code, Fact, FactKind, Receipt, Severity, VerifyReport, VerifyRequest,
};
pub use cells::source_cells;
pub(crate) use claims::{compatible_subject, metric_title};
use pe_core::{CellRange, Decimal, Period, Unit};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn export_label(v: &Value) -> Option<&str> {
    let target = field(v, "target");
    let sha = field(v, "sha256");
    (target.ends_with(".xlsx")
        && !target.contains(['/', '\\'])
        && !field(v, "approvalId").is_empty()
        && sha.len() == 64
        && sha.bytes().all(|ch| ch.is_ascii_hexdigit()))
    .then_some(target)
}

pub(crate) fn valid_receipt(t: &Receipt) -> bool {
    let v = &t.result;
    t.ok && !t.partial
        && v["partial"] != true
        && v["ok"] != false
        && !v["error"].is_string()
        && !matches!(field(v, "status"), "partial" | "failed")
        // An output check is shown to the current reviewer but cannot
        // become an original disclosure, cached fact or model input.
        && !matches!(field(v, "kind"), "search_leads" | "SearchLead" | "export_readback")
}
fn norm(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '營' => '营',
            '幣' => '币',
            '單' => '单',
            '經' => '经',
            '潤' => '润',
            '報' => '报',
            '際' => '际',
            '國' => '国',
            '則' => '则',
            '準' => '准',
            '庫' => '库',
            '貨' => '货',
            '減' => '减',
            '備' => '备',
            '價' => '价',
            '餘' => '余',
            '額' => '额',
            '淨' => '净',
            '應' => '应',
            '賬' => '账',
            '億' => '亿',
            '萬' => '万',
            '轉' => '转',
            '現' => '现',
            '動' => '动',
            '產' => '产',
            '總' => '总',
            '業' => '业',
            '負' => '负',
            '債' => '债',
            '頭' => '头',
            '佔' => '占',
            c => c,
        })
        .collect()
}
fn period(s: &str) -> Option<Period> {
    // Convert only a year token so "二零二四年第四季" retains the quarter.
    let text = patterns::han_year().replace_all(s, |c: &regex::Captures<'_>| {
        let digits: String = c[0]
            .chars()
            .take(4)
            .map(|k| {
                let n = "零一二三四五六七八九"
                    .chars()
                    .position(|x| x == k)
                    .unwrap_or(0);
                char::from(b'0' + n as u8)
            })
            .collect();
        format!("{digits}年")
    });
    patterns::financial_period()
        .find_iter(&text)
        .last()
        .map(|m| Period::parse(m.as_str()))
}
/// A major quarterly-indicator table can continue after the page break.
/// Without the first page the four columns have no authoritative unit or order.
pub fn quarterly_continuation(text: &str) -> bool {
    let Some(end) = patterns::quarterly_footer().find(text) else {
        return false;
    };
    let rows = &text[..end.start()];
    !patterns::quarterly_header().is_match(rows)
        && rows.lines().any(|line| numbers::scan(line).count() == 4)
}

pub fn quarterly_heading(text: &str) -> Option<usize> {
    text.lines()
        .position(|line| patterns::quarterly_header().is_match(line))
}

fn share_basis(s: &str) -> Option<Unit> {
    patterns::share_unit_decl()
        .captures_iter(s)
        .last()
        .map(|c| Unit::parse(&c[1]))
}
// Some(Unknown) distinguishes a labelled count with no stated scale from
// an unrelated scalar. An amount header cannot supply a share count's scale.
fn share_count(n: &Number, text: &str, header: Option<Unit>) -> Option<Unit> {
    let prefix = &text[..n.start];
    (n.unit == Unit::Unknown && patterns::share_count_prefix().is_match(prefix))
        .then(|| share_basis(prefix).or(header).unwrap_or(Unit::Unknown))
}
// A wrapped explicit unit belongs to this amount, even if the preceding
// table used a different scale. Require both parts and only join adjacent lines.
fn wrapped_amount_unit(tail: &str, next: Option<&str>) -> Option<Unit> {
    let tail = tail.trim();
    let next = next?.trim_start();
    if next.starts_with('元') {
        return match tail {
            "千" => Some(Unit::QianYuan),
            "万" => Some(Unit::WanYuan),
            "百万" => Some(Unit::BaiWanYuan),
            "亿" => Some(Unit::YiYuan),
            "万亿" => Some(Unit::WanYiYuan),
            _ => None,
        };
    }
    let rest = tail.strip_prefix('百')?;
    ((rest.is_empty() || rest.starts_with("  ") || rest.trim_start().starts_with('•'))
        && (next.starts_with("萬元") || next.starts_with("万元")))
    .then_some(Unit::BaiWanYuan)
}

fn metric(s: &str) -> &'static str {
    for (names, key) in [
        (&["内存容量"][..], "内存容量"),
        (&["单价"][..], "单价"),
        (&["自由现金流", "FCF"], "自由现金流"),
        (
            &[
                "经营现金流",
                "经营活动产生的现金流",
                "经营活动所产生的现金流",
                "经营活动产生的现金净",
                "经营活动所产生的现金净",
            ],
            "经营现金流",
        ),
        (&["毛利率"], "毛利率"),
        (&["净利率", "利润率", "利率"], "利润率"),
        (&["归母净利", "净利润", "净利"], "净利"),
        (&["经营利润"], "经营利润"),
        (
            &[
                "存货减值准备",
                "库存减值准备",
                "存货跌价准备",
                "存货的减值准备",
                "存货的跌价准备",
            ],
            "存货减值准备",
        ),
        (
            &[
                "应收账款减值准备",
                "应收账款坏账准备",
                "信用损失准备",
                "坏账准备",
            ],
            "坏账准备",
        ),
        (&["减值准备", "跌价准备"], "减值准备"),
        (&["库存", "存货", "存貨"], "存货"),
        (&["总增量", "收入增量", "总收入增量"], "总增量"),
        (&["贡献率", "增量占比", "贡献占比"], "贡献率"),
        (&["毛利额", "毛利"], "毛利"),
        (&["营业收入", "总收入", "收入", "营收"], "收入"),
        (&["应收"], "应收"),
        (&["企业价值", "EV"], "企业价值"),
        (&["终值现值", "终值的现值"], "终值现值"),
        (&["每股价值"], "每股价值"),
    ] {
        if names.iter().any(|x| s.contains(x)) {
            return key;
        }
    }
    ""
}
fn decimal_arg(value: &Value) -> Option<Decimal> {
    match value {
        Value::String(s) => match s.trim().strip_suffix(['%', '％']) {
            Some(p) => p
                .trim()
                .parse::<Decimal>()
                .ok()?
                .checked_div(Decimal::ONE_HUNDRED),
            None => s.parse().ok(),
        },
        Value::Number(n) => n.to_string().parse().ok(),
        _ => None,
    }
}

fn cell_value(f: &Fact, n: &Number) -> bool {
    // A single explicitly cited cell can be quoted at display precision.
    // Keep the exact source value in the ledger. A rounded scalar cannot
    // establish a rate, unit, an integer count or a zero balance.
    if n.unit == Unit::Unknown {
        f.value == n.value
            || (f.unit == Unit::Unknown
                && n.places > 0
                && !n.value.is_zero()
                && numbers::rounded(f.value, n))
    } else {
        numbers::matches(f.value, f.unit, n)
    }
}

fn change_claim(text: &str) -> bool {
    [
        "同比", "增长", "变动", "增加", "下降", "增速", "减少", "增减",
    ]
    .iter()
    .any(|word| text.contains(word))
}

fn page_of(f: &Fact) -> Option<u64> {
    f.origin
        .as_ref()
        .and_then(|o| o.page)
        .or_else(|| f.locator.strip_prefix('p')?.parse().ok())
}

fn simple(value: Decimal, unit: Unit, file: &str, locator: &str, metric: &str) -> Fact {
    Fact {
        kind: FactKind::SourceAnchor,
        count_label: None,
        passage: None,
        origin: None,
        currency: Default::default(),
        basis_type: Default::default(),
        hypothetical: false,
        version: None,
        sha256: String::new(),
        id: String::new(),
        value,
        unit,
        entity: String::new(),
        metric: metric.into(),
        period: None,
        file: file.into(),
        locator: locator.into(),
        column: String::new(),
        parents: vec![],
    }
}
fn section_number(line: &str, n: &Number) -> bool {
    if n.unit != Unit::Unknown || !n.raw.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let before = &line[..n.start];
    let prefix = before.strip_suffix(['（', '(']).unwrap_or(before);
    if prefix
        .chars()
        .next_back()
        .is_some_and(|c| !c.is_whitespace())
    {
        return false;
    }
    let after = &line[n.end..];
    let Some(tail) = after.strip_prefix(['、', '）', ')', '.', '．']) else {
        return false;
    };
    // A parenthesized table amount or a decimal is not an outline label.
    if before != prefix
        && (tail.trim().is_empty()
            || numbers::scan(tail.trim_start())
                .next()
                .is_some_and(|v| v.start == 0)
            || ["千元", "万元", "亿元", "百万元", "元"]
                .iter()
                .any(|u| tail.trim_start().starts_with(u)))
    {
        return false;
    }
    !after.starts_with(['.', '．']) || !tail.starts_with(|c: char| c.is_ascii_digit())
}

fn scope_text<'a>(s: &'a str, n: &Number) -> &'a str {
    let i = s[..n.start]
        .rfind(['，', '；', '。', ';', '\n'])
        .map_or(0, |i| i + s[i..].chars().next().unwrap().len_utf8());
    &s[i..n.end]
}
#[derive(Default)]
pub(crate) struct Citations {
    metadata: Vec<Range<usize>>,
    invalid_pages: Vec<usize>,
    pages: Vec<PageCitation>,
    cells: Vec<CellCitation>,
    lines: Vec<(Range<usize>, String, Range<u64>)>,
    links: Vec<(usize, String)>,
}
struct PageCitation {
    at: usize,
    source: String,
    pages: Vec<u64>,
}
// A named but ambiguous document must not fall back to the only *read*
// page. Resolve against all attachments, independently of the page index.
fn local_pdf<'a>(
    clause: &str,
    materials: &'a BTreeMap<String, crate::Material>,
) -> Option<(usize, Option<&'a String>)> {
    let label =
        clause.trim_end_matches(|c: char| c.is_whitespace() || "（(》]】:_：,，".contains(c));
    let suffix = patterns::report_suffix().captures(label);
    let year = suffix
        .as_ref()
        .and_then(|c| c.name("year"))
        .map(|m| m.as_str());
    let base = suffix
        .as_ref()
        .map_or(label, |c| &label[..c.get(0).unwrap().start()])
        .trim_end();
    let alias = base
        .rsplit(['（', '(', '，', '；', '、', ' ', '：', '《', '[', '【'])
        .next()?;
    let usable = alias.chars().count() >= 2
        && ![
            "集团",
            "控股",
            "股份",
            "公司",
            "有限",
            "银行",
            "证券",
            "能源",
            "科技",
            "年报",
            "报告",
            "年报表",
        ]
        .contains(&alias)
        && alias.chars().all(|c| ('一'..='龥').contains(&c));
    let mut hits = Vec::new();
    for file in materials
        .keys()
        .filter(|f| f.to_ascii_lowercase().ends_with(".pdf"))
    {
        let stem = &file[..file.len() - 4];
        let issuer = stem.split('_').next()?;
        if issuer.is_empty() {
            continue;
        }
        if let Some(pos) = clause.rfind(file) {
            hits.push(((pos + file.len(), 2), pos, file));
        }
        if let Some(pos) = base.rfind(issuer) {
            hits.push(((pos + issuer.len(), 1), pos, file));
        } else if usable && issuer.ends_with(alias) {
            hits.push(((base.len(), 0), base.len() - alias.len(), file));
        }
    }
    let (best, pos, _) = *hits.iter().max_by_key(|h| h.0)?;
    let mut matches = hits.iter().filter(|(key, _, file)| {
        *key == best
            && (best.1 == 2
                || best.0 != base.len()
                || year.is_none_or(|y| {
                    patterns::report_year()
                        .find(file)
                        .is_some_and(|m| m.as_str() == y)
                }))
    });
    let first = matches.next().map(|h| h.2);
    Some((pos, first.filter(|_| matches.next().is_none())))
}

fn statement_range(text: &str, position: usize) -> Range<usize> {
    let start = text[..position]
        .rfind(['；', '。', ';', '\n'])
        .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
    let end = text[position..]
        .find(['；', '。', ';', '\n'])
        .map_or(text.len(), |i| position + i);
    start..end
}
#[derive(Clone)]
pub struct Ledger {
    scenario: bool,
    // Separate from observed cells and reusable facts. A hypothetical
    // assignment must never change what the original workbook said.
    scenario_values: BTreeMap<(String, String), BTreeSet<Decimal>>,
    ranges: Vec<(String, CellRange)>,
    pub(crate) computed: BTreeSet<Decimal>,
    pub(crate) scenario_check: Option<crate::scenario_check::Check>,
    pub(crate) segment_margins: Vec<crate::SegmentMargin>,
    facts: Vec<Fact>,
    // Bare arithmetic operands may use the leading number from a scaled
    // count. Facts always carry the full quantity, never the shorthand.
    scaled_counts: BTreeMap<Decimal, Vec<usize>>,
    unresolved_scales: BTreeSet<Decimal>,
    rows: Vec<anchors::Row>,
    row_hits: Vec<Fact>,
    unreadable: BTreeSet<(String, u64)>,
    sheets: BTreeSet<(String, String)>,
    used: BTreeSet<usize>,
    pub(crate) urls: BTreeSet<String>,
    /// A URL printed on another page is a lead, never a receipt for its target.
    pub(crate) printed_urls: BTreeSet<String>,
    pages: BTreeSet<(String, u64)>,
    // Only byte-identical versions may share the physical page index.
    // None records contradictory or insufficient proof for a given URL.
    copies: BTreeMap<String, Option<String>>,
    cells: BTreeSet<(String, String)>,
    text_lines: BTreeMap<String, BTreeSet<u64>>,
    materials: BTreeMap<String, crate::Material>,
    // An applied export may be named in the answer, but it was not
    // imported or read. Never use it to resolve a sheet, amount or page.
    exports: BTreeSet<String>,
    stale: BTreeSet<String>,
    dividends: Vec<usize>,
}
impl Ledger {
    fn add_literal(&mut self, f: Fact, n: &Number) -> usize {
        let i = self.add(f);
        if n.unit == Unit::Count {
            if let Some(scale) = numbers::count_multiplier(&n.raw) {
                self.scaled_counts
                    .entry(n.value / scale)
                    .or_default()
                    .push(i);
            }
        }
        i
    }
    fn add(&mut self, mut f: Fact) -> usize {
        if f.kind == FactKind::RootFact {
            if let Some(i) = self.facts.iter().position(|p| {
                p.kind == f.kind
                    && p.file == f.file
                    && p.locator == f.locator
                    && p.value == f.value
                    && p.origin == f.origin
                    && p.entity == f.entity
                    && p.period == f.period
                    && p.metric == f.metric
                    && p.unit == f.unit
                    && p.currency == f.currency
                    && p.basis_type == f.basis_type
            }) {
                return i;
            }
        }
        let i = self.facts.len();
        if let Some(m) = self.materials.get(&f.file) {
            f.version = Some(m.version);
            f.sha256 = m.sha256.clone();
        }
        f.id = format!("f{i}");
        self.facts.push(f);
        i
    }
    pub(crate) fn derive(
        &mut self,
        value: Decimal,
        unit: Unit,
        parents: &[usize],
        name: &str,
    ) -> usize {
        let mut f = simple(value, unit, "", "推导", name);
        if let Some(first) = parents.first().map(|i| &self.facts[*i]) {
            if parents
                .iter()
                .all(|i| self.facts[*i].entity == first.entity)
            {
                f.entity = first.entity.clone();
            }
            if parents.iter().all(|i| self.facts[*i].file == first.file) {
                f.file = first.file.clone();
            }
        }
        f.kind = FactKind::VerifiedDerivedFact;
        f.hypothetical = parents.iter().any(|i| self.facts[*i].hypothetical);
        f.parents = parents.iter().map(|i| self.facts[*i].id.clone()).collect();
        self.add(f)
    }
    pub(crate) fn use_fact(&mut self, i: usize) {
        if self.used.insert(i) {
            let parents = self.facts[i].parents.clone();
            for p in parents {
                if let Ok(j) = p[1..].parse() {
                    self.use_fact(j)
                }
            }
        }
    }
    /// Source locators, periods and units useful for interpreting the original rows in an independent review.
    pub(crate) fn disclosure_index(&self) -> Vec<&Fact> {
        self.facts
            .iter()
            .filter(|f| f.kind == FactKind::RootFact)
            .collect()
    }
    pub(crate) fn used_facts(&self) -> Vec<Fact> {
        self.used
            .iter()
            .map(|&i| self.facts[i].clone())
            .chain(self.row_hits.iter().cloned())
            .collect()
    }
    pub(crate) fn original_quantities(&self) -> impl Iterator<Item = &Fact> {
        self.facts.iter().filter(|f| {
            matches!(f.kind, FactKind::RootFact | FactKind::SourceAnchor)
                && !f.file.is_empty()
                && !f.hypothetical
                && (numbers::is_money(f.unit) || numbers::is_shares(f.unit))
        })
    }
    pub fn new(r: &VerifyRequest) -> Self {
        let mut l = Self {
            scenario_values: BTreeMap::new(),
            scenario: r.scenario
                || r.prior_questions
                    .iter()
                    .chain([&r.question])
                    .any(|q| patterns::scenario().is_match(q)),
            ranges: vec![],
            computed: BTreeSet::new(),
            scenario_check: crate::scenario_check::Check::new(r),
            segment_margins: crate::segment_margins(r),
            facts: vec![],
            scaled_counts: BTreeMap::new(),
            unresolved_scales: BTreeSet::new(),
            rows: vec![],
            row_hits: vec![],
            unreadable: BTreeSet::new(),
            sheets: BTreeSet::new(),
            used: BTreeSet::new(),
            urls: BTreeSet::new(),
            printed_urls: BTreeSet::new(),
            pages: BTreeSet::new(),
            copies: BTreeMap::new(),
            cells: BTreeSet::new(),
            text_lines: BTreeMap::new(),
            materials: r.materials.clone(),
            exports: BTreeSet::new(),
            stale: BTreeSet::new(),
            dividends: vec![],
        };
        for q in r.prior_questions.iter().chain([&r.question]) {
            let first_input = l.facts.len();
            for n in numbers::scan(q) {
                if n.unresolved_scale(q) {
                    l.unresolved_scales.insert(n.value);
                    continue;
                }
                if !numbers::metadata(q, &n)
                    && !q[n.end..].starts_with(['字', '项', '个', '道', '种'])
                {
                    let s = scope_text(q, &n);
                    let shares = share_count(&n, q, None);
                    let label = if shares.is_some() {
                        "股数"
                    } else {
                        metric(s)
                    };
                    let mut f = simple(n.value, shares.unwrap_or(n.unit), "", "题设", label);
                    f.count_label = n.count_label();
                    f.period = period(s);
                    f.kind = FactKind::UserInput;
                    f.hypothetical = true;
                    let i = l.add_literal(f, &n);
                    if n.unit == Unit::Percent {
                        let rate = n.value / Decimal::ONE_HUNDRED;
                        let before = q[..n.start].trim_end();
                        let direction = if ["降", "下降", "减少", "下跌"]
                            .iter()
                            .any(|s| before.ends_with(s))
                        {
                            Some(-rate)
                        } else if ["增", "增长", "上升", "上调", "WACC", "折现率"]
                            .iter()
                            .any(|s| before.ends_with(s))
                        {
                            Some(rate)
                        } else {
                            None
                        };
                        if let Some(delta) = direction {
                            l.derive(delta, Unit::DecimalRatio, &[i], "题设变化率");
                            if let Some(factor) = Decimal::ONE.checked_add(delta) {
                                l.derive(factor, Unit::DecimalRatio, &[i], "题设倍率");
                            }
                        }
                    }
                }
            }
            l.scenario(q, first_input);
        }
        for t in r.previous_evidence.iter().chain(&r.evidence) {
            l.receipt(t, r);
        }
        l.workbook_changes();
        l
    }
    fn workbook_changes(&mut self) {
        let mut groups = BTreeMap::new();
        for (i, f) in self.facts.iter().enumerate() {
            if let (Some(o), Some(Period::Annual(year))) = (&f.origin, &f.period) {
                if o.page.is_none() {
                    groups
                        .entry((
                            f.file.clone(),
                            o.table.clone(),
                            o.row,
                            f.entity.clone(),
                            f.metric.clone(),
                        ))
                        .or_insert_with(Vec::new)
                        .push((*year, i));
                }
            }
        }
        for rows in groups.values_mut() {
            rows.sort_unstable();
            if rows.windows(2).any(|a| a[0].0 == a[1].0) {
                continue;
            }
            for both in rows.windows(2) {
                let [(y, a), (z, b)] = both else { continue };
                if z.checked_sub(*y) != Some(1)
                    || self.facts[*a].unit != self.facts[*b].unit
                    || self.facts[*a].currency != self.facts[*b].currency
                    || self.facts[*a].basis_type != self.facts[*b].basis_type
                {
                    continue;
                }
                let unit = self.facts[*b].unit;
                let base = self.facts[*a].value;
                let last = self.facts[*b].value;
                if let Some(delta) = last.checked_sub(base) {
                    let d = self.derive(delta, unit, &[*a, *b], "同比增量");
                    self.facts[d].period = Some(Period::Annual(*z));
                    if let Some(ratio) = delta.checked_div(base).filter(|_| base > Decimal::ZERO) {
                        let i = self.derive(ratio, Unit::DecimalRatio, &[d, *a], "同比增速");
                        self.facts[i].period = Some(Period::Annual(*z));
                    }
                    if unit == Unit::DecimalRatio {
                        if let Some(points) = delta.checked_mul(Decimal::ONE_HUNDRED) {
                            self.derive(points, Unit::PercentagePoints, &[*a, *b], "变化百分点");
                        }
                    }
                }
            }
        }
    }
    fn scenario(&mut self, q: &str, first_input: usize) {
        let get = |pat: &regex::Regex| pat.captures(q).and_then(|c| c[1].parse::<Decimal>().ok());
        let base = patterns::base_revenue().captures(q).and_then(|c| {
            let n = numbers::scan(&q[c.get(1)?.start()..]).next()?;
            (n.unit == Unit::Unknown || numbers::is_money(n.unit)).then_some(n)
        });
        let growth = get(patterns::revenue_growth());
        let shares = patterns::share_change().captures(q);
        if let (Some(base), Some(g), Some(c)) = (base, growth, shares) {
            let b = base.value;
            let (Ok(a), Ok(z)) = (c[1].parse::<Decimal>(), c[2].parse::<Decimal>()) else {
                return;
            };
            let parents: Option<Vec<_>> = [
                (b, base.unit),
                (g, Unit::Percent),
                (a, Unit::Percent),
                (z, Unit::Percent),
            ]
            .into_iter()
            .map(|(v, u)| {
                self.unique(
                    self.facts
                        .iter()
                        .enumerate()
                        .skip(first_input)
                        .filter(|(_, f)| {
                            f.kind == FactKind::UserInput && f.value == v && f.unit == u
                        })
                        .map(|(i, _)| i),
                )
            })
            .collect();
            let Some(p) = parents else { return };
            let h = Decimal::ONE_HUNDRED;
            let Some(inc) = b.checked_mul(g).and_then(|x| x.checked_div(h)) else {
                return;
            };
            let Some(new) = b.checked_add(inc) else {
                return;
            };
            let (Some(old_head), Some(new_head)) = (
                b.checked_mul(a).and_then(|x| x.checked_div(h)),
                new.checked_mul(z).and_then(|x| x.checked_div(h)),
            ) else {
                return;
            };
            let Some(delta) = new_head.checked_sub(old_head) else {
                return;
            };
            let total = self.derive(inc, base.unit, &p[..2], "总增量");
            let head = self.derive(delta, base.unit, &p, "头部增量");
            if let Some(pct) = delta.checked_div(inc).and_then(|d| d.checked_mul(h)) {
                self.derive(pct, Unit::Percent, &[head, total], "贡献率");
            }
            for (v, key) in [
                (new, "新总收入"),
                (old_head, "基期头部"),
                (new_head, "本期头部"),
            ] {
                self.derive(v, base.unit, &p, key);
            }
        }
    }
    fn receipt(&mut self, t: &Receipt, r: &VerifyRequest) {
        let v = &t.result;
        let file = field(v, "file");
        let tag = field(v, "kind");
        if !valid_receipt(t) || t.args["file"].is_string() && t.args["file"] != v["file"] {
            return;
        }
        if t.name == "workbook_copy" {
            let Some(target) = export_label(v) else {
                return;
            };
            if t.args["file"] == file
                && t.args["target"] == target
                && file != target
                && v["path"] == format!("exports/{target}")
                && v["status"] == "applied"
                && v["applied"] == true
                && r.materials.get(file).is_some_and(|m| {
                    v["version"].as_u64() == Some(u64::from(m.version))
                        && v["baseSha256"] == m.sha256
                })
            {
                self.exports.insert(target.to_owned());
                // The host checks the earlier file digest against its original
                // delivery on restore. Use that receipt for the name only.
                let prior = &v["priorCopy"];
                if v["restored"] == true
                    && v["restoredFromBase"] == true
                    && v["sha256"] == v["baseSha256"]
                    && prior["matchesReceipt"] == true
                    && prior["approvalId"] != v["approvalId"]
                {
                    if let Some(name) =
                        export_label(prior).filter(|name| *name != file && *name != target)
                    {
                        self.exports.insert(name.to_owned());
                    }
                }
            }
            return;
        }
        if !file.is_empty() {
            let valid = r.materials.get(file).is_some_and(|m| {
                v["version"].as_u64() == Some(u64::from(m.version)) && v["sha256"] == m.sha256
            });
            if !valid {
                self.stale.insert(file.into());
                return;
            }
        }
        match t.name.as_str() {
            "pdf_read"
                if !file.is_empty()
                    && (t.args["mode"] == "page"
                        || t.args["mode"] == "tables"
                            && (v["tables"].is_array()
                                || v["layout_error"].is_string()
                                || v["text_unavailable"] == true))
                    && t.args["page"] == v["page"] =>
            {
                if let Some(page) = v["page"].as_u64().filter(|_| v["text_unavailable"] == true) {
                    self.unreadable.insert((file.into(), page));
                }
                if let (Some(page), Some(s)) = (
                    v["page"].as_u64(),
                    v["text"].as_str().filter(|s| !s.trim().is_empty()),
                ) {
                    self.pages.insert((file.into(), page));
                    for cell in source_cells(t) {
                        self.add(cell);
                    }
                    self.read_document(
                        file,
                        &format!("p{page}"),
                        s,
                        None,
                        t.args["offset"].as_u64().unwrap_or(0) as usize,
                    );
                    if let Some(links) = v["links"].as_array() {
                        self.printed_urls
                            .extend(links.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                }
            }
            "text_read" if !file.is_empty() => self.record_text(file, t),
            "web_fetch" | "deepseek_fetch"
                if tag == "web_document"
                    && !field(v, "text").trim().is_empty()
                    && ["http://", "https://"]
                        .iter()
                        .any(|scheme| field(v, "url").starts_with(scheme))
                    && (t.name != "deepseek_fetch" || t.args["url"] == v["url"]) =>
            {
                let url = field(v, "url");
                let offset = t.args["offset"].as_u64().unwrap_or(0) as usize;
                // Only web_fetch extracts a physical page from the downloaded PDF.
                if t.name == "web_fetch" && !v["page"].is_null() {
                    let page = if t.args["filing_probe"] == true
                        && t.args["page"].is_null()
                        && v["official_filing"].is_object()
                        && v["document_sha256"].is_string()
                    {
                        v["page"]
                            .as_u64()
                            .filter(|p| (1..=3).contains(p))
                            .unwrap_or(0)
                    } else {
                        t.args["page"].as_u64().unwrap_or(1)
                    };
                    if page > 0 && v["page"] == page {
                        self.urls.insert(url.into());
                        self.pages.insert((url.into(), page));
                        let cert = &v["official_filing"];
                        let copy = cert["local"]
                            .as_str()
                            .filter(|name| {
                                t.args["filing_probe"] == true
                                    && t.args["url"] == url
                                    && cert["sameBytes"] == true
                                    && self.materials.get(*name).is_some_and(|m| {
                                        m.sha256.len() == 64
                                            && m.sha256.bytes().all(|b| b.is_ascii_hexdigit())
                                            && cert["localSha256"] == m.sha256
                                            && v["document_sha256"] == m.sha256
                                    })
                            })
                            .map(str::to_owned);
                        self.copies
                            .entry(url.into())
                            .and_modify(|old| {
                                if *old != copy {
                                    *old = None;
                                }
                            })
                            .or_insert(copy);
                        self.read_document(
                            url,
                            &format!("p{page}"),
                            field(v, "text"),
                            None,
                            offset,
                        );
                    }
                } else {
                    self.urls.insert(url.into());
                    self.read_document(url, "正文", field(v, "text"), None, offset);
                }
            }
            "workbook_query" | "model_whatif" | "workbook_trace" if !file.is_empty() => {
                // A current overview can disambiguate a sheet name, never prove a cell.
                if t.name == "workbook_query" && t.args["mode"] == "overview" {
                    for sheet in v["sheets"].as_array().into_iter().flatten() {
                        if let Some(name) = sheet["sheet"].as_str().filter(|s| !s.is_empty()) {
                            self.sheets.insert((file.to_owned(), name.to_owned()));
                        }
                    }
                }
                if let Some(rows) = v["cells"].as_array() {
                    for sheet in v["sheet_dimensions"].as_array().into_iter().flatten() {
                        self.sheets
                            .insert((file.into(), field(sheet, "sheet").to_owned()));
                        for (key, name) in [("rows", "工作表行数"), ("columns", "工作表列数")]
                        {
                            if let Some(n) = sheet[key].as_u64() {
                                self.add(simple(
                                    Decimal::from(n),
                                    Unit::Count,
                                    file,
                                    field(sheet, "sheet"),
                                    name,
                                ));
                            }
                        }
                    }
                    if t.name == "workbook_query" {
                        if let Some(range) = v["verified_range"]
                            .as_str()
                            .and_then(|s| s.parse::<CellRange>().ok())
                        {
                            self.sheets.insert((file.into(), range.sheet.clone()));
                            self.ranges.push((file.to_owned(), range));
                        }
                    }
                    let mut native_cells = Vec::new();
                    for c in rows {
                        let cell = field(c, "cell");
                        let Ok(addr) = cell.parse::<pe_core::CellRef>() else {
                            continue;
                        };
                        self.sheets.insert((file.into(), addr.sheet.clone()));
                        self.cells.insert((file.into(), addr.to_string()));
                        if let Some(f) = cells::workbook_cell(file, c) {
                            native_cells.push(self.add(f));
                        }
                    }
                    if t.name == "model_whatif" && !native_cells.is_empty() {
                        let mut parents = native_cells;
                        let changes = t.args["changes"].as_object();
                        // Accept only exact assignments from a completed,
                        // version-bound scenario with reliable output.
                        if let Some(items) = changes.filter(|_| {
                            v["scenario_targets"].as_array().is_some_and(|rows| {
                                !rows.is_empty() && rows.iter().all(|r| r["reliable"] == true)
                            })
                        }) {
                            for (address, arg) in items {
                                if let (Ok(addr), Some(value)) =
                                    (address.parse::<pe_core::CellRef>(), decimal_arg(arg))
                                {
                                    let loc = addr.to_string();
                                    if parents.iter().any(|&i| self.facts[i].locator == loc) {
                                        self.scenario_values
                                            .entry((file.to_owned(), loc))
                                            .or_default()
                                            .insert(value);
                                    }
                                }
                            }
                        }
                        let proven = changes.is_some_and(|items| {
                            !items.is_empty()
                                && items.values().all(|v| {
                                    let Some(val) = decimal_arg(v) else {
                                        return false;
                                    };
                                    self.facts
                                        .iter()
                                        .position(|f| {
                                            f.locator == "题设"
                                                && (if f.unit == Unit::Percent {
                                                    f.value / Decimal::ONE_HUNDRED
                                                } else {
                                                    f.value
                                                }) == val
                                        })
                                        .is_some_and(|i| {
                                            parents.push(i);
                                            true
                                        })
                                })
                        });
                        if proven {
                            for target in v["scenario_targets"].as_array().into_iter().flatten() {
                                if target["reliable"] != true {
                                    continue;
                                }
                                let Ok(addr) = serde_json::from_value::<pe_core::CellRef>(
                                    target["cell"].clone(),
                                ) else {
                                    continue;
                                };
                                let Some(i) = parents
                                    .iter()
                                    .find(|i| self.facts[**i].locator == addr.to_string())
                                else {
                                    continue;
                                };
                                if let Some(after) =
                                    target["after"].as_str().and_then(|s| s.parse().ok())
                                {
                                    let id = self.derive(
                                        after,
                                        self.facts[*i].unit,
                                        &parents,
                                        "情景重算",
                                    );
                                    self.facts[id].hypothetical = true;
                                }
                            }
                        }
                    }
                }
            }
            "calc" => {
                if let (Some(expr), Ok(val)) = (
                    v["expression"].as_str(),
                    field(v, "value").parse::<Decimal>(),
                ) {
                    if let Some(cells) = v["cells"].as_array().filter(|cs| !cs.is_empty()) {
                        let mut parents = Vec::new();
                        for c in cells {
                            if let Some(f) = cells::workbook_cell(file, c) {
                                if let Ok(addr) = f.locator.parse::<pe_core::CellRef>() {
                                    self.sheets.insert((file.into(), addr.sheet));
                                }
                                self.cells.insert((file.into(), f.locator.clone()));
                                parents.push(self.add(f));
                            }
                        }
                        let sheet = t.args["sheet"]
                            .as_str()
                            .or_else(|| {
                                cells
                                    .first()
                                    .and_then(|c| c["cell"].as_str()?.split_once('!').map(|p| p.0))
                            })
                            .unwrap_or("");
                        arithmetic::cell_receipt(expr, sheet, val, &parents, self);
                    } else {
                        arithmetic::receipt(expr, val, self);
                    }
                }
            }
            "unit_convert" => {
                if let (Some(from), Some(to)) = (t.args["from"].as_str(), t.args["to"].as_str()) {
                    let (a, b) = (Unit::parse(from), Unit::parse(to));
                    if let (Ok(x), Ok(y)) = (
                        field(&t.args, "value").parse::<Decimal>(),
                        field(v, "value").parse::<Decimal>(),
                    ) {
                        if let Some(i) = self.unique(
                            self.facts
                                .iter()
                                .enumerate()
                                .filter(|(_, f)| {
                                    f.passage.is_none()
                                        && f.unit == a
                                        && f.value == x
                                        && a != Unit::Unknown
                                })
                                .map(|(i, _)| i),
                        ) {
                            if numbers::converted(x, a, b) == Some(y) {
                                self.derive(y, b, &[i], "换算");
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    fn read_document(
        &mut self,
        file: &str,
        loc: &str,
        text: &str,
        mut shares: Option<Unit>,
        start_offset: usize,
    ) -> Option<Unit> {
        if loc.starts_with('p') {
            self.rows
                .extend(anchors::Row::collect(file, loc, text, start_offset));
        }
        self.printed_urls
            .extend(markdown::urls(text).map(str::to_owned));
        for c in patterns::dividend_disclosure().captures_iter(text) {
            if let Ok(v) = c[1].parse::<Decimal>() {
                let mut f = simple(v, Unit::Yuan, file, loc, "");
                f.passage = Some(crate::Passage {
                    offset: start_offset + text[..c.get(1).unwrap().start()].chars().count(),
                    raw_text: c[1].to_owned(),
                    context: c[0].to_owned(),
                });
                let p = self.add(f);
                self.dividends.push(p);
                self.derive(v / Decimal::TEN, Unit::Yuan, &[p], "每股股利");
                self.derive(v / Decimal::TEN, Unit::PerShare, &[p], "每股股利");
            }
        }
        let mut offset = start_offset;
        let mut lines = text
            .split_inclusive('\n')
            .filter_map(|row| {
                let start = offset;
                offset += row.chars().count();
                let line = row.trim_end_matches(['\r', '\n']);
                (!line.trim().is_empty()).then_some((start, line))
            })
            .peekable();
        while let Some((line_start, line)) = lines.next() {
            let s = norm(line);
            if s.starts_with("单位:") || s.starts_with("单位：") {
                shares = None
            }
            let previous = shares;
            shares = share_basis(&s).or(shares);
            for n in
                numbers::scan(&s).filter(|n| !numbers::metadata(&s, n) && !section_number(&s, n))
            {
                let count = share_count(&n, &s, previous);
                let unit = if n.unit != Unit::Unknown {
                    n.unit
                } else if let Some(u) = count {
                    u
                } else if let Some(u) =
                    wrapped_amount_unit(&s[n.end..], lines.peek().map(|(_, text)| *text))
                {
                    u
                } else if s[..n.start].trim_end().ends_with("RMB")
                    && s[n.end..].trim_start().starts_with("million")
                {
                    Unit::BaiWanYuan
                } else {
                    if n.unresolved_scale(&s) {
                        self.unresolved_scales.insert(n.value);
                    }
                    continue;
                };
                // Do not carry a year, an account name, a scale or a nearby
                // column down to the next line. Keep only literal evidence.
                let mut f = simple(
                    n.value,
                    unit,
                    file,
                    loc,
                    if count.is_some() { "股数" } else { "" },
                );
                f.count_label = n.count_label();
                f.currency = pe_core::Currency::parse(&s);
                // norm() is a one-character substitution. Coordinates and
                // quotations always refer to the unmodified source.
                f.passage = Some(crate::Passage {
                    offset: line_start + line[..n.start].chars().count(),
                    raw_text: line[n.start..n.end].to_owned(),
                    context: {
                        // Retain the clause containing this occurrence. Whole
                        // pages remain available separately to the reviewer.
                        let span = statement_range(line, n.start);
                        let left = line[span.start..n.start]
                            .rsplit(['，', '、'])
                            .next()
                            .unwrap_or("");
                        let right = line[n.start..span.end]
                            .split(['，', '、'])
                            .next()
                            .unwrap_or("");
                        format!("{left}{right}")
                    },
                });
                self.add_literal(f, &n);
            }
        }
        shares
    }
    pub(crate) fn cell_formula(&mut self, expr: &str, ctx: &str) -> bool {
        let books: BTreeSet<_> = self.cells.iter().map(|(f, _)| f).collect();
        let file = if books.len() == 1 {
            books.first().copied()
        } else {
            let mut mentioned = books.into_iter().filter(|f| ctx.contains(f.as_str()));
            mentioned.next().filter(|_| mentioned.next().is_none())
        };
        let Some(file) = file else { return false };
        let sheets: BTreeSet<_> = self
            .cells
            .iter()
            .filter(|(f, _)| f == file)
            .filter_map(|(_, a)| a.split_once('!').map(|x| x.0))
            .collect();
        let sheet = if sheets.len() == 1 {
            sheets.first().unwrap()
        } else {
            let mut mentioned = sheets.iter().filter(|s| ctx.contains(**s));
            let (Some(sheet), None) = (mentioned.next(), mentioned.next()) else {
                return false;
            };
            *sheet
        };
        let Ok(ast) = pe_excel::formula::parse(expr) else {
            return false;
        };
        let mut refs = Vec::new();
        if ast.references(sheet, &mut refs).is_err() {
            return false;
        }
        let parents: Option<Vec<_>> = refs
            .iter()
            .map(|a| {
                let location = a.to_string();
                self.unique(
                    self.facts
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| &f.file == file && f.locator == location)
                        .map(|(i, _)| i),
                )
            })
            .collect();
        let Some(parents) = parents else { return false };
        let get = |addr: &pe_core::CellRef| {
            parents
                .iter()
                .map(|&i| &self.facts[i])
                .find(|f| f.locator == addr.to_string())
                .map(|f| pe_excel::Value::Number(f.value))
                .ok_or_else(|| pe_excel::eval::Failure::Unreliable("missing cell".into()))
        };
        let Some(val) = pe_excel::eval::evaluate(&ast, sheet, &get)
            .ok()
            .and_then(|v| v.decimal())
        else {
            return false;
        };
        let sheet = sheet.to_string();
        let n = self.facts.len();
        arithmetic::cell_receipt(expr, &sheet, val, &parents, self);
        if self.facts.len() > n {
            self.use_fact(n);
            true
        } else {
            false
        }
    }
    pub(crate) fn operands_in_scope(&self, parents: &[usize], ctx: &str) -> bool {
        // A value may occur in multiple columns of a PDF or in several years. A
        // regex hit there is not an authoritative operand-to-period assignment.
        let facts: Vec<_> = parents
            .iter()
            .map(|i| &self.facts[*i])
            .filter(|f| f.locator.contains('!') || f.kind == FactKind::RootFact)
            .collect();
        if facts
            .first()
            .is_some_and(|first| facts.iter().any(|f| f.file != first.file))
            || facts.iter().any(|f| !claims::compatible_subject(ctx, f))
        {
            return false;
        }
        if let Some(expected) = period(ctx) {
            let periods: Vec<_> = facts.iter().filter_map(|f| f.period.as_ref()).collect();
            if !periods.is_empty() && !periods.contains(&&expected) {
                return false;
            }
        }
        true
    }
    pub(crate) fn fact(&self, i: usize) -> &Fact {
        &self.facts[i]
    }
    fn exact_inputs(&self, value: Decimal) -> impl Iterator<Item = &Fact> {
        self.facts.iter().filter(move |f| {
            f.value == value && (f.file.is_empty() || !f.hypothetical || self.scenario)
        })
    }
    pub(crate) fn expand_count(&self, value: Decimal) -> Option<Decimal> {
        if self.unresolved_scales.contains(&value) {
            return None;
        }
        let Some(ids) = self.scaled_counts.get(&value) else {
            return Some(value);
        };
        // Ambiguous scales must not be selected to suit a proposed answer.
        if self
            .exact_inputs(value)
            .any(|f| f.kind != FactKind::VerifiedDerivedFact)
        {
            return None;
        }
        let i = self.unique(ids.iter().copied())?;
        let f = &self.facts[i];
        (self.inferred_arithmetic_unit(f.value) == Some(Unit::Count)).then_some(f.value)
    }
    /// A missing unit leaves the number scalar. Conflicting units are
    /// different: the scale cannot be inferred from the proposed result.
    pub(crate) fn inferred_arithmetic_unit(&self, value: Decimal) -> Option<Unit> {
        // A literal printed unit on a single source can tell us how to
        // evaluate the expression. It does not authenticate an operand.
        if self.exact_inputs(value).any(|f| {
            f.passage.is_some()
                && (self.materials.len() != 1
                    || self.pages.len() > 1
                    || !self.materials.contains_key(&f.file))
        }) {
            return None;
        }
        if self
            .exact_inputs(value)
            .any(|f| f.unit == Unit::Unknown && f.metric == "股数")
        {
            return None;
        }
        let mut units = self.exact_inputs(value).map(|f| f.unit).filter(|u| {
            numbers::is_money(*u)
                || numbers::is_shares(*u)
                || matches!(u, Unit::PerShare | Unit::Count)
        });
        let first = units.next().unwrap_or(Unit::Unknown);
        units.all(|u| u == first).then_some(first)
    }
    pub(crate) fn stated_quantity(&self, value: Decimal) -> bool {
        self.exact_inputs(value).any(|f| {
            matches!(
                f.kind,
                FactKind::RootFact | FactKind::UserInput | FactKind::SourceAnchor
            ) && matches!(f.unit, Unit::Count | Unit::Unknown)
        })
    }
    fn leaves(&self, index: usize) -> BTreeSet<usize> {
        let mut seen = BTreeSet::new();
        let mut stack = vec![index];
        let mut result = BTreeSet::new();
        while let Some(i) = stack.pop() {
            if !seen.insert(i) {
                continue;
            }
            let inputs = &self.facts[i].parents;
            if inputs.is_empty() {
                result.insert(i);
            } else {
                stack.extend(
                    inputs
                        .iter()
                        .filter_map(|p| p.strip_prefix('f')?.parse::<usize>().ok()),
                );
            }
        }
        result
    }
    /// Identical repeated reads of one locator are harmless. Different
    /// locators, periods, user premises or units cannot break a tie by value.
    fn unique(&self, mut candidates: impl Iterator<Item = usize>) -> Option<usize> {
        let i = candidates.next()?;
        let f = &self.facts[i];
        candidates
            .all(|j| {
                let g = &self.facts[j];
                if f.kind == FactKind::VerifiedDerivedFact && g.kind == f.kind {
                    return g.currency == f.currency
                        && numbers::converted(g.value, g.unit, f.unit) == Some(f.value)
                        && self.leaves(i) == self.leaves(j);
                }
                g.kind == f.kind
                    && g.file == f.file
                    && g.locator == f.locator
                    && g.entity == f.entity
                    && g.metric == f.metric
                    && g.period == f.period
                    && g.count_label == f.count_label
                    && g.unit == f.unit
                    && g.currency == f.currency
                    && g.value == f.value
                    && g.parents == f.parents
                    && f.passage == g.passage
                    && f.origin == g.origin
                    && f.basis_type == g.basis_type
            })
            .then_some(i)
    }
    pub(crate) fn operand(&self, n: &Number) -> Option<usize> {
        let hits = self.facts.iter().enumerate().filter(|(_, f)| {
            (f.file.is_empty() || !f.hypothetical || self.scenario)
                // Unstructured text is quoted by position. It cannot establish
                // a formula operand by numerical coincidence.
                && f.passage.is_none()
                && (n.unit != Unit::Count || f.count_label == n.count_label())
                && if n.unit == Unit::Unknown {
                    // Anonymous operands can elide a unique display scale within
                    // a formula. Never infer a percentage from a bare integer.
                    n.value == f.value && !matches!(f.unit, Unit::Percent | Unit::PercentagePoints)
                } else {
                    numbers::converted(f.value, f.unit, n.unit) == Some(n.value)
                }
        });
        // Prefer an explicitly typed input over a computed intermediate with
        // the same value. Two distinct source cells must still abstain.
        let has_input = hits
            .clone()
            .any(|(_, f)| f.kind != FactKind::VerifiedDerivedFact);
        self.unique(
            hits.filter(|(_, f)| !has_input || f.kind != FactKind::VerifiedDerivedFact)
                .map(|(i, _)| i),
        )
    }
    fn same_document(&self, source: &str, url: &str) -> bool {
        source == url || self.copies.get(url).and_then(Option::as_deref) == Some(source)
    }
    pub(crate) fn references(
        &self,
        ctx: &str,
        block: &markdown::Block,
        out: &mut VerifyReport,
    ) -> Citations {
        let text = block.text.as_str();
        let mut citations = Vec::new();
        for (file, material) in &self.materials {
            let version = material.version;
            if !ctx.contains(file) && self.materials.len() != 1 {
                continue;
            }
            for c in patterns::version_citation().captures_iter(text) {
                if c[1].parse::<u32>().ok() != Some(version)
                    && !self.inside_filename(text, c.get(1).unwrap().range())
                    && !references::coordinate_context(file, text, c.get(0).unwrap())
                {
                    out.block(
                        Code::StaleVersion,
                        &c[0],
                        format!("{file} 当前版本为 {version}"),
                    );
                }
            }
            if self.stale.contains(file)
                && ctx.contains(file)
                && !self.facts.iter().any(|f| &f.file == file)
            {
                out.block(
                    Code::StaleVersion,
                    file,
                    "该材料只见旧版本回执，须重新读取。",
                );
            }
        }
        for c in patterns::material_name().captures_iter(text) {
            let label = &c[1];
            let registered = self.registered(text, c.get(1).unwrap().end());
            let link_label = label.ends_with(".pdf")
                && block.links.iter().any(|(at, url)| {
                    c.get(1).unwrap().range().contains(at)
                        && self.pages.iter().any(|(f, _)| f == url)
                });
            if !registered && !link_label {
                out.block(Code::EvidenceMismatch, &c[1], "材料登记中没有此文件。");
            }
        }
        // Bind "p.1、p.4、p.7" once, as a set. Resolving the last page
        // again in isolation can attach it to another report, or falsely
        // mark it as ambiguous when two reports both have a page 7.
        let mut metadata = numbers::metadata_spans(text);
        let mut invalid_pages = Vec::new();
        let mut page_list_end = 0;
        for c in markdown::pages(text) {
            let at = c.get(0).unwrap().start();
            // A bare URL can end in ".pdf 第7页". Only the position of
            // the digits distinguishes the page from an ID *inside* a URL.
            let pos = c
                .name("first")
                .or_else(|| c.name("before"))
                .unwrap()
                .start();
            if at < page_list_end || metadata.iter().any(|span| span.contains(&pos)) {
                continue;
            }
            let first = c
                .name("first")
                .or_else(|| c.name("before"))
                .and_then(|m| m.as_str().parse::<u64>().ok())
                .unwrap_or(0);
            let last = c
                .name("last")
                .and_then(|m| m.as_str().parse::<u64>().ok())
                .unwrap_or(first);
            let mut requested: Vec<u64> = if last >= first && last - first <= 1000 {
                (first..=last).collect()
            } else {
                vec![]
            };
            let tail = &text[c.get(0).unwrap().end()..];
            let mut rest = tail;
            while let Some(m) = patterns::following_page().captures(rest) {
                let next = &rest[m[0].len()..];
                // A comma can also start a date or a quantity. Preserve these
                // numbers for financial checks instead of scheduling PDF reads.
                if m.name("label").is_none()
                    && !m[0].ends_with(['页', '頁'])
                    && markdown::date_or_quantity(
                        rest,
                        m.name("first").unwrap().start(),
                        m[0].len(),
                    )
                {
                    break;
                }
                if next.starts_with(|c: char| c.is_ascii_digit() || c == '.')
                    || m.name("label").is_none()
                        && !next.is_empty()
                        && !next.starts_with(|c: char| {
                            c.is_whitespace() || "、,，。；）)】".contains(c)
                        })
                {
                    break;
                }
                let start = m["first"].parse::<u64>().unwrap();
                let end = m
                    .name("last")
                    .map_or(start, |p| p.as_str().parse().unwrap());
                if end < start || end - start > 1000 || requested.is_empty() {
                    break;
                }
                requested.extend(start..=end);
                rest = next;
            }
            page_list_end = text.len() - rest.len();
            metadata.push(at..page_list_end);
            let range = statement_range(text, at);
            // The page matcher accepts "PDF p.7" and can start inside a file extension.
            let filename_end = if text[..at].ends_with('.')
                && c[0].get(..3).is_some_and(|s| s.eq_ignore_ascii_case("pdf"))
            {
                at + 3
            } else {
                at
            };
            let clause = &text[range.start..filename_end];
            let local = local_pdf(clause, &self.materials).map(|(pos, f)| (range.start + pos, f));
            // Keep the link in this sentence, including Markdown destinations which
            // aren't visible in the parsed text. Never rely on the URL's filename.
            let binding = block
                .links
                .iter()
                .filter(|(pos, _)| range.contains(pos))
                .map(|(pos, url)| (*pos, Some(url)))
                .chain(local)
                .min_by_key(|(pos, _)| (*pos > at, pos.abs_diff(at)))
                .map(|(_, url)| url);
            let source = binding.flatten();
            // Match the whole range against one actual reader. Do not invent
            // web page reads or combine individual pages from two sources.
            let source = source.map(|url| {
                self.copies
                    .get(url)
                    .and_then(Option::as_ref)
                    .filter(|file| {
                        local.is_none_or(|(_, found)| found == Some(*file))
                            && requested
                                .iter()
                                .all(|p| self.pages.contains(&((*file).clone(), *p)))
                    })
                    .unwrap_or(url)
            });
            let mut candidates = self.pages.iter().filter(|(file, p)| {
                binding != Some(None)
                    && *p == first
                    && source.is_none_or(|f| f == file)
                    && !requested.is_empty()
                    && requested
                        .iter()
                        .all(|p| self.pages.contains(&(file.clone(), *p)))
            });
            if let (Some((file, _)), None) = (candidates.next(), candidates.next()) {
                let kind = if self.materials.contains_key(file) {
                    "page"
                } else {
                    "web-page"
                };
                out.content_anchors
                    .extend(requested.iter().map(|p| format!("{kind}:{file}#{p}")));
                citations.push(PageCitation {
                    at,
                    source: file.clone(),
                    pages: requested,
                });
            } else {
                invalid_pages.push(at);
                let mut pdfs = self
                    .materials
                    .keys()
                    .filter(|f| f.to_ascii_lowercase().ends_with(".pdf"));
                let single = pdfs.next().filter(|_| {
                    binding.is_none() && pdfs.next().is_none() && block.links.is_empty()
                });
                if let Some(file) = source
                    .or(single)
                    .filter(|f| self.materials.contains_key(*f))
                {
                    let mut unreadable = false;
                    let mut missing = false;
                    for &page in &requested {
                        let key = (file.clone(), page);
                        if self.unreadable.contains(&key) {
                            unreadable = true;
                            out.issue(
                                Severity::Warning,
                                Code::UnreadPage,
                                &c[0],
                                format!("{file} 第{page}页未能提取文字，不能据此判断是否披露。"),
                            );
                        } else if !self.pages.contains(&key) {
                            missing = true;
                            if page > 0 && out.missing_pages.len() < 4 {
                                out.missing_pages.insert(key);
                            }
                        }
                    }
                    if unreadable && !missing {
                        continue;
                    }
                }
                out.block(
                    Code::UnreadPage,
                    &c[0],
                    "请指明 PDF 文件或链接，并逐页读取所引原件的全部物理页。",
                );
            }
        }
        Citations {
            metadata,
            invalid_pages,
            pages: citations,
            cells: self.resolve_cells(text, ctx, out),
            lines: self.line_references(block, out),
            links: block.links.clone(),
        }
    }
}

/// Only a single explicitly dated request is eligible for indexed lookup.
pub fn lookup_period(question: &str) -> Option<Period> {
    let mut periods = patterns::financial_period().find_iter(question);
    let p = Period::parse(periods.next()?.as_str());
    (periods.next().is_none() && !matches!(p, Period::Raw(_))).then_some(p)
}
