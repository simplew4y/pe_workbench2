use crate::{
    formula::{Expr, Op},
    Error, Result, Value, Workbook,
};
use pe_core::{CellCoord, CellRef, Decimal};
use quick_xml::{
    events::{BytesStart, Event},
    Reader, Writer,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{Read, Write},
    path::Path,
};
use zip::{ZipArchive, ZipWriter};

fn invalid(msg: impl Into<String>) -> Error {
    Error::Invalid(msg.into())
}

// A successful recalculation can still produce a broken balance sheet.
// Compare the book's own check rows against a recomputed baseline, never its cache.
fn verify_check(
    wb: &Workbook,
    r: &CellRef,
    before: Option<&Value>,
    after: Option<&Value>,
) -> Result<()> {
    let Some(sh) = wb.sheets.get(&r.sheet) else {
        return Err(invalid(format!("缺少工作表 {r}")));
    };
    if !sh
        .rows
        .get(&r.coord.row)
        .is_some_and(|row| row.balance_check)
    {
        return Ok(());
    }
    let c = sh
        .cells
        .get(&r.coord)
        .ok_or_else(|| invalid(format!("缺少校验格 {r}")))?;
    let Some(formula) = &c.formula else {
        return Ok(());
    };
    let passed = match after {
        Some(Value::Bool(ok)) => *ok || matches!(before, Some(Value::Bool(false))),
        Some(Value::Number(n))
            if matches!(formula.ast, Ok(Expr::Binary(Op::Sub | Op::Add, _, _))) =>
        {
            let tolerance = wb
                .styles
                .get(c.style)
                .and_then(|s| s.percent_places.map(|p| p.max(2) + 2).or(s.decimal_places))
                .map_or(Decimal::new(1, 8), |p| Decimal::new(5, p.clamp(2, 27) + 1));
            n.abs() <= tolerance
                || before
                    .and_then(Value::decimal)
                    .is_some_and(|old| n.abs() <= old.abs())
        }
        _ => false,
    };
    if !passed {
        return Err(invalid(format!(
            "勾稽校验未通过 {r}（{} → {}）",
            before.map(Value::text).unwrap_or_default(),
            after.map(Value::text).unwrap_or_default()
        )));
    }
    Ok(())
}

/// Only existing numeric inputs may be edited. Recalculate every formula both in
/// memory and after reopening the new archive before allowing publication.
pub fn write_verified_inputs(
    source: &Path,
    destination: &Path,
    edits: &BTreeMap<CellRef, Decimal>,
    outputs: &[CellRef],
) -> Result<BTreeMap<CellRef, Decimal>> {
    let values = edits
        .iter()
        .map(|(r, n)| (r.clone(), Value::Number(*n)))
        .collect();
    write_values(source, destination, &values, outputs, true)?
        .into_iter()
        .map(|(r, v)| {
            if let Value::Number(n) = v {
                Ok((r, n))
            } else {
                Err(invalid("非数值校验输出"))
            }
        })
        .collect()
}

/// Only literal, bounded strings. Never reinterpret a user's grant as a
/// formula, expression, external reference or numeric coercion.
pub fn valid_input_text(s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && s.chars().count() <= 128
        && !s.chars().any(char::is_control)
        && !s.starts_with(['=', '+', '-', '@'])
}

/// Approved literal inputs must survive a full recalculation and round trip.
/// Keep the numeric-only tracking workflow separate.
pub fn write_verified_copy(
    source: &Path,
    destination: &Path,
    edits: &BTreeMap<CellRef, Value>,
) -> Result<BTreeMap<CellRef, Value>> {
    let outputs: Vec<_> = edits.keys().cloned().collect();
    write_values(source, destination, edits, &outputs, false)
}

