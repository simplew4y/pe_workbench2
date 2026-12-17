//! Bind claims to their location *before* comparing numeric values.
use super::*;

pub(crate) fn metric_title(name: &str) -> &str {
    if let Some((label, unit)) = name.rsplit_once(['（', '(']) {
        if unit
            .strip_suffix(['）', ')'])
            .is_some_and(|u| Unit::declared(u) != Unit::Unknown)
        {
            return label.trim();
        }
    }
    name.trim()
}
fn subject_names(text: &str, f: &Fact) -> bool {
    let name = f.entity.split(['（', '(']).next().unwrap_or("").trim();
    !name.is_empty() && text.contains(name)
}
pub(crate) fn compatible_subject(text: &str, f: &Fact) -> bool {
    if f.entity.is_empty() || !text.contains("公司") {
        return true;
    }
    let name = f.entity.split(['（', '(']).next().unwrap_or("").trim();
    // The exact row name itself can include “公司” (e.g. shareholder
    // classifications). Only a separate company name conflicts.
    let mut remainder = text.replace(name, "");
    if f.origin.is_some() && f.metric.contains("公司") {
        remainder = remainder.replace(metric_title(&f.metric), "");
    }
    !name.is_empty() && !remainder.contains("公司")
}

fn label_in(before: &str, label: &str, f: &Fact) -> bool {
    let Some((prefix, suffix)) = before.rsplit_once(label) else {
        return false;
    };
    // A longer label may start with the same characters. Only presentation
    // words or the change label can separate a row title and its amount.
    let Some(shown) = numbers::scan(suffix).next() else {
        return false;
    };
    if shown.end != suffix.len() {
        // A list can contain a different measure after the first value.
        return false;
    }
    let rest = suffix[..shown.start].trim_matches(|c: char| !c.is_alphabetic());
    let rest = rest.trim_matches(['为', '是', '约', '达']);
    if !rest.is_empty()
        && !matches!(
            rest,
            "同比" | "同比增长" | "同比下降" | "同比增加" | "同比减少" | "同比增减"
        )
    {
        return false;
    }
    let head = prefix.trim_end();
    let entity = f.entity.split(['（', '(']).next().unwrap_or("");
    head.is_empty()
        || head.ends_with(|c: char| !c.is_alphabetic())
        || !entity.is_empty() && head.ends_with(entity)
        || patterns::financial_period()
            .find_iter(head)
            .last()
            .is_some_and(|p| p.end() == head.len())
}

// Exact labels can support a discrepancy. A shortened description can
// locate a quote, but cannot establish an accounting error by itself.
#[derive(PartialEq)]
enum Label {
    Exact,
    Shortened,
}

pub(super) fn clean_label(s: &str) -> String {
    let compact: String = norm(s).split_whitespace().collect();
    compact
        .trim_end_matches(['为', '為', '约', '是', '：', ':', '达'])
        .to_owned()
}

fn literal_anchor(passage: &crate::Passage, before: &str) -> Option<Label> {
    let mut positions = passage.context.match_indices(&passage.raw_text);
    let (at, _) = positions.next()?;
    if positions.next().is_some() {
        return None;
    }
    let raw = clean_label(&passage.context[..at]);
    let written = clean_label(before.rsplit(['，', '、', '。', '；', ';', '\n']).next()?);
    if raw.chars().filter(|c| c.is_alphabetic()).count() < 2 {
        return None;
    }
    if written == raw {
        return Some(Label::Exact);
    }
    let written = written.rsplit(['：', ':']).next()?;
    let original = raw.rsplit(['：', ':']).next()?;
    if period(&raw) != period(written)
        || written
            .split_once("公司")
            .is_some_and(|(name, _)| !original.contains(name))
    {
        return None;
    }
    let title = |s: &str| patterns::financial_period().replace(s, "").into_owned();
    let a = title(original);
    let b = title(written);
    // Different prefixes such as domestic/overseas or reported/adjusted
    // must not be collapsed just because the final two characters agree.
    if a == b
        || short_title(&a, &b)
        || b.chars().count() >= 4
            && a.chars().next() == b.chars().next()
            && a.chars().rev().take(2).eq(b.chars().rev().take(2))
            && b.chars().any(|c| c.is_ascii_uppercase())
    {
        return Some(Label::Shortened);
    }
    None
}

