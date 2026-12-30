//! Literal amounts in a PDF text layer. These are page coordinates for a
//! reviewer, never table cells, accounting identities, or formula operands.
use super::*;
use pe_core::Currency;

#[derive(Clone)]
pub(super) struct Row {
    file: String,
    loc: String,
    start: usize,
    text: String,
    unit: Unit,
    currency: Currency,
    // Only used to veto a conflicting explicit date. Never assign a year
    // to a quote or write it into the project index.
    heading: Option<Period>,
}

fn declared_scale(line: &str) -> Option<(Unit, Currency)> {
    let label = line.trim().trim_matches(['（', '）', '(', ')']);
    let label = label
        .strip_prefix("单位：")
        .or_else(|| label.strip_prefix("单位:"))
        .unwrap_or(label);
    let label = label.split(['，', ',']).next()?.trim();
    let unit = Unit::declared(label);
    numbers::is_money(unit).then(|| (unit, Currency::parse(label)))
}

impl Row {
    pub(super) fn collect(file: &str, loc: &str, text: &str, mut start: usize) -> Vec<Self> {
        let mut scale = None;
        let mut heading = None;
        let mut rows = Vec::new();
        for line in text.split_inclusive('\n') {
            let at = start;
            start += line.chars().count();
            let line = line.trim_end();
            if line.is_empty() {
                continue;
            }
            let s = norm(line);
            if let Some(unit) = declared_scale(&s) {
                scale = Some(unit);
                continue;
            }
            if let Some(p) = period(&s) {
                // A column list has no single period. It requires the table reader.
                let years = patterns::financial_period().find_iter(&s).count()
                    + patterns::han_year().find_iter(&s).count();
                heading = (years == 1).then_some(p);
                scale = None;
                continue;
            }
            let Some((unit, currency)) = scale else {
                continue;
            };
            let Some(first) = s.find(|c: char| c.is_ascii_digit()) else {
                // A wrapped row name can occur between intact rows. It cannot
                // supply an amount, a new unit or a new section.
                if s.contains(['。', '，', '：', ':', '（', '(', '%', '％', '元', '股']) {
                    scale = None;
                }
                continue;
            };
            // A single row must have a text label and multiple separated
            // numeric fields. No continuations, mixed units or inline prose.
            let values = &s[first..];
            if first == 0
                || !s[..first].contains(char::is_alphabetic)
                || !values.chars().all(|c| {
                    c.is_ascii_digit() || c.is_whitespace() || ",.－—–−-+()（）".contains(c)
                })
                || values
                    .split_whitespace()
                    .filter(|v| v.contains(|c: char| c.is_ascii_digit()))
                    .count()
                    < 2
            {
                scale = None;
                continue;
            }
            rows.push(Self {
                file: file.into(),
                loc: loc.into(),
                start: at,
                text: line.into(),
                unit,
                currency,
                heading: heading.clone(),
            });
        }
        rows
    }

    fn occurrence(&self, n: &Number, first: &Number) -> Option<Fact> {
        if self.unit != first.unit {
            return None;
        }
        let mut found = None;
        let mut established = false;
        for v in numbers::scan(&self.text) {
            let bracket = self.text[..v.start].ends_with(['(', '（'])
                && self.text[v.end..].starts_with([')', '）']);
            let signed = if bracket || v.raw.starts_with(['-', '−', '－']) {
                -v.value.abs()
            } else {
                v.value
            };
            if signed == first.value {
                if established {
                    return None;
                }
                established = true;
            }
            if signed == n.value {
                if found.is_some() {
                    return None;
                }
                let start = if bracket {
                    self.text[..v.start].char_indices().next_back()?.0
                } else {
                    v.start
                };
                let end = if bracket {
                    v.end + self.text[v.end..].chars().next()?.len_utf8()
                } else {
                    v.end
                };
                let mut fact = simple(signed, self.unit, &self.file, &self.loc, "");
                fact.currency = self.currency;
                fact.passage = Some(crate::Passage {
                    offset: self.start + self.text[..start].chars().count(),
                    raw_text: self.text[start..end].to_owned(),
                    context: self.text.clone(),
                });
                found = Some(fact);
            }
        }
        established.then_some(found).flatten()
    }
}

/// Use a complete sentence only to resolve a final citation common to
/// semicolon-separated clauses. Never transfer it through a full stop.
fn sentence(text: &str, at: usize) -> Range<usize> {
    let start = text[..at]
        .rfind(['。', '！', '？', '\n'])
        .map_or(0, |i| i + text[i..].chars().next().unwrap().len_utf8());
    let end = text[at..]
        .find(['。', '！', '？', '\n'])
        .map_or(text.len(), |i| at + i);
    start..end
}

