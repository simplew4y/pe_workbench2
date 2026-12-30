//! Text locators refer to physical lines read from one material version.
//! They are navigation aids; the text still has to support the claim.
use super::{statement_range, Ledger};
use crate::{markdown::Block, patterns, Code, Receipt, VerifyReport};

impl Ledger {
    pub(super) fn record_text(&mut self, file: &str, receipt: &Receipt) {
        if receipt.args["file"] != file {
            return;
        }
        let start = receipt.args["start"].as_u64().unwrap_or(1).max(1);
        let count = receipt.args["count"].as_u64().unwrap_or(60).clamp(1, 160);
        let mut next_line = None;
        let mut shares = None;
        for row in receipt.result["lines"].as_array().into_iter().flatten() {
            let (Some(n), Some(text)) = (row["line"].as_u64(), row["text"].as_str()) else {
                continue;
            };
            if n >= start && n - start < count {
                self.text_lines.entry(file.into()).or_default().insert(n);
                if next_line != Some(n) {
                    shares = None;
                }
                shares = self.read_document(file, &format!("L{n}"), text, shares, 0);
                next_line = n.checked_add(1);
            }
        }
    }

    pub(crate) fn line_references(
        &self,
        block: &Block,
        out: &mut VerifyReport,
    ) -> Vec<(std::ops::Range<usize>, String, std::ops::Range<u64>)> {
        let mut locators = Vec::new();
        if self.text_lines.is_empty() || !block.column.is_empty() {
            return locators;
        }
        let text = &block.text;
        for c in patterns::line_reference().captures_iter(text) {
            let span = c.get(0).unwrap();
            let before = &text[..span.start()];
            let after = &text[span.end()..];
            let location = statement_range(text, span.start());
            if block.links.iter().any(|(at, _)| location.contains(at)) {
                continue;
            }
            let clause = &text[location];
            // Names of other documents and spreadsheet addresses cannot
            // borrow the sole text file's line numbers.
            if patterns::material_name().is_match(clause) {
                continue;
            }
            let names: Vec<_> = patterns::text_filename()
                .find_iter(clause)
                .map(|m| m.as_str())
                .collect();
            let titles: Vec<_> = clause
                .split('《')
                .skip(1)
                .filter_map(|s| s.split_once('》').map(|(title, _)| title.trim()))
                .collect();
            let mut candidates = self.text_lines.iter().filter(|(name, _)| {
                let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
                if titles.iter().any(|&t| t != name.as_str() && t != stem) {
                    return false;
                }
                if names.is_empty() && titles.is_empty() {
                    return self.materials.len() == 1;
                }
                names.iter().all(|label| {
                    label.strip_suffix(name.as_str()).is_some_and(|prefix| {
                        matches!(
                            prefix,
                            "" | "见" | "原件" | "附件" | "详见" | "来源" | "参照" | "依据"
                        )
                    })
                })
            });
            let (Some((file, read)), None) = (candidates.next(), candidates.next()) else {
                continue;
            };
            let start = c
                .get(1)
                .or_else(|| c.get(3))
                .unwrap()
                .as_str()
                .parse::<u64>()
                .unwrap();
            let last = c.get(2).or_else(|| c.get(4));
            if c.get(1).is_some() {
                // A cell address, identifier or product level is not a text citation.
                if before.ends_with(|ch: char| ch.is_ascii_alphanumeric() || "!$_/#".contains(ch))
                    || after
                        .starts_with(|ch: char| ch.is_ascii_alphanumeric() || "_+/".contains(ch))
                    || names.is_empty()
                        && titles.is_empty()
                        && (after.starts_with(char::is_alphabetic)
                            || last.is_none()
                                && !before.trim_end().ends_with([
                                    '（', '(', '[', '【', '见', '据', '引', '，', '、', '：', ':',
                                ]))
                {
                    continue;
                }
            }
            let end = last.map_or(start, |m| m.as_str().parse::<u64>().unwrap());
            locators.push((span.range(), file.clone(), start..end + 1));
            let loc = if start == end {
                format!("L{start}")
            } else {
                format!("L{start}–{end}")
            };
            if start <= end && end - start < 160 {
                if (start..=end).all(|n| read.contains(&n)) {
                    out.content_anchors.insert(format!("line:{file}#{loc}"));
                    continue;
                }
                out.missing_lines
                    .insert((file.clone(), start, end - start + 1));
            }
            out.block(
                Code::UnreadLine,
                span.as_str(),
                format!("未完整读取 {file} 的 {loc}。请核对原文行号和引用内容。"),
            );
        }
        locators
    }
}