fn write_values(
    source: &Path,
    destination: &Path,
    edits: &BTreeMap<CellRef, Value>,
    outputs: &[CellRef],
    numeric_only: bool,
) -> Result<BTreeMap<CellRef, Value>> {
    if edits.is_empty() || outputs.is_empty() {
        return Err(invalid("需要输入与校验输出"));
    }
    let mut wb = Workbook::open(source)?;
    let mut targets: BTreeSet<_> = outputs.iter().cloned().collect();
    for (sheet, sh) in &wb.sheets {
        for (coord, c) in &sh.cells {
            if c.formula.is_some() {
                targets.insert(CellRef {
                    sheet: sheet.clone(),
                    coord: *coord,
                });
            }
        }
    }
    let targets: Vec<_> = targets.into_iter().collect();
    let before = wb.calculate(&targets);
    let prior: BTreeSet<_> = before
        .targets
        .iter()
        .filter(|r| !r.reliable)
        .map(|r| &r.cell)
        .collect();
    let mut pending: Vec<_> = edits.keys().cloned().collect();
    let mut affected = BTreeSet::new();
    while let Some(cell) = pending.pop() {
        if affected.insert(cell.clone()) {
            pending.extend(wb.downstream.get(&cell).into_iter().flatten().cloned());
        }
    }
    let mut patches: BTreeMap<String, BTreeMap<CellCoord, Value>> = BTreeMap::new();
    for (r, value) in edits {
        let c = wb
            .sheets
            .get_mut(&r.sheet)
            .and_then(|s| s.cells.get_mut(&r.coord))
            .ok_or_else(|| invalid(format!("输入不存在 {r}")))?;
        let compatible = match (&c.value, value) {
            (Value::Number(_) | Value::Blank, Value::Number(_)) => true,
            (Value::Bool(_), Value::Bool(_)) => !numeric_only,
            (Value::Text(_), Value::Text(s)) => !numeric_only && valid_input_text(s),
            _ => false,
        };
        if c.formula.is_some() || !compatible {
            return Err(invalid(format!("不可写入 {r}")));
        }
        c.value = value.clone();
        patches
            .entry(wb.sheet_parts[&r.sheet].clone())
            .or_default()
            .insert(r.coord, c.value.clone());
    }
    let calculated = wb.calculate(&targets);
    let mut expected = BTreeMap::new();
    for (old, row) in before.targets.iter().zip(&calculated.targets) {
        let r = &row.cell;
        if !row.reliable && (affected.contains(r) || !prior.contains(r)) {
            return Err(invalid(format!("重算失败 {r}")));
        }
        verify_check(&wb, r, old.after_value.as_ref(), row.after_value.as_ref())?;
        if outputs.contains(r) {
            let Some(n) = row
                .after_value
                .as_ref()
                .filter(|v| !numeric_only || matches!(v, Value::Number(_)))
            else {
                return Err(invalid(format!("校验输出不可读 {r}")));
            };
            expected.insert(r.clone(), n.clone());
        }
        if affected.contains(r) {
            if let Some(v) = &row.after_value {
                patches
                    .entry(wb.sheet_parts[&r.sheet].clone())
                    .or_default()
                    .insert(r.coord, v.clone());
            }
        }
    }
    let mut zip = ZipArchive::new(File::open(source)?)?;
    let mut out = ZipWriter::new(File::create(destination)?);
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let name = entry.name()?.into_owned();
        if let Some(cells) = patches.remove(&name) {
            let opts = entry.options();
            let mut xml = Vec::new();
            entry.read_to_end(&mut xml)?;
            out.start_file(&name, opts)?;
            let literals = edits
                .iter()
                .filter_map(|(r, v)| {
                    (wb.sheet_parts[&r.sheet] == name && matches!(v, Value::Text(_)))
                        .then_some(r.coord)
                })
                .collect();
            out.write_all(&patch_sheet(&xml, cells, &literals)?)?;
        } else {
            out.raw_copy_file(entry)?;
        }
    }
    out.finish()?.sync_all()?;
    if !patches.is_empty() {
        return Err(invalid("工作表部件缺失"));
    }
    let reopened = Workbook::open(destination)?;
    let actual = reopened.calculate(&targets);
    if actual
        .targets
        .iter()
        .zip(&calculated.targets)
        .any(|(a, b)| {
            a.cell != b.cell || a.after_value != b.after_value || a.reliable != b.reliable
        })
        || edits
            .iter()
            .any(|(r, n)| reopened.cell(r).map(|c| &c.value) != Some(n))
        || calculated.targets.iter().any(|v| {
            affected.contains(&v.cell)
                && reopened.cell(&v.cell).map(|c| &c.value) != v.after_value.as_ref()
        })
    {
        return Err(invalid("重新打开后单元格或校验输出不一致"));
    }
    Ok(expected)
}