impl Ledger {
    pub(super) fn quote_row(&mut self, text: &str, n: &Number, refs: &Citations) -> bool {
        if self.rows.is_empty() || !(numbers::is_money(n.unit) || n.unit == Unit::Unknown) {
            return false;
        }
        let range = sentence(text, n.start);
        let mut citations = refs.pages.iter().filter(|p| range.contains(&p.at));
        let Some(page) = citations.next() else {
            return false;
        };
        if citations.next().is_some()
            || refs.invalid_pages.iter().any(|p| range.contains(p))
            || refs
                .links
                .iter()
                .any(|(at, url)| range.contains(at) && !self.same_document(&page.source, url))
            || refs.lines.iter().any(|(r, _, _)| range.contains(&r.start))
            || refs.cells.iter().any(|c| range.contains(&c.span.start))
            || self
                .materials
                .keys()
                .any(|file| file != &page.source && text[range.clone()].contains(file))
            || self.facts.iter().any(|f| {
                f.origin.is_some()
                    && f.file == page.source
                    && page_of(f).is_some_and(|i| page.pages.contains(&i))
            })
        {
            return false;
        }
        let sentence = &text[range.clone()];
        let Some(first) = numbers::scan(sentence).find(|v| numbers::is_money(v.unit)) else {
            return false;
        };
        // A single scale may follow both ends of a stated range. Require
        // the endpoints to identify one and the same physical source row.
        let left = numbers::scan(&sentence[..first.start]).last().filter(|v| {
            v.unit == Unit::Unknown
                && v.value != first.value
                && sentence[..v.start].trim_end().ends_with(['由', '从'])
                && matches!(
                    sentence[v.end..first.start].trim(),
                    "到" | "至" | "升至" | "降至" | "增至" | "减至" | "调至" | "变为" | "→"
                )
        });
        let starter = left.as_ref().unwrap_or(&first);
        let first_in_pair = left.is_some() && n.start == range.start + starter.start;
        if (page.pages.len() != 1 && left.is_none())
            || n.start < range.start + starter.start
            || n.unit == Unit::Unknown
                && !first_in_pair
                && (!(n.raw.contains(',') || n.raw.contains('.'))
                    || text[n.end..]
                        .trim_start()
                        .starts_with(|c: char| c.is_alphanumeric() && !"和及与".contains(c)))
        {
            return false;
        }
        let prefix = &sentence[..first.end.max(n.end - range.start)];
        if n.unit != Unit::Unknown && first.unit != n.unit
            || numbers::scan(&prefix[first.end..])
                .any(|v| v.unit != first.unit && v.unit != Unit::Unknown)
        {
            return false;
        }
        let explicit = period(prefix);
        if explicit != period(&prefix[..first.start]) {
            return false;
        }
        let currency = Currency::parse(prefix);

        let mut hits = self
            .rows
            .iter()
            .filter(|r| {
                r.file == page.source
                    && r.loc
                        .strip_prefix('p')
                        .and_then(|s| s.parse::<u64>().ok())
                        .is_some_and(|p| page.pages.contains(&p))
                    && (explicit.is_none() || explicit == r.heading)
                    && (currency == r.currency
                        || currency == Currency::Unknown
                            && !matches!(r.currency, Currency::Hkd | Currency::Usd))
            })
            .filter(|r| r.occurrence(starter, &first).is_some());
        let Some(row) = hits.next() else {
            return false;
        };
        if hits.any(|r| (r.start, &r.loc, &r.text) != (row.start, &row.loc, &row.text)) {
            return false;
        }
        let Some(mut f) = row.occurrence(n, &first) else {
            return false;
        };
        // The explicitly qualified amount must also identify the row,
        // even when the writer has abbreviated a long legal title.
        let title = &prefix[..starter.start];
        let written = claims::clean_label(if left.is_some() {
            title.trim_end_matches(['由', '从', ' '])
        } else {
            title
        });
        let row = &f.passage.as_ref().unwrap().context;
        let label = claims::clean_label(
            row.split(|ch: char| ch.is_ascii_digit())
                .next()
                .unwrap_or("")
                .trim_end_matches(['(', '（', '+', '-', '−', '－', ' ']),
        );
        if label
            .chars()
            .rev()
            .take(2)
            .filter(|c| c.is_alphabetic())
            .count()
            != 2
            || !written
                .chars()
                .rev()
                .take(2)
                .eq(label.chars().rev().take(2))
        {
            return false;
        }
        if let Some(m) = self.materials.get(&f.file) {
            f.version = Some(m.version);
            f.sha256 = m.sha256.clone();
        }
        if !self
            .row_hits
            .iter()
            .any(|h| h.file == f.file && h.locator == f.locator && h.passage == f.passage)
        {
            f.id = format!("q{}", self.row_hits.len());
            self.row_hits.push(f);
        }
        true
    }
}
