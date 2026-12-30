//! Parse the address, then resolve the workbook and sheet against the names
//! actually read. A regex match alone never validates an address.
use super::{markdown, numbers, Code, Ledger, VerifyReport};
use pe_core::{CellRange, CellRef};
use std::ops::Range;

pub(super) struct CellCitation {
    pub span: Range<usize>,
    pub file: String,
    pub range: CellRange,
    pub scenario_value_at: Option<usize>,
}

fn separated(prefix: &str) -> bool {
    prefix.is_empty()
        || prefix.ends_with(|c: char| !c.is_alphanumeric() && !"_-.‘'".contains(c))
        || [
            "按",
            "据",
            "见",
            "自",
            "于",
            "为",
            "参照",
            "对比",
            "比较",
            "对照",
            "参阅",
            "出处",
            "附件",
            "在",
            "是",
            "即",
            "与",
            "及",
            "核实",
            "只有",
            "由",
            "复核",
            "指向",
            "将",
            "取",
            "读取",
            "原件",
            "来源",
            "从",
            "参看",
            "查阅",
            "另存为",
            "另存",
            "导出",
            "副本",
            "保存为",
        ]
        .iter()
        .any(|s| prefix.ends_with(s))
}

fn contains(outer: &CellRange, inner: &CellRange) -> bool {
    outer.sheet == inner.sheet
        && outer.start.row <= inner.start.row
        && outer.start.col <= inner.start.col
        && outer.end.row >= inner.end.row
        && outer.end.col >= inner.end.col
}

impl Ledger {
    pub(super) fn registered(&self, text: &str, end: usize) -> bool {
        self.materials
            .keys()
            .chain(self.exports.iter())
            .any(|file| text[..end].strip_suffix(file).is_some_and(separated))
    }

