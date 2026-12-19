use crate::{
    formula,
    layout::{format_style, layout_row, LayoutContext},
    *,
};
use pe_core::{CellCoord, CellRange, CellRef, Decimal};
use quick_xml::{
    events::{BytesStart, Event},
    Reader, XmlVersion,
};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Seek},
};
use zip::ZipArchive;

enum Node<'a> {
    Start(&'a BytesStart<'a>),
    End(&'a str),
    Text(&'a str),
}
fn walk(input: impl BufRead, mut f: impl FnMut(Node<'_>) -> Result<()>) -> Result<()> {
    let mut reader = Reader::from_reader(input);
    let mut buf = Vec::with_capacity(4096);
    loop {
        match reader.read_event_into(&mut buf)? {
            Event::Start(b) => f(Node::Start(&b))?,
            Event::Empty(b) => {
                f(Node::Start(&b))?;
                f(Node::End(b.local_name().as_ref()))?
            }
            Event::End(b) => f(Node::End(b.local_name().as_ref()))?,
            Event::Text(t) => f(Node::Text(&t.xml_content(XmlVersion::Implicit1_0)))?,
            Event::CData(t) => f(Node::Text(&t.xml_content(XmlVersion::Implicit1_0)))?,
            Event::GeneralRef(t) => {
                if let Some(c) = t.resolve_char_ref()? {
                    f(Node::Text(c.encode_utf8(&mut [0; 4])))?
                } else {
                    let s = match t.as_ref() {
                        "lt" => "<",
                        "gt" => ">",
                        "amp" => "&",
                        "quot" => "\"",
                        "apos" => "'",
                        _ => return Err(Error::Invalid("unknown XML entity".into())),
                    };
                    f(Node::Text(s))?
                }
            }
            Event::Eof => break,
            _ => {}
        }
        buf.clear()
    }
    Ok(())
}
fn attr(b: &BytesStart<'_>, key: &str) -> Result<Option<String>> {
    for a in b.attributes().with_checks(false) {
        let a = a.map_err(|e| Error::Invalid(e.to_string()))?;
        if a.key.as_ref() == key {
            return Ok(Some(
                a.normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|e| Error::Invalid(e.to_string()))?
                    .into_owned(),
            ));
        }
    }
    Ok(None)
}
fn required(b: &BytesStart<'_>, key: &str) -> Result<String> {
    attr(b, key)?.ok_or_else(|| Error::Invalid(format!("missing XML attribute {}", key)))
}
fn number<T: std::str::FromStr>(s: &str) -> Result<T> {
    s.parse()
        .map_err(|_| Error::Invalid(format!("invalid integer {s}")))
}
fn member<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    name: &str,
    cb: impl FnMut(Node<'_>) -> Result<()>,
) -> Result<()> {
    walk(BufReader::with_capacity(65536, zip.by_name(name)?), cb)
}
fn path_target(base: &str, target: &str) -> Result<String> {
    let mut bits = if target.starts_with('/') {
        vec![]
    } else {
        base.split('/').filter(|s| !s.is_empty()).collect()
    };
    for x in target.split('/') {
        match x {
            "" | "." => {}
            ".." => {
                bits.pop()
                    .ok_or_else(|| Error::Invalid("relationship outside package".into()))?;
            }
            x => bits.push(x),
        }
    }
    Ok(bits.join("/"))
}
pub(crate) fn load(input: impl Read + Seek) -> Result<Workbook> {
    let mut zip = ZipArchive::new(input)?;
    let names: HashSet<String> = zip
        .file_names()
        .map(|s| s.map(|name| name.into_owned()))
        .collect::<std::result::Result<_, _>>()?;
    let mut rels = HashMap::new();
    let (mut strings_path, mut styles_path) = (
        "xl/sharedStrings.xml".to_owned(),
        "xl/styles.xml".to_owned(),
    );
    member(&mut zip, "xl/_rels/workbook.xml.rels", |event| {
        if let Node::Start(b) = event {
            if b.local_name().as_ref() == "Relationship"
                && attr(b, "TargetMode")?.as_deref() != Some("External")
            {
                let target = path_target("xl", &required(b, "Target")?)?;
                let ty = required(b, "Type")?;
                if ty.ends_with("/styles") {
                    styles_path = target.clone()
                }
                if ty.ends_with("/sharedStrings") {
                    strings_path = target.clone()
                }
                rels.insert(required(b, "Id")?, (ty, target));
            }
        }
        Ok(())
    })?;
    let mut order = vec![];
    let mut iteration_limit = 0;
    member(&mut zip, "xl/workbook.xml", |event| {
        if let Node::Start(b) = event {
            if b.local_name().as_ref() == "calcPr"
                && matches!(attr(b, "iterate")?.as_deref(), Some("1" | "true"))
            {
                iteration_limit = attr(b, "iterateCount")?
                    .map_or(100, |s| s.parse::<usize>().unwrap_or(0))
                    .min(1000);
            }
            if b.local_name().as_ref() == "sheet" {
                let id = b
                    .attributes()
                    .filter_map(std::result::Result::ok)
                    .find(|a| a.key.local_name().as_ref() == "id")
                    .ok_or_else(|| Error::Invalid("sheet without relationship".into()))?;
                let id = id
                    .normalized_value(XmlVersion::Implicit1_0)
                    .map_err(|e| Error::Invalid(e.to_string()))?;
                let (ty, target) = rels
                    .get(id.as_ref())
                    .ok_or_else(|| Error::Invalid(format!("missing sheet relationship {id}")))?;
                if ty.ends_with("/worksheet") {
                    order.push((required(b, "name")?, target.clone()))
                }
            }
        }
        Ok(())
    })?;
    let mut shared = vec![];
    if names.contains(&strings_path) {
        let (mut si, mut t, mut phon) = (false, false, false);
        let mut value = String::new();
        member(&mut zip, &strings_path, |ev| {
            match ev {
                Node::Start(b) => match b.local_name().as_ref() {
                    "si" => {
                        si = true;
                        value.clear()
                    }
                    "rPh" => phon = true,
                    "t" => t = true,
                    _ => {}
                },
                Node::End("si") => {
                    si = false;
                    shared.push(std::mem::take(&mut value))
                }
                Node::End("rPh") => phon = false,
                Node::End("t") => t = false,
                Node::Text(s) if si && t && !phon => value.push_str(s),
                _ => {}
            }
            Ok(())
        })?
    }
    let mut wb = Workbook {
        iteration_limit,
        sheet_order: order.iter().map(|(name, _)| name.clone()).collect(),
        ..Workbook::default()
    };
    if names.contains(&styles_path) {
        let mut custom = HashMap::new();
        let mut xfs = false;
        let mut current = None;
        member(&mut zip, &styles_path, |ev| {
            match ev {
                Node::Start(b) => match b.local_name().as_ref() {
                    "numFmt" => {
                        custom.insert(
                            number::<u32>(&required(b, "numFmtId")?)?,
                            required(b, "formatCode")?,
                        );
                    }
                    "cellXfs" => xfs = true,
                    "xf" if xfs => {
                        current = Some((
                            number(&attr(b, "numFmtId")?.unwrap_or_else(|| "0".into()))?,
                            0u32,
                        ))
                    }
                    "alignment" if current.is_some() => {
                        if let Some(i) = attr(b, "indent")? {
                            current.as_mut().unwrap().1 = number(&i)?
                        }
                    }
                    _ => {}
                },
                Node::End("cellXfs") => xfs = false,
                Node::End("xf") if xfs => {
                    if let Some((id, indent)) = current.take() {
                        wb.styles.push(format_style(
                            id,
                            custom.get(&id).map(String::as_str),
                            indent,
                        ))
                    }
                }
                _ => {}
            }
            Ok(())
        })?;
    }
    for (name, path) in order {
        let sh = sheet(&mut zip, &path, &name, &shared, &mut wb)?;
        wb.sheet_parts.insert(name.clone(), path);
        wb.sheets.insert(name, sh);
    }
    let mut charts: Vec<_> = names
        .iter()
        .filter(|p| {
            p.starts_with("xl/charts/chart") && p.ends_with(".xml") && !p.contains("/_rels")
        })
        .collect();
    charts.sort();
    for path in charts {
        wb.charts.push(chart(&mut zip, path)?)
    }
    wb.seal();
    Ok(wb)
}
#[derive(Default)]
struct OpenCell {
    coord: Option<CellCoord>,
    style: usize,
    kind: String,
    raw: String,
    formula: String,
    has_f: bool,
    shared: Option<u32>,
}
fn cached(kind: &str, raw: String, strings: &[String]) -> Result<Value> {
    Ok(match kind {
        "inlineStr" | "str" | "d" => Value::Text(raw),
        "s" => Value::Text(
            strings
                .get(number::<usize>(&raw)?)
                .ok_or_else(|| Error::Invalid("shared string index out of bounds".into()))?
                .clone(),
        ),
        "b" => match raw.as_str() {
            "1" | "true" => Value::Bool(true),
            "0" | "false" => Value::Bool(false),
            _ => return Err(Error::Invalid("invalid boolean cell".into())),
        },
        "e" => Value::Error(raw),
        "" | "n" if raw.is_empty() => Value::Blank,
        "" | "n" => Value::Number(
            raw.parse::<Decimal>()
                .or_else(|_| Decimal::from_scientific(&raw))
                .map_err(|e| Error::Invalid(e.to_string()))?,
        ),
        _ => return Err(Error::Invalid(format!("unknown cell type {kind}"))),
    })
}
fn shifted(master: &Formula, origin: CellCoord, target: CellCoord) -> Formula {
    let ast = master.ast.clone().and_then(|mut x| {
        x.translate(
            i64::from(target.row) - i64::from(origin.row),
            i64::from(target.col) - i64::from(origin.col),
        )?;
        Ok(x)
    });
    Formula {
        text: ast
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_else(|_| master.text.clone()),
        ast,
    }
}
fn sheet<R: Read + Seek>(
    zip: &mut ZipArchive<R>,
    path: &str,
    name: &str,
    strings: &[String],
    wb: &mut Workbook,
) -> Result<Sheet> {
    let mut sh = Sheet::default();
    let mut ctx = LayoutContext::default();
    let mut open = OpenCell::default();
    let mut row = 0;
    let mut col = 0;
    let mut channel = 0;
    let mut phon = false;
    let mut outline = 0;
    let mut cols = Vec::new();
    let mut masters: HashMap<u32, (CellCoord, Formula)> = HashMap::new();
    let mut pending = Vec::new();
    member(zip, path, |event| {
        match event {
            Node::Start(b) => match b.local_name().as_ref() {
                "row" => {
                    row = attr(b, "r")?
                        .map(|s| number(&s))
                        .transpose()?
                        .unwrap_or(row + 1);
                    col = 0;
                    outline = attr(b, "outlineLevel")?
                        .map(|s| number(&s))
                        .transpose()?
                        .unwrap_or(0);
                    cols.clear()
                }
                "c" => {
                    open = OpenCell::default();
                    for a in b.attributes().with_checks(false) {
                        let a = a.map_err(|e| Error::Invalid(e.to_string()))?;
                        let v = a.value.as_ref();
                        match a.key.as_ref() {
                            "r" => {
                                open.coord =
                                    Some(v.parse().map_err(|e: &str| Error::Invalid(e.into()))?)
                            }
                            "s" => open.style = number(v)?,
                            "t" => open.kind = v.into(),
                            _ => {}
                        }
                    }
                    if open.coord.is_none() {
                        open.coord = Some(
                            CellCoord::new(row, col + 1).map_err(|e| Error::Invalid(e.into()))?,
                        )
                    }
                    col = open.coord.unwrap().col
                }
                "v" => channel = 1,
                "f" => {
                    channel = 2;
                    open.has_f = true;
                    if attr(b, "t")?.as_deref() == Some("shared") {
                        open.shared = Some(number(&required(b, "si")?)?)
                    }
                }
                "t" if open.kind == "inlineStr" => channel = 1,
                "rPh" => phon = true,
                "mergeCell" => {
                    let r = required(b, "ref")?;
                    let full = format!("{}!{}", pe_core::format_sheet(name), r);
                    sh.merges.push(
                        full.parse::<CellRange>()
                            .map_err(|e| Error::Invalid(e.into()))?,
                    )
                }
                _ => {}
            },
            Node::Text(t) if open.coord.is_some() && !phon => match channel {
                1 => open.raw.push_str(t),
                2 => open.formula.push_str(t),
                _ => {}
            },
            Node::End("v" | "f" | "t") => channel = 0,
            Node::End("rPh") => phon = false,
            Node::End("c") => {
                let coord = open
                    .coord
                    .take()
                    .ok_or_else(|| Error::Invalid("unaddressed cell".into()))?;
                if open.raw.is_empty()
                    && !open.has_f
                    && !matches!(open.kind.as_str(), "str" | "inlineStr")
                {
                    return Ok(());
                }
                let value = cached(&open.kind, std::mem::take(&mut open.raw), strings)?;
                let f = if open.has_f {
                    if let Some(id) = open.shared.filter(|_| open.formula.is_empty()) {
                        if let Some((origin, master)) = masters.get(&id) {
                            Some(shifted(master, *origin, coord))
                        } else {
                            pending.push((coord, id));
                            None
                        }
                    } else {
                        let text = std::mem::take(&mut open.formula);
                        let f = Formula {
                            ast: formula::parse(&text),
                            text,
                        };
                        if let Some(id) = open.shared {
                            masters.insert(id, (coord, f.clone()));
                        }
                        Some(f)
                    }
                } else {
                    None
                };
                if let Some(f) = &f {
                    wb.register(
                        CellRef {
                            sheet: name.into(),
                            coord,
                        },
                        f,
                    )
                }
                sh.cells.insert(
                    coord,
                    Cell {
                        value,
                        style: open.style,
                        formula: f,
                    },
                );
                cols.push(coord);
            }
            Node::End("row") => layout_row(&mut sh, &wb.styles, &mut ctx, row, &cols, outline),
            _ => {}
        }
        Ok(())
    })?;
    for (coord, id) in pending {
        let f = masters
            .get(&id)
            .map(|(o, f)| shifted(f, *o, coord))
            .unwrap_or_else(|| Formula {
                text: format!("shared formula {id}"),
                ast: Err("missing shared formula master".into()),
            });
        wb.register(
            CellRef {
                sheet: name.into(),
                coord,
            },
            &f,
        );
        sh.cells.get_mut(&coord).unwrap().formula = Some(f)
    }
    for m in &sh.merges {
        if m.start.col == 1 && m.end.row > m.start.row {
            if let Some(l) = sh.rows.get(&m.start.row).cloned() {
                for r in m.start.row + 1..=m.end.row {
                    sh.rows.entry(r).or_insert_with(|| l.clone());
                }
            }
        }
    }
    Ok(sh)
}
fn chart<R: Read + Seek>(zip: &mut ZipArchive<R>, path: &str) -> Result<Chart> {
    let mut out = Chart {
        part: path.into(),
        ..Chart::default()
    };
    let mut stack: Vec<String> = vec![];
    let mut series: Option<ChartSeries> = None;
    let mut point = 0;
    member(zip, path, |ev| {
        match ev {
            Node::Start(b) => {
                let tag = b.local_name().as_ref().to_owned();
                if tag == "ser" {
                    series = Some(ChartSeries::default())
                }
                if tag == "pt" {
                    point = number(&required(b, "idx")?)?
                }
                stack.push(tag)
            }
            Node::Text(t) => {
                let has = |s: &str| stack.iter().any(|x| x == s);
                let end = stack.last().map(String::as_str);
                if let Some(s) = &mut series {
                    let x = has("cat") || has("xVal");
                    let y = has("val") || has("yVal");
                    match end {
                        Some("f") if x => s.x_range.push_str(t),
                        Some("f") if y => s.y_range.push_str(t),
                        Some("v" | "t") if has("tx") => s.title.push_str(t),
                        Some("v") if x && has("pt") => {
                            s.x_samples.entry(point).or_default().push_str(t)
                        }
                        Some("v") if y && has("pt") => {
                            s.y_samples.entry(point).or_default().push_str(t)
                        }
                        _ => {}
                    }
                } else if has("title") && matches!(end, Some("t" | "v")) {
                    out.title.push_str(t)
                }
            }
            Node::End(tag) => {
                if tag == "ser" {
                    if let Some(s) = series.take() {
                        out.series.push(s)
                    }
                }
                stack.pop();
            }
        }
        Ok(())
    })?;
    Ok(out)
}