fn short_title(full: &str, short: &str) -> bool {
    // A shortened label must keep both ends, in order. Do not collapse
    // names separated by a single distinguishing character.
    if short.chars().count() < 4
        || full.chars().count() <= short.chars().count() + 1
        || !full.chars().take(2).eq(short.chars().take(2))
        || !full.chars().rev().take(2).eq(short.chars().rev().take(2))
    {
        return false;
    }
    let mut seq = full.chars();
    short.chars().all(|c| seq.any(|x| x == c))
}

fn signed_change(n: &Number, before: &str, growth: bool) -> Number {
    let mut shown = n.clone();
    if growth && (before.contains("下降") || before.contains("减少")) && n.value.is_sign_positive()
    {
        shown.value = -n.value;
    }
    shown
}

impl Ledger {
    fn dividends(&self, text: &str, ctx: &str, citations: &Citations, out: &mut VerifyReport) {
        for c in patterns::per_share_claim().captures_iter(text) {
            if let Ok(v) = c
                .get(1)
                .or_else(|| c.get(2))
                .unwrap()
                .as_str()
                .parse::<Decimal>()
            {
                let range = statement_range(text, c.get(0).unwrap().start());
                let pages = citations
                    .pages
                    .iter()
                    .filter(|p| range.contains(&p.at))
                    .collect::<Vec<_>>();
                let lines = citations
                    .lines
                    .iter()
                    .filter(|(span, _, _)| range.contains(&span.start))
                    .collect::<Vec<_>>();
                let scoped = self
                    .dividends
                    .iter()
                    .copied()
                    .filter(|i| {
                        let f = &self.facts[*i];
                        if !pages.is_empty() {
                            return pages.iter().any(|p| {
                                p.source == f.file
                                    && page_of(f).is_some_and(|page| p.pages.contains(&page))
                            });
                        }
                        if !lines.is_empty() {
                            return lines.iter().any(|(_, file, lines)| {
                                *file == f.file
                                    && f.locator
                                        .strip_prefix('L')
                                        .and_then(|s| s.parse::<u64>().ok())
                                        .is_some_and(|line| lines.contains(&line))
                            });
                        }
                        let named = |file: &str| {
                            ctx.contains(file.split(['_', '.']).next().unwrap_or(file))
                        };
                        named(&f.file)
                            || self.materials.len() == 1 && self.materials.contains_key(&f.file)
                    })
                    .map(|i| {
                        let f = &self.facts[i];
                        (&f.file, &f.locator, f.value)
                    })
                    .collect::<BTreeSet<_>>();
                if scoped.iter().any(|(_, _, cash)| *cash == v)
                    && !scoped.iter().any(|(_, _, cash)| *cash / Decimal::TEN == v)
                {
                    if scoped.len() != 1 {
                        out.issue(Severity::Warning,Code::DividendScaleMismatch,&c[0],
                        format!("原文有多笔每10股派息，其中包括{v}元。请逐项核对所指方案与每股单位。"));
                        continue;
                    }
                    let (file, loc, cash) = scoped.first().unwrap();
                    out.block(
                        Code::DividendScaleMismatch,
                        &c[0],
                        format!(
                            "{} {} 每10股派 {} 元，折合每股 {} 元",
                            file,
                            loc,
                            cash,
                            *cash / Decimal::TEN
                        ),
                    );
                }
            }
        }
    }
    pub(crate) fn claims(
        &mut self,
        text: &str,
        ctx: &str,
        covered: &[Range<usize>],
        citations: &Citations,
        out: &mut VerifyReport,
    ) -> bool {
        let mut bound = true;
        self.dividends(text, ctx, citations, out);
        let cell_mentions: Vec<_> = markdown::cells(text)
            .map(|c| c.get(0).unwrap().range())
            .collect();
        for n in numbers::scan(text) {
            if numbers::metadata(text, &n)
                || citations
                    .metadata
                    .iter()
                    .any(|span| span.contains(&n.start) && n.end <= span.end)
                || citations.lines.iter().any(|(r, _, _)| r.contains(&n.start))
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
            if citations
                .cells
                .iter()
                .any(|c| c.scenario_value_at == Some(n.start))
            {
                // The receipt confirms the scenario input, not a historical
                // disclosure. Never use it to skip independent review.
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
            let range = statement_range(text, n.start);
            let yr = period(&before).or_else(|| period(&other));
            let stated_year = lookup_period(&text[range.start..n.start]);
            let statement = &text[range.clone()];
            if citations.invalid_pages.iter().any(|p| range.contains(p)) {
                bound = false;
                continue;
            }
            // Multiple locations in one statement are not disambiguated
            // by the closest numerical value or by the nearest citation.
            let mut pages = citations.pages.iter().filter(|c| range.contains(&c.at));
            let cited = pages.next();
            let mut links = citations.links.iter().filter(|(at, _)| range.contains(at));
            let link = links.next();
            let mut line_refs = citations
                .lines
                .iter()
                .filter(|(span, _, _)| range.contains(&span.start));
            let lines = line_refs.next();
            if pages.any(|p| cited.is_some_and(|c| p.source != c.source || p.pages != c.pages))
                || links.any(|(_, a)| link.is_some_and(|(_, b)| a != b))
                || line_refs.any(|(_, a, r)| lines.is_some_and(|(_, b, t)| a != b || r != t))
                || (lines.is_some() && (cited.is_some() || link.is_some()))
                || cited
                    .zip(link)
                    .is_some_and(|(c, (_, url))| !self.same_document(&c.source, url))
            {
                bound = false;
                out.issue(
                    Severity::Warning,
                    Code::UnsupportedValue,
                    &n.raw,
                    "同一处有多个来源，需确认各数值对应的原件和位置。",
                );
                continue;
            }
            let refs: Vec<_> = citations
                .cells
                .iter()
                .filter(|c| range.contains(&c.span.start))
                .collect();
            let single = refs
                .first()
                .filter(|r| refs.len() == 1 && r.range.start == r.range.end);
            let named: Vec<_> = self
                .materials
                .keys()
                .filter(|f| statement.contains(f.as_str()) || other.contains(f.as_str()))
                .collect();
            let subject = named
                .iter()
                .fold(statement.to_owned(), |s, name| s.replace(name.as_str(), ""));
            let named_entity = self.facts.iter().any(|f| subject_names(&subject, f));
            let original = cited.is_some()
                || !refs.is_empty()
                || lines.is_some()
                || !named.is_empty()
                || link.is_some();
            let currency = pe_core::Currency::parse(&before);
            let hypothetical = patterns::denial().is_match(statement)
                || [
                    "阈值", "假设", "低于", "高于", "跌破", "超过", "小于", "大于", "＜", "＞",
                    "预计", "情景", "目标", "例如", "反例",
                ]
                .iter()
                .any(|w| before.contains(w))
                || statement.contains(['“', '”', '「', '」']);
            let active_key =
                matches!(key, "总增量" | "贡献率") && self.facts.iter().any(|f| f.metric == key);
            let changing = change_claim(&before);
            let mut sources = Vec::new();
            let mut inferred = Vec::new();
            let mut quotes = Vec::new();
            let mut shortened = Vec::new();
            let mut wrong_cell = None;
            for (i, f) in self.facts.iter().enumerate() {
                if n.unit == Unit::Count && f.count_label != n.count_label() {
                    continue;
                }
                if f.hypothetical
                    && ((!self.scenario && !f.file.is_empty()) || before.contains("披露"))
                {
                    continue;
                }
                if active_key && f.metric != key {
                    continue;
                }
                if f.kind == FactKind::UserInput || f.kind == FactKind::VerifiedDerivedFact {
                    if original && !active_key {
                        continue;
                    }
                    if !key.is_empty()
                        && !metric(&f.metric).is_empty()
                        && key != metric(&f.metric)
                        && key != f.metric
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
                    if !compatible_subject(&subject, f) {
                        continue;
                    }
                    // A numerically identical scalar returned by calc does not
                    // establish which two reporting periods were compared.
                    if before.contains("同比") && !f.hypothetical && f.period.is_none() {
                        continue;
                    }
                    let shown = signed_change(&n, &before, f.metric == "同比增速");
                    if numbers::matches(f.value, f.unit, &shown)
                        || f.kind == FactKind::VerifiedDerivedFact
                            && f.unit == Unit::DecimalRatio
                            && n.unit == Unit::Unknown
                            && n.value == f.value
                    {
                        inferred.push(i)
                    }
                    continue;
                }
                if let Some(page) = cited {
                    if page.source != f.file || !page_of(f).is_some_and(|p| page.pages.contains(&p))
                    {
                        continue;
                    }
                } else if let Some((_, url)) = link {
                    if url != &f.file {
                        continue;
                    }
                } else if let Some((_, file, span)) = lines {
                    if file != &f.file
                        || !f
                            .locator
                            .strip_prefix('L')
                            .and_then(|s| s.parse::<u64>().ok())
                            .is_some_and(|l| span.contains(&l))
                    {
                        continue;
                    }
                } else if !named.is_empty() && !named.contains(&&f.file) {
                    continue;
                }
                if !refs.is_empty()
                    && !f.locator.parse::<pe_core::CellRef>().is_ok_and(|a| {
                        refs.iter().any(|r| {
                            f.file == r.file
                                && a.sheet == r.range.sheet
                                && (r.range.start.row..=r.range.end.row).contains(&a.coord.row)
                                && (r.range.start.col..=r.range.end.col).contains(&a.coord.col)
                        })
                    })
                {
                    continue;
                }
                if currency != pe_core::Currency::Unknown && f.currency != currency
                    || numbers::is_money(n.unit)
                        && currency == pe_core::Currency::Unknown
                        && matches!(f.currency, pe_core::Currency::Hkd | pe_core::Currency::Usd)
                {
                    continue;
                }
                if let Some(passage) = &f.passage {
                    // Only the cited passage can corroborate a quotation. No
                    // parsing of adjacent paragraphs or inherited table axes.
                    let located = cited.is_some()
                        || lines.is_some()
                        || link.is_some()
                        || self.pages.len() == 1
                            && self.materials.len() == 1
                            && self.materials.contains_key(&f.file)
                            && page_of(f)
                                .is_some_and(|p| self.pages.contains(&(f.file.clone(), p)));
                    if !located
                        || n.unit == Unit::Unknown
                        || numbers::converted(f.value, f.unit, n.unit).is_none()
                        || self.facts.iter().any(|g| {
                            g.kind == FactKind::RootFact
                                && g.file == f.file
                                && page_of(g) == page_of(f)
                                && numbers::converted(g.value, g.unit, n.unit).is_some()
                        })
                    {
                        continue;
                    }
                    match literal_anchor(passage, &text[..n.start]) {
                        Some(Label::Exact) => quotes.push(i),
                        Some(Label::Shortened)
                            if numbers::is_money(n.unit)
                                && f.unit == n.unit
                                && (cited.is_some_and(|p| p.pages.len() == 1)
                                    || lines.is_some())
                                && stated_year.as_ref().is_none_or(|y| {
                                    period(&passage.context).as_ref() == Some(y)
                                }) =>
                        {
                            shortened.push(i)
                        }
                        _ => {}
                    }
                    continue;
                }
                if !compatible_subject(&subject, f) || named_entity && !subject_names(&subject, f) {
                    continue;
                }
                let attached = single.is_some_and(|r| {
                    r.span.end <= n.start
                        && text[r.span.end..n.start]
                            .trim_matches(|c: char| c.is_whitespace() || "是为:：=＝".contains(c))
                            .is_empty()
                });
                let exact_cell = (attached
                    || single.is_some() && !statement.contains(['÷', '×', '/', '*', '=']))
                    && (n.unit != Unit::Unknown
                        || !text[n.end..].trim_start().starts_with(char::is_alphabetic));
                let normalized = norm(&f.metric);
                let label = metric_title(&normalized);
                let matches_label = !label.is_empty()
                    && (label_in(&before, label, f)
                        || other.split_whitespace().any(|word| word == label)
                        || f.origin.is_none() && !key.is_empty() && label == key);
                let typed_period = yr.as_ref().or(stated_year.as_ref());
                if !(matches_label || attached && !changing && key.is_empty()) {
                    if f.origin.is_some()
                        && cited.is_some_and(|p| p.pages.len() == 1)
                        && !changing
                        && typed_period.is_some()
                        && f.period.as_ref() == typed_period
                        && numbers::is_money(n.unit)
                        && numbers::is_money(f.unit)
                        && !key.is_empty()
                        && metric(label) == key
                    {
                        let head = before.strip_suffix(&norm(&n.raw)).unwrap_or("");
                        let name = patterns::financial_period().replace(head, "");
                        let name = name.trim_start_matches(&f.entity);
                        if short_title(label, &clean_label(name)) {
                            shortened.push(i);
                        }
                    }
                    continue;
                }
                if typed_period.is_some_and(|p| f.period.as_ref() != Some(p)) {
                    if exact_cell && f.period.is_some() {
                        wrong_cell = Some(i)
                    }
                    continue;
                }
                if let Some(o) = &f.origin {
                    if (o.measure == pe_core::Measure::YoY)
                        != change_claim(&before.replace(label, ""))
                        || !original
                            && (!named_entity && !other.contains(label)
                                || self.materials.len() != 1)
                    {
                        continue;
                    }
                } else if !original {
                    continue;
                }
                if (numbers::converted(f.value, f.unit, n.unit).is_some()
                    && n.unit != Unit::Unknown)
                    || exact_cell && n.unit == Unit::Unknown
                {
                    sources.push(i);
                }
            }
            // Resolve the source and its scope before looking at the number.
            let source = if !sources.is_empty() {
                self.unique(sources.iter().copied())
            } else {
                self.unique(quotes.iter().copied())
            };
            if let Some(i) = source {
                let f = &self.facts[i];
                let raw = single.is_some() && f.locator.contains('!');
                let change = f
                    .origin
                    .as_ref()
                    .is_some_and(|o| o.measure == pe_core::Measure::YoY);
                let shown = signed_change(&n, &before, change);
                if raw && cell_value(f, &shown) || numbers::matches(f.value, f.unit, &shown) {
                    self.use_fact(i);
                    continue;
                }
                let direct = raw
                    || (f.origin.is_some() || f.passage.is_some())
                        && (cited.is_some()
                            || lines.is_some()
                            || yr.is_some() && named_entity
                            || matches!(
                                n.unit,
                                Unit::Gigabit
                                    | Unit::Gigabyte
                                    | Unit::PricePerGb
                                    | Unit::PricePerGB
                            ));
                if direct
                    && !hypothetical
                    && (!changing || change)
                    && !statement.replace(&n.raw, "").contains(['÷', '×', '/', '*'])
                    && !["增量", "差额", "变化", "贡献"]
                        .iter()
                        .any(|w| before.contains(w))
                {
                    let expected = numbers::converted(f.value, f.unit, n.unit).unwrap_or(f.value);
                    let magnitude = numbers::is_money(n.unit)
                        && !n.value.is_zero()
                        && !expected.is_zero()
                        && [10, 100, 1000, 10000].into_iter().any(|k| {
                            [
                                expected.checked_mul(Decimal::from(k)),
                                expected.checked_div(Decimal::from(k)),
                            ]
                            .into_iter()
                            .flatten()
                            .any(|v| numbers::rounded(v, &n))
                        });
                    out.block(
                        if magnitude {
                            Code::MagnitudeMismatch
                        } else {
                            Code::EvidenceMismatch
                        },
                        &n.raw,
                        format!(
                            "{} {} 的原值为 {} {:?}，换算到所列单位为 {}。请核对引用。",
                            f.file,
                            f.locator,
                            f.value,
                            f.unit,
                            expected.normalize()
                        ),
                    );
                    bound = false;
                    continue;
                }
            } else if let Some(i) = wrong_cell.filter(|_| !hypothetical) {
                let f = &self.facts[i];
                out.block(
                    Code::EvidenceMismatch,
                    &n.raw,
                    format!(
                        "{} {} 所在的表列为 {}，与所列期间不符。",
                        f.file, f.locator, f.column
                    ),
                );
                bound = false;
                continue;
            } else if sources.is_empty() && quotes.is_empty() {
                if let Some(i) = self.unique(shortened.into_iter()) {
                    let f = &self.facts[i];
                    let exact = if f.passage.is_some() {
                        f.value == n.value
                    } else {
                        f.origin
                            .as_ref()
                            .is_some_and(|o| o.measure == pe_core::Measure::Amount)
                            && numbers::matches(f.value, f.unit, &n)
                    };
                    if exact {
                        self.use_fact(i);
                        // Even an exact amount under an abbreviated title needs review.
                        bound = false;
                        continue;
                    }
                }
                if self.quote_row(text, &n, citations) {
                    continue;
                }
                if let Some(i) = self.unique(inferred.into_iter()) {
                    self.use_fact(i);
                    continue;
                }
                if active_key && !hypothetical {
                    if let Some(i) = self.unique(
                        self.facts
                            .iter()
                            .enumerate()
                            .filter(|(_, f)| {
                                f.kind == FactKind::VerifiedDerivedFact && f.metric == key
                            })
                            .map(|(i, _)| i),
                    ) {
                        let f = &self.facts[i];
                        if numbers::converted(f.value, f.unit, n.unit).is_some()
                            || f.unit == Unit::Unknown
                                && numbers::is_money(n.unit)
                                && !numbers::rounded(f.value, &n)
                        {
                            out.block(
                                Code::ArithmeticMismatch,
                                &n.raw,
                                format!("按同一题设口径，{key}应为 {} {:?}。", f.value, f.unit),
                            );
                            bound = false;
                            continue;
                        }
                    }
                }
            }
            bound = false;
            out.issue(
                Severity::Warning,
                Code::UnsupportedValue,
                &n.raw,
                if sources.len() + quotes.len() > 1 {
                    "有多处候选，需核对文件、表列、期间和口径。"
                } else {
                    "该数值尚未唯一绑定，请结合原件、题设或计算过程核实。"
                },
            );
        }
        bound
    }
}
