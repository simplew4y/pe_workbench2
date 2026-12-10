//! Deterministic benchmark workbook. No spreadsheet process or external generator.
use crate::{Decimal, Result};
use std::{
    fmt::Write as _,
    io::{Seek, Write},
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};
const MAIN: &str = "http://schemas.openxmlformats.org/spreadsheetml/2006/main";
const REL: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships";
const PKG: &str = "http://schemas.openxmlformats.org/package/2006/relationships";
fn part<W: Write + Seek>(zip: &mut ZipWriter<W>, name: &str, xml: &str) -> Result<()> {
    let opts = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .last_modified_time(zip::DateTime::default());
    zip.start_file(name, opts)?;
    zip.write_all(xml.as_bytes())?;
    Ok(())
}
pub fn generate_large(output: impl Write + Seek) -> Result<()> {
    let mut zip = ZipWriter::new(output);
    let mut types = String::from(
        r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/>"#,
    );
    let mut book = format!(r#"<workbook xmlns="{MAIN}" xmlns:r="{REL}"><sheets>"#);
    let mut rels = format!(r#"<Relationships xmlns="{PKG}">"#);
    let mut previous = vec![Decimal::ZERO; 501];
    let rate = Decimal::new(1, 1);
    let one = Decimal::ONE;
    let discount = one + rate;
    for s in 1..=10 {
        write!(book, r#"<sheet name="S{s}" sheetId="{s}" r:id="r{s}"/>"#).unwrap();
        write!(
            rels,
            r#"<Relationship Id="r{s}" Type="{REL}/worksheet" Target="worksheets/sheet{s}.xml"/>"#
        )
        .unwrap();
        write!(types,r#"<Override PartName="/xl/worksheets/sheet{s}.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml"/>"#).unwrap();
        let mut xml = format!(r#"<worksheet xmlns="{MAIN}"><sheetData>"#);
        for (k, prev) in previous.iter_mut().enumerate().skip(1) {
            write!(xml, "<row r=\"{k}\">").unwrap();
            if k == 1 {
                for (col, text) in ('A'..='J').zip([
                    "指标",
                    "2024年",
                    "2025年",
                    "折现率",
                    "序列",
                    "合计",
                    "情景",
                    "条件合计",
                    "查找",
                    "估值",
                ]) {
                    write!(
                        xml,
                        r#"<c r="{col}1" t="inlineStr"><is><t>{text}</t></is></c>"#
                    )
                    .unwrap()
                }
            } else {
                write!(
                    xml,
                    r#"<c r="A{k}" t="inlineStr"><is><t>收入（万元）</t></is></c>"#
                )
                .unwrap();
                let b = Decimal::from(k + s * 100);
                let c = b + Decimal::from(20);
                for (col, n) in [('B', b), ('C', c), ('D', rate), ('E', Decimal::from(k))] {
                    write!(xml, r#"<c r="{col}{k}"><v>{n}</v></c>"#).unwrap()
                }
                if k % 5 == 0 {
                    let f = b + c + *prev;
                    let g = f * rate;
                    let h = b + c;
                    let i = b;
                    let mut power = discount;
                    let mut j = Decimal::ZERO;
                    for x in [f, g, h, i] {
                        j += x / power;
                        power *= discount
                    }
                    let prior = if s == 1 {
                        String::new()
                    } else {
                        format!(",'S{}'!J{k}", s - 1)
                    };
                    let fs = [
                        ('F', format!("SUM(B{k}:C{k}{prior})"), f),
                        ('G', format!("IF(F{k}&gt;0,F{k}*D{k},0)"), g),
                        (
                            'H',
                            format!("SUMIFS(B{k}:C{k},B{k}:C{k},&quot;&gt;0&quot;)"),
                            h,
                        ),
                        (
                            'I',
                            format!("INDEX(B{k}:C{k},1,MATCH(B{k},B{k}:C{k},0))"),
                            i,
                        ),
                        ('J', format!("NPV($D$2,F{k}:I{k})"), j),
                    ];
                    for (col, formula, v) in fs {
                        write!(xml, r#"<c r="{col}{k}"><f>{formula}</f><v>{v}</v></c>"#).unwrap()
                    }
                    *prev = j;
                } else {
                    for (col, v) in ('F'..='J').zip(1..=5) {
                        let n = k * s + v;
                        write!(xml, r#"<c r="{col}{k}"><v>{n}</v></c>"#).unwrap()
                    }
                }
            }
            xml.push_str("</row>");
        }
        xml.push_str("</sheetData></worksheet>");
        part(&mut zip, &format!("xl/worksheets/sheet{s}.xml"), &xml)?;
    }
    book.push_str("</sheets></workbook>");
    rels.push_str("</Relationships>");
    types.push_str("</Types>");
    part(&mut zip, "xl/workbook.xml", &book)?;
    part(&mut zip, "xl/_rels/workbook.xml.rels", &rels)?;
    part(&mut zip, "[Content_Types].xml", &types)?;
    part(
        &mut zip,
        "_rels/.rels",
        &format!(
            r#"<Relationships xmlns="{PKG}"><Relationship Id="r1" Type="{REL}/officeDocument" Target="xl/workbook.xml"/></Relationships>"#
        ),
    )?;
    zip.finish()?;
    Ok(())
}
