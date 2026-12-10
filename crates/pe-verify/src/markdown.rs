use crate::patterns;
use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

#[derive(Debug, Default)]
pub struct Block {
    pub text: String,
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
pub(crate) fn pages(text: &str) -> impl Iterator<Item = regex::Captures<'_>> {
    patterns::physical_page().captures_iter(text).filter(|c| {
        let s = &c[0];
        let m = c.get(0).unwrap();
        let before = text[..m.start()].trim_end();
        if before.ends_with("印刷")
            || (c.name("before").is_some() && before.ends_with(['共', '计']))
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
pub(crate) fn urls(text: &str) -> impl Iterator<Item = &str> {
    patterns::source_url()
        .find_iter(text)
        .map(|m| m.as_str().trim_end_matches(['.', ',', ';', ':']))
}
fn flush(doc: &mut Document, buf: &mut String, heading: &str) {
    if !buf.trim().is_empty() {
        doc.blocks.push(Block {
            text: std::mem::take(buf),
            heading: heading.to_owned(),
            ..Default::default()
        });
    } else {
        buf.clear();
    }
}
pub fn parse(text: &str) -> Document {
    let mut out = Document::default();
    let mut buf = String::new();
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
                    for h in &row {
                        out.blocks.push(Block {
                            text: h.clone(),
                            heading: heading.clone(),
                            ..Default::default()
                        });
                    }
                    t.headers = std::mem::take(&mut row);
                }
                head = false;
            }
            Event::End(TagEnd::TableRow) if !head => {
                if let Some(t) = &mut table {
                    t.rows.push(std::mem::take(&mut row));
                }
            }
            Event::End(TagEnd::Table) => {
                if let Some(t) = table.take() {
                    for r in &t.rows {
                        for (i, s) in r.iter().enumerate() {
                            if !s.is_empty() {
                                out.blocks.push(Block {
                                    text: s.clone(),
                                    row: r.first().cloned().unwrap_or_default(),
                                    column: t.headers.get(i).cloned().unwrap_or_default(),
                                    heading: heading.clone(),
                                });
                            }
                        }
                    }
                    out.tables.push(t);
                }
            }
            Event::End(TagEnd::Heading(_)) => {
                heading = buf.clone();
                flush(&mut out, &mut buf, &heading);
            }
            Event::End(TagEnd::Paragraph | TagEnd::Item | TagEnd::CodeBlock) if table.is_none() => {
                flush(&mut out, &mut buf, &heading)
            }
            Event::Start(Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. })
                if dest_url.starts_with("http://") || dest_url.starts_with("https://") =>
            {
                out.urls.push(dest_url.into_string())
            }
            Event::Text(s) | Event::Code(s) | Event::InlineMath(s) | Event::DisplayMath(s) => {
                out.visible_chars += s.chars().filter(|c| !c.is_whitespace()).count();
                buf.push_str(&s);
            }
            Event::SoftBreak | Event::HardBreak => buf.push('\n'),
            _ => {}
        }
    }
    flush(&mut out, &mut buf, &heading);
    for b in &out.blocks {
        out.urls.extend(urls(&b.text).map(str::to_owned));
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
