use crate::patterns;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

/// Check the rendered block structure. Links, emphasis and soft line wraps
/// inside a paragraph do not create extra deliverables.
pub fn single_paragraph(body: &str) -> bool {
    let mut events = Parser::new_ext(body, Options::ENABLE_TABLES);
    matches!(events.next(), Some(Event::Start(Tag::Paragraph)))
        && events.any(|event| event == Event::End(TagEnd::Paragraph))
        && events.next().is_none()
}

#[derive(Debug, Default)]
pub struct Block {
    pub text: String,
    /// Byte offsets in the rendered text, without URLs inflating the word count.
    pub links: Vec<(usize, String)>,
    pub row: String,
    pub column: String,
    pub heading: String,
}
impl Block {
    pub fn context(&self) -> String {
        format!(
            "{} {} {} {}",
            self.heading, self.row, self.column, self.text
        )
    }
}
#[derive(Debug, Default)]
pub struct Table {
    pub heading: String,
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}
#[derive(Debug, Default)]
pub struct Document {
    pub blocks: Vec<Block>,
    pub tables: Vec<Table>,
    pub urls: Vec<String>,
    pub cells: Vec<String>,
    pub pages: Vec<String>,
    pub visible_chars: usize,
}
pub(crate) fn cells(text: &str) -> impl Iterator<Item = regex::Captures<'_>> {
    patterns::cell_reference().captures_iter(text)
}
// A bare number after a PDF filename or a list separator may be
// financial data. Explicit page markers are handled by the caller.
pub(crate) fn date_or_quantity(text: &str, start: usize, end: usize) -> bool {
    let tail = text[end..].trim_start();
    tail.starts_with(['年', '月', '日'])
        || tail.starts_with("财年")
        || patterns::number_with_unit()
            .captures(&text[start..])
            .is_some_and(|n| {
                if n.name("u").is_some() {
                    return true;
                }
                // In a table the unit often appears only in the heading.
                // Distinguish a comma-grouped figure after a citation from
                // an explicit page list (e.g. p.4,101,102 or 4、101、102).
                let Some(amount) = n.name("n") else {
                    return false;
                };
                let prefix = text[..start].trim_end();
                let after = text[start + amount.end()..].trim_start();
                amount.start() == 0
                    && amount.as_str().contains(',')
                    && !after.starts_with(['页', '頁', '至', '-', '–', '—', '~'])
                    && !after.starts_with(|ch: char| ch.is_ascii_digit())
                    && (prefix.ends_with('，')
                        || (prefix.ends_with(',')
                            && prefix.len() < start
                            && amount.as_str().matches(',').count() > 1)
                        || (prefix.ends_with(',') && amount.as_str().contains('.')))
            })
}

pub(crate) fn pages(text: &str) -> impl Iterator<Item = regex::Captures<'_>> {
    patterns::physical_page().captures_iter(text).filter(|c| {
        let s = &c[0];
        let m = c.get(0).unwrap();
        let before = text[..m.start()].trim_end();
        if let Some(first) = c.name("first") {
            if c.name("suffix").is_none()
                && text[m.start()..first.start()]
                    .trim()
                    .eq_ignore_ascii_case("pdf")
                && date_or_quantity(text, first.start(), m.end())
            {
                return false;
            }
        }
        if before.ends_with("印刷")
            || (c.name("before").is_some()
                && (before.ends_with(['共', '计'])
                    || patterns::issue_number_end().is_match(before)))
            || (c.name("upper").is_some()
                && c.name("suffix").is_none()
                && !s.to_ascii_uppercase().starts_with("PDF")
                && !patterns::page_context().is_match(before))
        {
            return false;
        }
        (!s.starts_with('第') || c.name("suffix").is_some())
            && !(s.starts_with(['P', 'p'])
                && c.get(0).is_some_and(|m| {
                    text[..m.start()]
                        .chars()
                        .next_back()
                        .is_some_and(|p| p.is_ascii_alphanumeric())
                }))
    })
}
/// Page hints for passage selection. Do not use an unbound number as proof
/// that a specific document has been read.
pub fn page_numbers(text: &str) -> impl Iterator<Item = u64> + '_ {
    pages(text).filter_map(|c| {
        c.name("first")
            .or_else(|| c.name("before"))?
            .as_str()
            .parse()
            .ok()
    })
}