fn patch_sheet(
    xml: &[u8],
    mut edits: BTreeMap<CellCoord, Value>,
    literals: &BTreeSet<CellCoord>,
) -> Result<Vec<u8>> {
    let mut reader = Reader::from_reader(xml);
    let mut out = Vec::new();
    let mut copied = 0;
    loop {
        let from = reader.buffer_position() as usize;
        let event = reader.read_event()?;
        let empty = matches!(event, Event::Empty(_));
        let tag = match event {
            Event::Start(t) | Event::Empty(t) if t.local_name().as_ref() == "c" => t,
            Event::Eof => break,
            _ => continue,
        };
        let attr = tag
            .try_get_attribute("r")
            .map_err(|e| invalid(e.to_string()))?;
        let Some(coord) = attr.and_then(|a| a.value.parse::<CellCoord>().ok()) else {
            continue;
        };
        let Some(value) = edits.remove(&coord) else {
            continue;
        };
        let (kind, raw) = match value {
            Value::Number(n) => ("n", n.normalize().to_string()),
            Value::Bool(v) => ("b", if v { "1" } else { "0" }.into()),
            Value::Text(s) => (
                if literals.contains(&coord) {
                    "inlineStr"
                } else {
                    "str"
                },
                quick_xml::escape::escape(&s).into_owned(),
            ),
            _ => return Err(invalid("不支持的缓存类型")),
        };
        out.extend_from_slice(&xml[copied..from]);
        let qname = tag.name();
        let cell_name = qname.as_ref();
        let prefix = cell_name.strip_suffix('c').unwrap_or("");
        let mut start = BytesStart::new(cell_name);
        for attr in tag.attributes() {
            let a = attr.map_err(|e| invalid(e.to_string()))?;
            if a.key.as_ref() != "t" {
                start.push_attribute(a);
            }
        }
        if kind != "n" {
            start.push_attribute(("t", kind));
        }
        Writer::new(&mut out).write_event(Event::Start(start))?;
        let val = if kind == "inlineStr" {
            format!("<{prefix}is><{prefix}t>{raw}</{prefix}t></{prefix}is>")
        } else {
            format!("<{prefix}v>{raw}</{prefix}v>")
        };
        if !empty {
            let mut last = reader.buffer_position() as usize;
            let mut depth = 0;
            let mut replaced = false;
            loop {
                let begin = reader.buffer_position() as usize;
                let e = reader.read_event()?;
                match e {
                    Event::Start(t) | Event::Empty(t)
                        if depth == 0 && matches!(t.local_name().as_ref(), "v" | "is") =>
                    {
                        out.extend_from_slice(&xml[last..begin]);
                        out.extend_from_slice(val.as_bytes());
                        if !xml[begin..reader.buffer_position() as usize].ends_with(b"/>") {
                            reader.read_to_end(t.name())?;
                        }
                        last = reader.buffer_position() as usize;
                        replaced = true;
                    }
                    Event::Start(t) | Event::Empty(t)
                        if depth == 0 && t.local_name().as_ref() == "extLst" && !replaced =>
                    {
                        out.extend_from_slice(&xml[last..begin]);
                        out.extend_from_slice(val.as_bytes());
                        last = begin;
                        replaced = true;
                        if !xml[begin..reader.buffer_position() as usize].ends_with(b"/>") {
                            depth += 1;
                        }
                    }
                    Event::Start(_) => depth += 1,
                    Event::End(_) if depth == 0 => {
                        out.extend_from_slice(&xml[last..begin]);
                        if !replaced {
                            out.extend_from_slice(val.as_bytes());
                        }
                        break;
                    }
                    Event::End(_) => depth -= 1,
                    Event::Eof => return Err(invalid("单元格未闭合")),
                    _ => {}
                }
            }
        } else {
            out.extend_from_slice(val.as_bytes());
        }
        write!(out, "</{cell_name}>")?;
        copied = reader.buffer_position() as usize;
    }
    if !edits.is_empty() {
        return Err(invalid("缺少待写入的单元格"));
    }
    out.extend_from_slice(&xml[copied..]);
    Ok(out)
}