    // Only the marker inside a complete known name is exempt. A version
    // following the extension is a real assertion about the source.
    pub(super) fn inside_filename(&self, text: &str, marker: Range<usize>) -> bool {
        self.materials
            .keys()
            .chain(self.exports.iter())
            .any(|file| {
                text.match_indices(file).any(|(start, _)| {
                    let end = start + file.len();
                    start <= marker.start
                        && marker.end <= end
                        && separated(&text[..start])
                        && !text[end..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                        && !text[end..]
                            .strip_prefix('.')
                            .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_alphanumeric()))
                })
            })
    }

    fn resolve_sheet(
        &self,
        text: &str,
        c: &regex::Captures<'_>,
        ctx: &str,
    ) -> Option<(String, CellRange)> {
        let marker = c.name("sheet")?;
        let raw = marker.as_str();
        let quoted = raw.starts_with('\'');
        let decoded = raw
            .strip_prefix('\'')
            .and_then(|s| s.strip_suffix('\''))
            .unwrap_or(raw)
            .replace("''", "'");
        let (explicit, name) = if let Some((book, sheet)) =
            decoded.strip_prefix('[').and_then(|s| s.split_once(']'))
        {
            (Some(book), sheet)
        } else {
            (c.name("file").map(|s| s.as_str()), decoded.as_str())
        };
        let candidates = self
            .sheets
            .iter()
            .filter_map(|(file, sheet)| {
                let before = if quoted {
                    if sheet != name {
                        return None;
                    }
                    &text[..marker.start()]
                } else {
                    text[..marker.end()].strip_suffix(sheet)?
                };
                // [book]sheet, 《book》sheet, book sheet and booksheet can all
                // refer to the very same registered pair.
                let prefix = before.trim_end();
                let direct = prefix.strip_suffix(file).is_some_and(separated)
                    || prefix.ends_with(&format!("《{file}》"))
                    || prefix.ends_with(&format!("[{file}]"));
                let priority = if let Some(book) = explicit {
                    if book != file {
                        return None;
                    }
                    2
                } else if direct {
                    2
                } else {
                    // A quoted sheet matched in full, so '-' can be subtraction.
                    // Keep hyphens inside unquoted names and filenames intact.
                    let boundary = separated(before) || (quoted && before.ends_with('-'));
                    if !boundary || prefix.ends_with([']', '》']) || is_workbook(prefix) {
                        return None;
                    }
                    if self
                        .materials
                        .keys()
                        .any(|f| is_workbook(f) && ctx.contains(f))
                        && !ctx.contains(file)
                    {
                        return None;
                    }
                    1
                };
                Some(((priority, sheet.len()), file, sheet))
            })
            .collect::<Vec<_>>();
        let best = candidates.iter().map(|v| v.0).max()?;
        let mut matching = candidates.into_iter().filter(|v| v.0 == best);
        let (_, file, sheet) = matching.next()?;
        if matching.next().is_some() {
            return None;
        }
        let range = format!(
            "{}!{}:{}",
            pe_core::format_sheet(sheet),
            &c["cell"],
            c.name("last").map_or(&c["cell"], |s| s.as_str())
        )
        .parse()
        .ok()?;
        Some((file.clone(), range))
    }

    pub(super) fn resolve_cells(
        &self,
        text: &str,
        ctx: &str,
        out: &mut VerifyReport,
    ) -> Vec<CellCitation> {
        let mut resolved = vec![];
        for c in markdown::cells(text) {
            let mut span = c.get(0).unwrap().range();
            let reference = self.resolve_sheet(text, &c, ctx);
            // The unquoted regex may start at the last word. Preserve the full
            // resolved name even for an unread cell, so a reread targets that sheet.
            if let (Some((_, range)), Some(marker)) = (&reference, c.name("sheet")) {
                if !marker.as_str().starts_with('\'') && c.name("file").is_none() {
                    span.start = marker.end() - range.sheet.len();
                }
            }
            let mut scenario_value_at = None;
            let hit = reference.filter(|(file, range)| {
                if text[span.end..].starts_with(|ch: char| ch.is_ascii_alphanumeric() || ch == '$')
                {
                    return false;
                }
                let addresses: Vec<_> = self
                    .cells
                    .iter()
                    .filter(|(book, _)| book == file)
                    .filter_map(|(_, loc)| loc.parse::<CellRef>().ok())
                    .filter(|a| {
                        a.sheet == range.sheet
                            && (range.start.row..=range.end.row).contains(&a.coord.row)
                            && (range.start.col..=range.end.col).contains(&a.coord.col)
                    })
                    .collect();
                let size = u64::from(range.end.row - range.start.row + 1)
                    * u64::from(range.end.col - range.start.col + 1);
                // A sparse range may contain blanks. An empty address by itself
                // is not a source for a number.
                if addresses.len() as u64 != size
                    && !(size > 1
                        && self
                            .ranges
                            .iter()
                            .any(|(book, r)| book == file && contains(r, range)))
                {
                    // Retain the resolved workbook and parsed range. Reparsing
                    // the displayed snippet alone would lose that binding.
                    if out.missing_cells.len() < 128 {
                        out.missing_cells.push((file.clone(), range.clone()));
                    }
                    return false;
                }
                if size == 1 {
                    let loc = addresses[0].to_string();
                    if let Some(rhs) = text[span.end..].trim_start().strip_prefix(['=', '＝']) {
                        if let Some(n) = numbers::scan(rhs).next().filter(|n| {
                            rhs[..n.start].trim().is_empty()
                                && !rhs[n.end..].trim_start().starts_with([
                                    '+', '＋', '−', '－', '-', '×', '÷', '*', '/', '^',
                                ])
                        }) {
                            let claim = &text[span.start..text.len() - rhs.len() + n.end];
                            let mut observed = self
                                .facts
                                .iter()
                                .filter(|f| &f.file == file && f.locator == loc)
                                .peekable();
                            let prefix = &text[super::statement_range(text, span.start).start..span.start];
                            let explicit = ["情景","假设","代入","调整后","改为","设为","试算","设定"]
                                .iter().any(|w|prefix.contains(w))
                                && !["原表","原值","披露","实际","基准","原始"].iter().any(|w|prefix.contains(w));
                            let scenario = explicit && observed.peek().is_some_and(|f|
                                self.scenario_values.get(&(file.clone(),loc.clone())).is_some_and(|values|
                                    values.iter().any(|&value| if n.unit == pe_core::Unit::Unknown {
                                        n.value == value
                                    } else {
                                        numbers::converted(value, f.unit, n.unit) == Some(n.value)
                                    })));
                            if scenario {
                                scenario_value_at = Some(text.len() - rhs.len() + n.start);
                            } else if observed.peek().is_none() {
                                out.issue(
                                    crate::Severity::Warning,
                                    Code::UnsupportedValue,
                                    claim,
                                    format!("{file} {loc} 缺少可复算的数值。"),
                                );
                            } else if observed.all(|f| !super::cell_value(f, &n)) {
                                let correction = if let Some(fact) = self.facts.iter().find(|f|
                                    &f.file == file && f.locator == loc
                                        && f.unit == pe_core::Unit::Unknown
                                        && n.unit != pe_core::Unit::Unknown
                                        && numbers::rounded(f.value, &n)) {
                                    format!("{file} {loc} 的原始数值为 {}，回执未确认所列单位。请将原表读数和有依据的单位说明分开。",fact.value)
                                } else {
                                    format!("所列值与 {file} {loc} 已读取的原值不符。")
                                };
                                out.block(Code::EvidenceMismatch,claim,correction);
                            }
                        }
                    }
                }
                out.content_anchors
                    .extend(addresses.iter().map(|loc| format!("cell:{file}#{loc}")));
                true
            });
            if let Some((file, range)) = hit {
                resolved.push(CellCitation {
                    span,
                    file,
                    range,
                    scenario_value_at,
                });
            } else {
                out.block(
                    Code::UnknownCell,
                    &text[span],
                    "请核对工作簿、工作表和坐标，需要唯一且已读取的单元格或范围。",
                );
            }
        }
        resolved
    }
}

// A version shorthand can also be an Excel address. Only disambiguate
// explicit coordinate syntax, never treat this as proof of a cell's value.
pub(super) fn coordinate_context(file: &str, text: &str, marker: regex::Match<'_>) -> bool {
    let raw = marker.as_str().trim_start_matches(['（', '(', ' ']);
    if !is_workbook(file) || raw.parse::<pe_core::CellCoord>().is_err() {
        return false;
    }
    let before = text[..marker.start()].trim_end_matches([' ', '》', '】', ']', '（', '(']);
    if before.ends_with(file) || before.ends_with("版本") {
        return false;
    }
    let after = text[marker.end()..].trim_start();
    let range = after.strip_prefix([':', '：']).is_some_and(|tail| {
        tail.trim_start()
            .split(|c: char| !c.is_ascii_alphanumeric() && c != '$')
            .next()
            .is_some_and(|s| s.parse::<pe_core::CellCoord>().is_ok())
    });
    before.ends_with('!')
        || before.ends_with("单元格")
        || before.ends_with("坐标")
        || after.starts_with("单元格")
        || after.starts_with(['=', '＝'])
        || range
        || crate::patterns::cell_arithmetic()
            .find_iter(text)
            .any(|m| m.start() <= marker.end() - raw.len() && m.end() >= marker.end())
}

fn is_workbook(file: &str) -> bool {
    let s = file.to_ascii_lowercase();
    s.ends_with(".xlsx") || s.ends_with(".xlsm")
}