pub(crate) fn urls(text: &str) -> impl Iterator<Item = &str> {
    patterns::source_url()
        .find_iter(text)
        .map(|m| m.as_str().trim_end_matches(['.', ',', ';', ':']))
}
fn flush(doc: &mut Document, buf: &mut Block, heading: &str) {
    if !buf.text.trim().is_empty() {
        doc.blocks.push(Block {
            heading: heading.to_owned(),
            ..std::mem::take(buf)
        });
    } else {
        *buf = Block::default();
    }
}
pub fn parse(text: &str) -> Document {
    let mut out = Document::default();
    let mut buf = Block::default();
    let mut heading = String::new();
    let mut table: Option<Table> = None;
    let mut row = Vec::new();
    let mut head = false;
    for event in Parser::new_ext(text, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH) {
        match event {
            Event::Start(Tag::Table(_)) => {
                flush(&mut out, &mut buf, &heading);
                table = Some(Table {
                    heading: heading.clone(),
                    ..Default::default()
                });
            }
            Event::Start(Tag::TableHead) => {
                head = true;
                row.clear();
            }
            Event::Start(Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableCell) => row.push(std::mem::take(&mut buf)),
            Event::End(TagEnd::TableHead) => {
                if let Some(t) = &mut table {
                    t.headers = row.iter().map(|h| h.text.clone()).collect();
                    for mut cell in row.drain(..) {
                        cell.heading.clone_from(&heading);
                        out.blocks.push(cell);
                    }
                }
                head = false;
            }
            Event::End(TagEnd::TableRow) if !head => {
                if let Some(t) = &mut table {
                    let values: Vec<_> = row.iter().map(|c| c.text.clone()).collect();
                    for (i, mut cell) in row.drain(..).enumerate() {
                        if !cell.text.is_empty() {
                            cell.row = values.first().cloned().unwrap_or_default();
                            cell.column = t.headers.get(i).cloned().unwrap_or_default();
                            cell.heading.clone_from(&heading);
                            out.blocks.push(cell);
                        }
                    }
                    t.rows.push(values);
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(t) = table.take() {
                    out.tables.push(t);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                heading = buf.text.clone();
                flush(&mut out, &mut buf, &heading);
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::CodeBlock) if table.is_none() => {
                flush(&mut out, &mut buf, &heading)
            }
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. })
                if dest_url.starts_with("http://") || dest_url.starts_with("https://") =>
            {
                buf.links.push((buf.text.len(), dest_url.to_string()));
                out.urls.push(dest_url.into_string())
            }
            Event::Text(s) | Event::Code(s) | Event::InlineMath(s) | Event::DisplayMath(s) => {
                out.visible_chars += s.chars().filter(|c| !c.is_whitespace()).count();
                buf.text.push_str(&s);
            }
            Event::SoftBreak | Event::HardBreak => buf.text.push('\n'),
            _ => {}
        }
    }
    flush(&mut out, &mut buf, &heading);
    for b in &mut out.blocks {
        for m in patterns::source_url().find_iter(&b.text) {
            let url = m.as_str().trim_end_matches(['.', ',', ';', ':']);
            b.links.push((m.start(), url.to_owned()));
            out.urls.push(url.to_owned());
        }
        out.cells.extend(cells(&b.text).map(|c| c[0].to_owned()));
        out.pages.extend(pages(&b.text).map(|c| c[0].to_owned()));
    }
    out.urls.sort();
    out.urls.dedup();
    out
}
/// Compression tracks verified provenance. Pages and cells are added when resolving citations.
pub(crate) fn anchors(
    doc: &Document,
    known_urls: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeSet<String> {
    doc.urls
        .iter()
        .filter(|url| known_urls.contains(*url))
        .map(|url| format!("url:{url}"))
        .collect()
}
pub fn visible_char_count(text: &str) -> usize {
    parse(text).visible_chars
}
