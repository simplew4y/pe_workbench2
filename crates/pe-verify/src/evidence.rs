use crate::{
    arithmetic, markdown,
    numbers::{self, Number},
    patterns, Code, Fact, FactKind, Receipt, Severity, VerifyReport, VerifyRequest,
};
use pe_core::{CellRange, Decimal, Period, Unit};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn norm(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '營' => '营',
            '經' => '经',
            '潤' => '润',
            '報' => '报',
            '際' => '际',
            '國' => '国',
            '則' => '则',
            '準' => '准',
            '庫' => '库',
            '貨' => '货',
            '億' => '亿',
            '萬' => '万',
            '轉' => '转',
            '現' => '现',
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
    if let Some(m) = patterns::financial_period().find_iter(s).last() {
        return Some(Period::parse(m.as_str()));
    }
    patterns::han_year().find(s).and_then(|m| {
        let digits: String = m
            .as_str()
            .chars()
            .take(4)
            .map(|c| {
                "零一二三四五六七八九"
                    .find(c)
                    .map_or('0', |i| char::from(b'0' + (i / 3) as u8))
            })
            .collect();
        digits.parse().ok().map(Period::Annual)
    })
}
fn metric(s: &str) -> &'static str {
    for (names, key) in [
        (&["内存容量"][..], "内存容量"),
        (&["单价"][..], "单价"),
        (&["毛利率"][..], "毛利率"),
        (&["净利率", "利润率", "利率"], "利润率"),
        (&["归母净利", "净利润", "净利"], "净利"),
        (&["经营利润"], "经营利润"),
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
fn column(s: &str) -> &str {
    let a = s.rfind("已报告");
    let b = s.rfind("非国际");
    match (a, b) {
        (_, Some(j)) if a.is_none_or(|i| j > i) => "非国际准则",
        (Some(_), _) => "已报告",
        _ => "",
    }
}
fn simple(value: Decimal, unit: Unit, file: &str, locator: &str, metric: &str) -> Fact {
    Fact {
        kind: FactKind::RootFact,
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
#[derive(Clone)]
pub struct Ledger {
    scenario: bool,
    ranges: Vec<(String, CellRange)>,
    pub(crate) computed: BTreeSet<Decimal>,
    facts: Vec<Fact>,
    used: BTreeSet<usize>,
    pub(crate) urls: BTreeSet<String>,
    pages: BTreeSet<(String, u64)>,
    cells: BTreeSet<(String, String)>,
    materials: BTreeMap<String, crate::Material>,
    stale: BTreeSet<String>,
    dividends: Vec<(String, Decimal)>,
}
impl Ledger {
    fn add(&mut self, mut f: Fact) -> usize {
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
            .filter(|f| {
                !f.file.is_empty()
                    && (!f.column.is_empty()
                        || f.metric.contains("股利")
                        || f.metric == "存货" && f.unit == Unit::QianYuan
                        || f.locator.contains('!') && f.period.is_some())
            })
            .collect()
    }
    pub(crate) fn used_facts(&self) -> Vec<Fact> {
        self.used.iter().map(|&i| self.facts[i].clone()).collect()
    }
    pub fn new(r: &VerifyRequest) -> Self {
        let mut l = Self {
            scenario: r.scenario
                || r.prior_questions
                    .iter()
                    .chain([&r.question])
                    .any(|q| patterns::scenario().is_match(q)),
            ranges: vec![],
            computed: BTreeSet::new(),
            facts: vec![],
            used: BTreeSet::new(),
            urls: BTreeSet::new(),
            pages: BTreeSet::new(),
            cells: BTreeSet::new(),
            materials: r.materials.clone(),
            stale: BTreeSet::new(),
            dividends: vec![],
        };
        for q in r.prior_questions.iter().chain([&r.question]) {
            for n in numbers::scan(q) {
                if !numbers::metadata(q, &n)
                    && !q[n.end..].starts_with(['字', '项', '个', '道', '种'])
                {
                    let s = scope_text(q, &n);
                    let mut f = simple(n.value, n.unit, "", "题设", metric(s));
                    f.period = period(s);
                    f.hypothetical = true;
                    let i = l.add(f);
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
            l.scenario(q);
        }
        for t in r.previous_evidence.iter().chain(&r.evidence) {
            l.receipt(t, r);
        }
        l.workbook_changes();
        l
    }
    fn workbook_changes(&mut self) {
        let mut groups: BTreeMap<(String, String, String), Vec<(i32, usize)>> = BTreeMap::new();
        for (i, f) in self.facts.iter().enumerate() {
            if f.locator.contains('!') && !f.metric.is_empty() {
                if let Some(Period::Annual(y)) = f.period {
                    groups
                        .entry((f.file.clone(), f.entity.clone(), f.metric.clone()))
                        .or_default()
                        .push((y, i));
                }
            }
        }
        for rows in groups.values_mut() {
            rows.sort_unstable();
            rows.dedup_by_key(|x| x.0);
            for both in rows.windows(2) {
                let [(y, a), (z, b)] = both else { continue };
                if z - y != 1 || self.facts[*a].unit != self.facts[*b].unit {
                    continue;
                }
                let unit = self.facts[*b].unit;
                let base = self.facts[*a].value;
                let last = self.facts[*b].value;
                if let Some(delta) = last.checked_sub(base) {
                    let d = self.derive(delta, unit, &[*a, *b], "同比增量");
                    if let Some(ratio) = delta.checked_div(base) {
                        self.derive(ratio, Unit::DecimalRatio, &[d, *a], "同比增速");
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
    fn scenario(&mut self, q: &str) {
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
            .map(|(v, u)| self.facts.iter().position(|f| f.value == v && f.unit == u))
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
        if !t.ok
            || t.partial
            || v["partial"] == true
            || v["ok"] == false
            || v["error"].is_string()
            || matches!(field(v, "status"), "partial" | "failed")
            || matches!(tag, "search_leads" | "SearchLead")
        {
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
                if !file.is_empty() && t.args["mode"] == "page" && t.args["page"] == v["page"] =>
            {
                if let (Some(page), Some(s)) = (
                    v["page"].as_u64(),
                    v["text"].as_str().filter(|s| !s.trim().is_empty()),
                ) {
                    self.pages.insert((file.into(), page));
                    self.read_text(file, &format!("p{page}"), s);
                    if let Some(links) = v["links"].as_array() {
                        self.urls
                            .extend(links.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                }
            }
            "text_read" if !file.is_empty() => {
                if let Some(lines) = v["lines"].as_array() {
                    for row in lines {
                        if let Some(s) = row["text"].as_str() {
                            self.read_text(file, &format!("L{}", row["line"]), s);
                        }
                    }
                }
            }
            "web_fetch" | "deepseek_fetch"
                if tag == "web_document"
                    && !field(v, "text").trim().is_empty()
                    && !field(v, "url").is_empty() =>
            {
                let url = field(v, "url");
                self.urls.insert(url.into());
                self.read_text(url, "正文", field(v, "text"));
            }
            "workbook_query" | "model_whatif" | "workbook_trace" if !file.is_empty() => {
                if let Some(rows) = v["cells"].as_array() {
                    for sheet in v["sheet_dimensions"].as_array().into_iter().flatten() {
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
                            self.ranges.push((file.to_owned(), range));
                        }
                    }
                    let mut native_cells = Vec::new();
                    for c in rows {
                        let cell = field(c, "cell");
                        if cell.parse::<pe_core::CellRef>().is_err() {
                            continue;
                        }
                        self.cells.insert((file.into(), cell.into()));
                        if let Ok(val) = field(c, "value").parse() {
                            let unit =
                                serde_json::from_value(c["unit"].clone()).unwrap_or(Unit::Unknown);
                            let mut f = simple(val, unit, file, cell, field(c, "metric"));
                            f.entity = field(c, "entity").into();
                            f.period = serde_json::from_value(c["period"].clone()).ok();
                            native_cells.push(self.add(f));
                        }
                    }
                    if t.name == "model_whatif" && !native_cells.is_empty() {
                        let mut parents = native_cells;
                        let changes = t.args["changes"].as_object();
                        let proven = changes.is_some_and(|items| {
                            !items.is_empty()
                                && items.values().all(|v| {
                                    let Some(val) =
                                        v.as_str().and_then(|s| s.parse::<Decimal>().ok())
                                    else {
                                        return false;
                                    };
                                    self.facts
                                        .iter()
                                        .position(|f| f.locator == "题设" && f.value == val)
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
                            if let Ok(x) = field(c, "value").parse::<Decimal>() {
                                let addr = field(c, "cell");
                                self.cells.insert((file.into(), addr.into()));
                                let mut f = simple(
                                    x,
                                    serde_json::from_value(c["unit"].clone())
                                        .unwrap_or(Unit::Unknown),
                                    file,
                                    addr,
                                    field(c, "metric"),
                                );
                                f.entity = field(c, "entity").into();
                                f.period = serde_json::from_value(c["period"].clone()).ok();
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
                        if let Some(i) = self.facts.iter().position(|f| f.value == x && f.unit == a)
                        {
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
    fn read_text(&mut self, file: &str, loc: &str, text: &str) {
        self.urls.extend(markdown::urls(text).map(str::to_owned));
        for c in patterns::dividend_disclosure().captures_iter(text) {
            if let Ok(v) = c[1].parse::<Decimal>() {
                self.dividends.push((file.into(), v));
                let p = self.add(simple(v, Unit::Yuan, file, loc, "每10股现金股利"));
                self.derive(v / Decimal::TEN, Unit::Yuan, &[p], "每股股利");
                self.derive(v / Decimal::TEN, Unit::PerShare, &[p], "每股股利");
            }
        }
        let mut year = None;
        let mut columns = false;
        let mut table_unit = Unit::Unknown;
        let mut year_columns = Vec::new();
        let mut section = "";
        for line in text.lines() {
            let s = norm(line);
            if let Some(y) = period(&s) {
                year = Some(y);
            }
            if s.contains("已报告") {
                columns = true;
            }
            if s.contains("单位")
                || s.contains(['元', '圓']) && !s.chars().any(|c| c.is_ascii_digit())
            {
                let unit = Unit::parse(&s);
                if unit != Unit::Unknown {
                    table_unit = unit;
                }
            }
            if patterns::inventory_heading().is_match(&s) {
                section = "存货";
            }
            if patterns::year_header().is_match(&s) {
                year_columns = patterns::four_digits()
                    .find_iter(&s)
                    .filter_map(|m| m.as_str().parse::<i32>().ok())
                    .collect();
                continue;
            }
            let label = metric(&s);
            let label = if label.is_empty() && s.contains("总計") {
                section
            } else {
                label
            };
            let nums: Vec<_> = numbers::scan(&s)
                .filter(|n| !numbers::metadata(&s, n) && !section_number(&s, n))
                .collect();
            let margin = columns
                && (s.contains("利润率") || s.contains("利率"))
                && nums.len() == 2
                && nums.iter().all(|n| n.unit == Unit::Percent);
            let dated = year_columns.len() == nums.len() && !year_columns.is_empty();
            for (i, n) in nums.into_iter().enumerate() {
                let unit = if n.unit == Unit::Unknown {
                    table_unit
                } else {
                    n.unit
                };
                let clause_label = metric(scope_text(&s, &n));
                let mut f = simple(
                    n.value,
                    unit,
                    file,
                    loc,
                    if clause_label.is_empty() {
                        label
                    } else {
                        clause_label
                    },
                );
                f.period = if dated {
                    Some(Period::Annual(year_columns[i]))
                } else {
                    year.clone()
                };
                f.column = if margin {
                    if i == 0 {
                        "已报告"
                    } else {
                        "非国际准则"
                    }
                } else {
                    column(scope_text(&s, &n))
                }
                .into();
                self.add(f);
            }
        }
    }
    pub(crate) fn cell_formula(&mut self, expr: &str, ctx: &str) -> bool {
        let books: BTreeSet<_> = self.cells.iter().map(|(f, _)| f).collect();
        let file = if books.len() == 1 {
            books.first().copied()
        } else {
            books.into_iter().find(|f| ctx.contains(f.as_str()))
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
            match sheets.iter().find(|s| ctx.contains(**s)) {
                Some(s) => s,
                None => return false,
            }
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
                self.facts
                    .iter()
                    .position(|f| &f.file == file && f.locator == a.to_string())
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
        let named: Vec<_> = patterns::entity_label()
            .find_iter(ctx)
            .map(|m| m.as_str())
            .collect();
        // A value may occur in multiple columns of a PDF or in several years. A
        // regex hit there is not an authoritative operand-to-period assignment.
        let facts: Vec<_> = parents
            .iter()
            .map(|i| &self.facts[*i])
            .filter(|f| f.locator.contains('!'))
            .collect();
        if !named.is_empty()
            && facts
                .iter()
                .any(|f| !f.entity.is_empty() && !named.iter().any(|e| f.entity.contains(e)))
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
    pub(crate) fn operand(&self, n: &Number) -> Option<usize> {
        self.facts.iter().position(|f| {
            (f.file.is_empty() || !f.hypothetical || self.scenario)
                && numbers::matches(f.value, f.unit, n)
        })
    }
    pub(crate) fn references(&self, ctx: &str, text: &str, out: &mut VerifyReport) {
        for (file, material) in &self.materials {
            let version = material.version;
            if !ctx.contains(file) && self.materials.len() != 1 {
                continue;
            }
            for c in patterns::version_citation().captures_iter(text) {
                if c[1].parse::<u32>().ok() != Some(version) {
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
        let named: Vec<_> = self
            .materials
            .keys()
            .filter(|name| ctx.contains(name.as_str()))
            .collect();
        for c in patterns::material_name().captures_iter(text) {
            let label = &c[1];
            let registered = self.materials.keys().any(|n| {
                label == n
                    || label.strip_suffix(n).is_some_and(|p| {
                        ["见", "读取", "原件", "附件", "来源", "参照"]
                            .iter()
                            .any(|v| p.ends_with(v))
                    })
            });
            if !registered {
                out.block(Code::EvidenceMismatch, &c[1], "材料登记中没有此文件。");
            }
        }
        for c in markdown::pages(text) {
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
                let p = m.get(1).unwrap();
                requested.push(p.as_str().parse().unwrap());
                rest = &rest[p.end()..];
            }
            let prefix = &text[..c.get(0).unwrap().start()];
            let clause = prefix
                .rsplit(['。', '；', ';', '\n'])
                .next()
                .unwrap_or(prefix);
            let citation_file = self
                .materials
                .keys()
                .filter(|f| f.ends_with(".pdf"))
                .filter_map(|f| {
                    let short = f.trim_end_matches(".pdf").split('_').next()?;
                    clause.rfind(short).map(|at| (at, f))
                })
                .max_by_key(|(at, _)| *at)
                .map(|(_, f)| f);
            let mut candidates = self
                .pages
                .iter()
                .filter(|(f, p)| *p == first && citation_file.is_none_or(|file| file == f));
            if let Some((file, _)) = candidates.find(|(file, _)| {
                !requested.is_empty()
                    && requested
                        .iter()
                        .all(|p| self.pages.contains(&(file.clone(), *p)))
            }) {
                out.content_anchors
                    .extend(requested.iter().map(|p| format!("page:{file}#{p}")));
            } else {
                out.block(
                    Code::UnreadPage,
                    &c[0],
                    "请用 pdf_read 单页读回所引材料与全部物理页。",
                );
            }
        }
        for c in markdown::cells(text) {
            let raw_sheet = c["sheet"].trim_matches('\'');
            let sheet = self
                .cells
                .iter()
                .filter_map(|(_, addr)| addr.split_once('!'))
                .map(|(s, _)| s.trim_matches('\''))
                .filter(|s| {
                    raw_sheet == *s
                        || raw_sheet.strip_suffix(*s).is_some_and(|p| {
                            [
                                "见", "据", "自", "于", "为", "参照", "出处", "附件", "在", "按",
                                "是", "即", "与", "及", "核实", "只有", "由", "但", "复核", "指向",
                                "将", "取", "读取",
                            ]
                            .iter()
                            .any(|suffix| p.ends_with(suffix))
                        })
                })
                .max_by_key(|s| s.len())
                .unwrap_or(raw_sheet);
            let addr = format!(
                "{}!{}:{}",
                pe_core::format_sheet(sheet),
                &c["cell"],
                c.name("last").map_or(&c["cell"], |m| m.as_str())
            );
            let file = c.name("file").map(|m| m.as_str());
            let valid = addr.parse::<CellRange>().is_ok_and(|r| {
                let in_scope = |f: &str| {
                    file.map_or_else(
                        || named.is_empty() || named.iter().any(|n| n.as_str() == f),
                        |name| name == f,
                    )
                };
                let mut by_file: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
                for (f, loc) in &self.cells {
                    if !in_scope(f) {
                        continue;
                    }
                    let Ok(a) = loc.parse::<pe_core::CellRef>() else {
                        continue;
                    };
                    if a.sheet == r.sheet
                        && (r.start.row..=r.end.row).contains(&a.coord.row)
                        && (r.start.col..=r.end.col).contains(&a.coord.col)
                    {
                        by_file.entry(f).or_default().push(loc);
                    }
                }
                let covers = |range: &CellRange| {
                    range.sheet == r.sheet
                        && range.start.row <= r.start.row
                        && range.start.col <= r.start.col
                        && range.end.row >= r.end.row
                        && range.end.col >= r.end.col
                };
                for (f, range) in &self.ranges {
                    if in_scope(f) && covers(range) {
                        by_file.entry(f).or_default();
                    }
                }
                let area =
                    u64::from(r.end.row - r.start.row + 1) * u64::from(r.end.col - r.start.col + 1);
                for (f, cells) in by_file {
                    if cells.len() as u64 != area
                        && !self
                            .ranges
                            .iter()
                            .any(|(file, range)| file == f && covers(range))
                    {
                        continue;
                    }
                    if r.start == r.end {
                        let tail = text[c.get(0).unwrap().end()..].trim_start();
                        if let Some(rhs) = tail.strip_prefix(['=', '＝']) {
                            if let Some(n) = numbers::scan(rhs).next().filter(|n| {
                                rhs[..n.start].trim().is_empty()
                                    && !rhs[n.end..].trim_start().starts_with([
                                        '+', '＋', '−', '－', '-', '×', '÷', '*', '/', '^',
                                    ])
                            }) {
                                let claim = &text
                                    [c.get(0).unwrap().start()..text.len() - rhs.len() + n.end];
                                if let Some(loc) = cells.first() {
                                    if let Some(source) = self.facts.iter().find(|v| {
                                        v.file == f
                                            && v.locator == *loc
                                            && v.kind == FactKind::RootFact
                                            && !numbers::matches(v.value, v.unit, &n)
                                    }) {
                                        out.block(
                                            Code::EvidenceMismatch,
                                            claim,
                                            format!(
                                                "{f} {loc} 已核实单元格原值 {} {:?}",
                                                source.value, source.unit
                                            ),
                                        );
                                    }
                                } else {
                                    out.block(
                                        Code::EvidenceMismatch,
                                        claim,
                                        format!("{f} {addr} 在已读区域中为空。"),
                                    );
                                }
                            }
                        }
                    }
                    out.content_anchors
                        .extend(cells.into_iter().map(|loc| format!("cell:{f}#{loc}")));
                    return true;
                }
                false
            });
            if !valid {
                out.block(
                    Code::UnknownCell,
                    &c[0],
                    "该工作簿坐标缺少已验证的真实单元格回执。",
                );
            }
        }
    }
    pub(crate) fn claims(
        &mut self,
        text: &str,
        ctx: &str,
        covered: &[Range<usize>],
        out: &mut VerifyReport,
    ) -> bool {
        let mut bound = true;
        for c in patterns::per_share_claim().captures_iter(text) {
            if let Ok(v) = c
                .get(1)
                .or_else(|| c.get(2))
                .unwrap()
                .as_str()
                .parse::<Decimal>()
            {
                for (file, actual) in &self.dividends {
                    let named = |f: &str| ctx.contains(f.split(['_', '.']).next().unwrap_or(f));
                    let scoped = named(file)
                        || !self.materials.keys().any(|f| named(f))
                            && self.dividends.iter().all(|d| d.0 == *file);
                    if v == *actual && scoped {
                        out.block(
                            Code::DividendScaleMismatch,
                            &c[0],
                            format!(
                                "{file} 每10股派 {actual} 元，折合每股 {} 元",
                                actual / Decimal::TEN
                            ),
                        );
                    }
                }
            }
        }
        let cell_mentions: Vec<_> = markdown::cells(text)
            .map(|c| c.get(0).unwrap().range())
            .collect();
        'claims: for n in numbers::scan(text) {
            if numbers::metadata(text, &n)
                || cell_mentions.iter().any(|r| r.contains(&n.start))
                || covered.iter().any(|r| r.contains(&n.start))
                || text[n.end..].starts_with(['字', '个', '项', '道', '种'])
            {
                continue;
            }
            if out
                .blocking_issues
                .iter()
                .any(|f| f.code == Code::DividendScaleMismatch && f.claim.contains(&n.raw))
            {
                bound = false;
                continue;
            }
            let before = norm(scope_text(text, &n));
            let other = norm(ctx.strip_suffix(text).unwrap_or(""));
            // A single sentence can enumerate several accounts before citing a sheet.
            let local = before.rsplit(['、', ',']).next().unwrap_or(&before);
            let key = match metric(local) {
                "" => metric(&before),
                name => name,
            };
            let key = if key.is_empty() && before.contains("上年") {
                metric(&norm(&text[..n.start]))
            } else {
                key
            };
            let key = if key.is_empty() {
                other
                    .split_whitespace()
                    .rev()
                    .map(metric)
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
            } else {
                key
            };
            let col = column(&before);
            let col = if col.is_empty() { column(&other) } else { col };
            let yr = period(&before).or_else(|| period(&other));
            let start = text[..n.start]
                .rfind(['；', '。', ';', '\n'])
                .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
            let end = text[n.end..]
                .find(['；', '。', ';', '\n'])
                .map_or(text.len(), |i| n.end + i);
            let statement = &text[start..end];
            let cited_pages: Vec<u64> = markdown::pages(statement)
                .flat_map(|c| {
                    let first = c
                        .name("first")
                        .or_else(|| c.name("before"))
                        .and_then(|x| x.as_str().parse::<u64>().ok())
                        .unwrap_or(0);
                    let last = c
                        .name("last")
                        .and_then(|m| m.as_str().parse().ok())
                        .unwrap_or(first)
                        .min(first + 1000);
                    first..=last
                })
                .collect();
            let named: Vec<_> = self
                .materials
                .keys()
                .filter(|f| statement.contains(f.as_str()) || other.contains(f.as_str()))
                .collect();
            let entities: Vec<_> = patterns::entity_label()
                .find_iter(ctx)
                .map(|m| m.as_str())
                .collect();
            let clause_start = text[..n.start]
                .rfind(['，', '；', '。', ';', '\n'])
                .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
            let rest = &text[n.end..end];
            let stop = rest
                .find('，')
                .filter(|&j| {
                    let next = &rest[j + '，'.len_utf8()..];
                    !["见", "出处", "对应单元格", "来源"]
                        .iter()
                        .any(|p| next.trim_start().starts_with(p))
                })
                .map_or(end, |j| n.end + j);
            let refs: Vec<_> = markdown::cells(&text[clause_start..stop])
                .filter_map(|c| {
                    format!(
                        "{}!{}:{}",
                        &c["sheet"],
                        &c["cell"],
                        c.name("last").map_or(&c["cell"], |v| v.as_str())
                    )
                    .parse::<CellRange>()
                    .ok()
                })
                .collect();
            let active_key =
                (key == "总增量" || key == "贡献率") && self.facts.iter().any(|f| f.metric == key);
            let literal_amount = yr.is_some()
                && numbers::is_money(n.unit)
                && !key.is_empty()
                && !["增", "差额", "变动", "变化", "减少", "贡献", "拆解"]
                    .iter()
                    .any(|s| before.contains(s))
                && self.facts.iter().any(|f| {
                    !f.file.is_empty() && f.kind == FactKind::RootFact && metric(&f.metric) == key
                });
            let mut relevant = Vec::new();
            for (i, f) in self.facts.iter().enumerate() {
                if literal_amount
                    && (f.kind != FactKind::RootFact
                        || f.file.is_empty()
                        || metric(&f.metric) != key)
                {
                    continue;
                }
                if f.hypothetical
                    && ((!self.scenario && !f.file.is_empty())
                        || before.contains("实际披露")
                        || before.contains("公司披露")
                        || before.contains("已披露"))
                {
                    continue;
                }
                if !named.is_empty() && !f.file.is_empty() && !named.contains(&&f.file) {
                    continue;
                }
                if !f.entity.is_empty()
                    && !entities.is_empty()
                    && !entities.iter().any(|e| f.entity.contains(e))
                {
                    continue;
                }
                if yr
                    .as_ref()
                    .zip(f.period.as_ref())
                    .is_some_and(|(a, b)| a != b)
                {
                    continue;
                }
                if !col.is_empty() && f.column != col {
                    continue;
                }
                if active_key && f.metric != key {
                    continue;
                }
                if n.raw.ends_with('行') && f.metric != "工作表行数"
                    || n.raw.ends_with('列') && f.metric != "工作表列数"
                {
                    continue;
                }
                if !cited_pages.is_empty()
                    && f.locator
                        .strip_prefix('p')
                        .and_then(|p| p.parse::<u64>().ok())
                        .is_some_and(|p| !cited_pages.contains(&p))
                {
                    continue;
                }
                if !refs.is_empty()
                    && f.locator.contains('!')
                    && !f.locator.parse::<pe_core::CellRef>().is_ok_and(|cell| {
                        refs.iter().any(|range| {
                            range.sheet == cell.sheet
                                && (range.start.row..=range.end.row).contains(&cell.coord.row)
                                && (range.start.col..=range.end.col).contains(&cell.coord.col)
                        })
                    })
                {
                    continue;
                }
                if !key.is_empty()
                    && !f.metric.is_empty()
                    && !metric(&f.metric).is_empty()
                    && key != metric(&f.metric)
                    && key != f.metric
                {
                    continue;
                }
                relevant.push(i);
            }
            if let Some(i) = relevant.iter().copied().find(|&i| {
                let f = &self.facts[i];
                // A verified display scale can be omitted in prose, but cannot be invented for an untyped fact.
                !(f.kind == FactKind::VerifiedDerivedFact
                    && f.unit == Unit::Unknown
                    && n.unit != Unit::Unknown)
                    && numbers::matches(f.value, f.unit, &n)
            }) {
                self.use_fact(i);
                continue;
            }
            bound = false;
            // A nearby number or an ambiguous table row can suggest a review item,
            // but only a scoped source contradiction can demand a factual repair.
            let mut conflict = None;
            let threshold = [
                "阈值", "假设", "低于", "高于", "跌破", "超过", "小于", "大于", "＜", "＞",
            ]
            .iter()
            .any(|p| before.contains(p));
            let mut numeric_source = relevant.iter().map(|&i| &self.facts[i]).filter(|f| {
                f.kind == FactKind::RootFact
                    && !f.file.is_empty()
                    && !key.is_empty()
                    && key == metric(&f.metric)
                    && f.unit != Unit::Unknown
                    && n.unit != Unit::Unknown
                    && numbers::converted(f.value, f.unit, n.unit).is_some()
                    && (f.locator.contains('!') && yr.is_some() && !entities.is_empty()
                        || !cited_pages.is_empty()
                        || matches!(
                            n.unit,
                            Unit::Gigabit | Unit::Gigabyte | Unit::PricePerGb | Unit::PricePerGB
                        ))
            });
            if let Some(f) = numeric_source.next() {
                if numeric_source.all(|other| {
                    other.file == f.file && other.unit == f.unit && other.value == f.value
                }) && (literal_amount
                    || !cited_pages.is_empty()
                        && numbers::is_money(n.unit)
                        && key == metric(&before)
                    || matches!(
                        n.unit,
                        Unit::Gigabit | Unit::Gigabyte | Unit::PricePerGb | Unit::PricePerGB
                    ))
                    && !threshold
                {
                    conflict = Some((Code::EvidenceMismatch, f));
                }
            }
            let explicit_cell = refs.len() == 1
                && refs[0].start == refs[0].end
                && !key.is_empty()
                && !statement.contains(['÷', '×', '/', '*', '=']);
            let claimed_source = !cited_pages.is_empty()
                || !named.is_empty()
                || literal_amount
                || before.contains("上年");
            for f in self.facts.iter().filter(|f| {
                explicit_cell
                    && f.locator.parse::<pe_core::CellRef>().is_ok_and(|cell| {
                        cell.sheet == refs[0].sheet && cell.coord == refs[0].start
                    })
                    && (named.is_empty() || named.contains(&&f.file))
                    && metric(&f.metric) == key
            }) {
                if !numbers::matches(f.value, f.unit, &n)
                    || yr
                        .as_ref()
                        .zip(f.period.as_ref())
                        .is_some_and(|(a, b)| a != b)
                {
                    conflict = Some((Code::EvidenceMismatch, f));
                    break;
                }
            }
            for &i in &relevant {
                let f = &self.facts[i];
                if key.is_empty() || (key != metric(&f.metric) && key != f.metric) {
                    continue;
                }
                if active_key && f.kind == FactKind::VerifiedDerivedFact && f.metric == key {
                    if f.unit == Unit::Unknown && numbers::is_money(n.unit) && key == "总增量" {
                        if !numbers::rounded(f.value, &n) {
                            out.block(Code::ArithmeticMismatch,&n.raw,format!("按题设原金额口径，{key}应为 {}；题设未指定币值单位，另换单位须给出换算依据。", f.value));
                            continue 'claims;
                        }
                    } else if f.unit == n.unit
                        || n.unit != Unit::Unknown
                            && f.unit != Unit::Unknown
                            && numbers::converted(f.value, f.unit, n.unit).is_some()
                    {
                        conflict = Some((Code::ArithmeticMismatch, f));
                        break;
                    }
                }
                if !col.is_empty()
                    && f.column == col
                    && self.facts.iter().any(|other| {
                        other.file == f.file
                            && other.locator == f.locator
                            && other.period == f.period
                            && other.metric == f.metric
                            && !other.column.is_empty()
                            && other.column != col
                            && numbers::matches(other.value, other.unit, &n)
                    })
                {
                    conflict = Some((Code::ColumnMismatch, f));
                    break;
                }
                if !claimed_source
                    || threshold
                    || !numbers::is_money(n.unit)
                    || !numbers::is_money(f.unit)
                    || f.kind != FactKind::RootFact
                    || f.file.is_empty()
                {
                    continue;
                }
                let Some(v) = numbers::converted(f.value, f.unit, n.unit) else {
                    continue;
                };
                if v != Decimal::ZERO
                    && n.value != Decimal::ZERO
                    && [10, 100, 10000].into_iter().any(|k| {
                        [
                            v.checked_mul(Decimal::from(k)),
                            v.checked_div(Decimal::from(k)),
                        ]
                        .into_iter()
                        .flatten()
                        .any(|x| numbers::rounded(x, &n))
                    })
                {
                    conflict = Some((Code::MagnitudeMismatch, f));
                    break;
                }
            }
            if let Some((code, fact)) = conflict {
                out.block(
                    code,
                    &n.raw,
                    format!(
                        "{} {} {} 原值 {} {:?}，本单位应为 {}",
                        fact.file,
                        fact.locator,
                        fact.metric,
                        fact.value,
                        fact.unit,
                        numbers::converted(fact.value, fact.unit, n.unit)
                            .unwrap_or(fact.value)
                            .normalize()
                    ),
                );
            } else {
                out.issue(
                    Severity::Warning,
                    Code::UnsupportedValue,
                    &n.raw,
                    "本地索引未绑定该数值，审校时请区分题设、假设、推导与原始披露。",
                );
            }
        }
        bound
    }
}
