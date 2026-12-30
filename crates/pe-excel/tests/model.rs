use pe_core::{BasisType, CellRef, Currency, Decimal, Period, Unit};
use pe_excel::{Value, Workbook};
use std::{
    io::{Cursor, Write},
    path::PathBuf,
};
use zip::{write::SimpleFileOptions, ZipWriter};
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../fixtures")
        .join(name)
}
fn addr(s: &str) -> CellRef {
    s.parse().unwrap()
}
fn n(s: &str) -> Decimal {
    s.parse().unwrap()
}
#[test]
fn exact_six_uploaded_cells() {
    let w = Workbook::open(fixture("甲公司经营简表.xlsx")).unwrap();
    let fs = w.query_ref("IS!B2:C4").unwrap();
    assert_eq!(fs.len(), 6);
    for (f, (reference, metric, raw, display)) in fs.iter().zip([
        ("IS!B2", "营业收入", "100", "100"),
        ("IS!C2", "营业收入", "120", "120"),
        ("IS!B3", "毛利", "30", "30"),
        ("IS!C3", "毛利", "42", "42"),
        ("IS!B4", "毛利率", "0.3", "30%"),
        ("IS!C4", "毛利率", "0.35", "35%"),
    ]) {
        assert_eq!(f.reference, addr(reference));
        assert_eq!(f.metric, metric);
        assert_eq!(f.raw_value, Value::Number(n(raw)));
        assert_eq!(f.display_value, display);
        assert_eq!(f.entity.as_deref(), Some("甲公司"));
        assert!(f
            .column_header
            .as_deref()
            .is_some_and(|title| Period::parse(title) == f.period.clone().unwrap()));
        assert!(f
            .row_label
            .as_ref()
            .is_some_and(|label| label.starts_with(metric)));
        assert_eq!(f.currency, Currency::Cny);
        assert_eq!(
            f.period,
            Some(Period::Annual(if f.reference.coord.col == 2 {
                2024
            } else {
                2025
            }))
        );
        assert!(f.is_hardcoded);
        assert_eq!(
            (f.unit, f.display_unit),
            if metric == "毛利率" {
                (Unit::DecimalRatio, Unit::Percent)
            } else {
                (Unit::YiYuan, Unit::YiYuan)
            }
        );
    }
    assert_eq!(w.query_keyword("revenue", 2).len(), 2);
    assert!(w
        .query_keyword("gross margin", 2)
        .iter()
        .all(|f| f.metric == "毛利率"));
}
#[test]
fn query_recalculates_even_with_stale_precedent_and_missing_target_cache() {
    let mut w = Workbook::open(fixture("星河科技经营模型_虚构演示.xlsx")).unwrap();
    let target = addr("经营模型!D8");
    // D8 = C6 * (1 + D12) * D7. Excel stored a binary floating-point cache.
    let expected = Value::Number(n("1200") * n("1.18") * n("0.35"));
    let sheet = w.sheets.get_mut("经营模型").unwrap();
    sheet
        .cells
        .get_mut(&addr("经营模型!D6").coord)
        .unwrap()
        .value = Value::Number(n("999999"));
    sheet.cells.get_mut(&target.coord).unwrap().value = Value::Blank;
    let result = w.calculate(&[target]);
    assert!(result.targets[0].reliable);
    assert_eq!(result.targets[0].after_value, Some(expected));
}
#[test]
fn genuine_forecast_model_recalculates_all_six_caches() {
    let w = Workbook::open(fixture("星河科技经营模型_虚构演示.xlsx")).unwrap();
    assert_eq!(w.formula_count(), 6);
    let a = |s: &str| addr(&format!("经营模型!{s}"));
    let t = ["D6", "B8", "C8", "D8", "C9", "D9"].map(a);
    let overrides = ["B6", "C6", "B7", "C7", "D7", "D12"].map(|s| {
        let r = a(s);
        let d = w.cell(&r).unwrap().value.decimal().unwrap();
        (r, d)
    });
    let result = w.whatif(&overrides, &t);
    assert_eq!(result.recalculated_cells, 6);
    for x in &result.targets {
        assert!(x.reliable);
        assert!(x.delta.unwrap().abs() < n("0.00000000001"))
    }
    let change = w.whatif(
        &[(a("D12"), n("0.25")), (a("D7"), n("0.4"))],
        &[a("D6"), a("D8")],
    );
    assert_eq!(change.targets[0].after, Some(n("1500")));
    assert_eq!(change.targets[1].after, Some(n("600")));
    assert_eq!(change.recalculated_cells, 3);
    let fact = w.fact(&a("D6")).unwrap();
    assert_eq!(fact.entity.as_deref(), Some("星河科技"));
    assert_eq!(fact.unit, Unit::WanYuan);
    assert_eq!(fact.basis_type, BasisType::Forecast);
    assert_eq!(w.fact(&a("D12")).unwrap().basis_type, BasisType::Assumption);
    let tree = w.trace(&a("D8"));
    assert!(tree.visited >= 5);
    assert!(!tree.truncated);
    assert!(w.upstream[&a("D8")].contains(&a("D6")));
    assert!(w.downstream[&a("D12")].contains(&a("D6")));
}
fn workbook(parts: &[(&str, &str)]) -> Workbook {
    Workbook::read(package(parts)).unwrap()
}
fn package(parts: &[(&str, &str)]) -> Cursor<Vec<u8>> {
    package_with_calculation(parts, "")
}

fn package_with_calculation(parts: &[(&str, &str)], calc_pr: &str) -> Cursor<Vec<u8>> {
    let mut z = ZipWriter::new(Cursor::new(vec![]));
    let mut put = |name: &str, text: &str| {
        z.start_file(name, SimpleFileOptions::default()).unwrap();
        z.write_all(text.as_bytes()).unwrap()
    };
    put(
        "xl/workbook.xml",
        &format!(
            r#"<workbook xmlns:r="urn:rels"><sheets><sheet name="A" r:id="s1"/><sheet name="Sheet 2" r:id="s2"/></sheets>{calc_pr}</workbook>"#
        ),
    );
    put(
        "xl/_rels/workbook.xml.rels",
        r#"<Relationships><Relationship Id="s1" Target="worksheets/a.xml" Type="x/worksheet"/><Relationship Id="s2" Target="/xl/worksheets/b.xml" Type="x/worksheet"/></Relationships>"#,
    );
    for (p, s) in parts {
        put(p, s)
    }
    z.finish().unwrap()
}
#[test]
fn styles_rich_strings_shared_formulas_merges_and_charts() {
    let w = workbook(&[
        (
            "xl/sharedStrings.xml",
            "<sst><si><r><t>毛</t></r><r><t>利率</t></r><rPh><t>IGNORE</t></rPh></si></sst>",
        ),
        (
            "xl/styles.xml",
            r#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="0.00%"/><numFmt numFmtId="165" formatCode="0&quot;%&quot;"/></numFmts><cellXfs><xf numFmtId="0"/><xf numFmtId="9"/><xf numFmtId="164"/><xf numFmtId="165"/><xf numFmtId="10"/></cellXfs></styleSheet>"#,
        ),
        (
            "xl/worksheets/a.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>甲公司 · 港币</t></is></c><c r="B1" t="str"><v>2024Q1</v></c></row><row r="2"><c r="A2" t="s"><v>0</v></c><c r="B2" s="2"><v>0.35</v></c><c r="C2" s="1"><v>0.4</v></c><c r="D2" t="b"><v>1</v></c><c r="E2" t="e"><v>#DIV/0!</v></c><c r="F2" t="inlineStr"><is><r><t>a&amp;</t></r><r><t>b</t></r></is></c></row></sheetData><mergeCells><mergeCell ref="B1:C1"/></mergeCells></worksheet>"#,
        ),
        (
            "xl/worksheets/b.xml",
            r#"<worksheet><sheetData><row r="2"><c r="A2"><f t="shared" si="1" ref="A2:B2">A!B2+A!$B$2</f><v>0.70</v></c><c r="B2"><f t="shared" si="1"/><v>0.75</v></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/charts/chart1.xml",
            r#"<chart><title><t>收入</t></title><ser><tx><v>港元</v></tx><cat><strRef><f>A!B1:C1</f><strCache><pt idx="0"><v>Q1</v></pt></strCache></strRef></cat><val><numRef><f>A!B2:C2</f><numCache><pt idx="0"><v>0.35</v></pt></numCache></numRef></val></ser></chart>"#,
        ),
    ]);
    let b = w.fact(&addr("A!B2")).unwrap();
    assert_eq!(b.display_value, "35.00%");
    assert_eq!(b.metric, "毛利率");
    assert_eq!(b.currency, Currency::Hkd);
    // The reader can still *show* a merged period, but neither column
    // qualifies as a uniquely located source for indexing.
    assert!(b.column_header.is_none());
    assert!(w.fact(&addr("A!C2")).unwrap().column_header.is_none());
    assert_eq!(
        w.fact(&addr("A!C2")).unwrap().period,
        Some(Period::Quarter(2024, 1))
    );
    assert_eq!(w.styles[3].percent_places, None);
    assert_eq!(w.styles[4].percent_places, Some(2));
    assert_eq!(
        w.cell(&addr("A!F2")).unwrap().value,
        Value::Text("a&b".into())
    );
    assert_eq!(w.cell(&addr("A!D2")).unwrap().value, Value::Bool(true));
    assert!(matches!(
        w.cell(&addr("A!E2")).unwrap().value,
        Value::Error(_)
    ));
    let s = &w.charts[0].series[0];
    assert_eq!(
        (&w.charts[0].title, &s.title, &s.y_range),
        (&"收入".into(), &"港元".into(), &"A!B2:C2".into())
    );
    assert_eq!(s.x_samples[&0], "Q1");
    let change = w.whatif(&[(addr("A!C2"), n("0.6"))], &[addr("'Sheet 2'!B2")]);
    assert_eq!(change.targets[0].after, Some(n("0.95")));
    assert_eq!(change.recalculated_cells, 1);
}
#[test]
fn cycle_and_unsupported_do_not_leak_cached_numbers() {
    let w = workbook(&[
        (
            "xl/worksheets/a.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><f>A1+C1</f><v>42</v></c><c r="C1"><f>B1</f><v>42</v></c><c r="D1"><f>B1*2</f><v>84</v></c><c r="E1"><f>UNSUPPORTED(A1)</f><v>99</v></c><c r="F1"><f>IFERROR(E1,10)</f><v>99</v></c><c r="G1"><f>A1+1</f><v>2</v></c></row></sheetData></worksheet>"#,
        ),
        ("xl/worksheets/b.xml", "<worksheet/>"),
    ]);
    let targets = ["A!B1", "A!C1", "A!D1", "A!E1", "A!F1", "A!G1"].map(addr);
    let x = w.whatif(&[(addr("A!A1"), n("2"))], &targets);
    assert_eq!(x.cycle_cells, targets[..2]);
    assert_eq!(x.unsupported_formulas[0].cell, addr("A!E1"));
    assert!(x.targets[..5]
        .iter()
        .all(|x| x.after.is_none() && !x.reliable));
    assert_eq!(x.targets[5].after, Some(n("3")));
    assert_eq!(x.recalculated_cells, 1);
    let tr = w.trace_upstream(&addr("A!B1"), 200, 50);
    assert!(tr.visited < 10);
    assert!(tr
        .root
        .unwrap()
        .children
        .iter()
        .any(|c| c.children.iter().any(|x| x.cycle)));
    assert!(w.trace_upstream(&addr("A!B1"), 2, 1).truncated);
}

#[test]
fn macro_enabled_container_numeric_headers_rounding_and_case_insensitive_sheets() {
    let bytes = package(&[
        (
            "[Content_Types].xml",
            r#"<Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Override PartName="/xl/workbook.xml" ContentType="application/vnd.ms-excel.sheet.macroEnabled.main+xml"/></Types>"#,
        ),
        (
            "xl/styles.xml",
            r#"<styleSheet><numFmts><numFmt numFmtId="164" formatCode="0.0%"/></numFmts><cellXfs><xf numFmtId="0"/><xf numFmtId="164"/></cellXfs></styleSheet>"#,
        ),
        (
            "xl/worksheets/a.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1" t="str"><v>甲公司</v></c><c r="B1" t="str"><v>港币</v></c></row><row r="2"><c r="B2"><v>2024</v></c><c r="C2"><v>2025</v></c></row><row r="3"><c r="A3" t="str"><v>毛利率</v></c><c r="B3" s="1"><v>0.03975</v></c></row></sheetData></worksheet>"#,
        ),
        (
            "xl/worksheets/b.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1" t="str"><f>IF(a!B3&gt;0,"up","down")</f><v>up</v></c></row></sheetData></worksheet>"#,
        ),
    ]);
    let work = tempfile::tempdir().unwrap();
    let file = work.path().join("fixture.xlsm");
    std::fs::write(&file, bytes.into_inner()).unwrap();
    let w = Workbook::open(file).unwrap();
    let f = w.query_ref("a!B3").unwrap().pop().unwrap();
    assert_eq!(f.display_value, "4.0%");
    assert_eq!(f.currency, Currency::Hkd);
    assert_eq!(f.period, Some(Period::Annual(2024)));
    let result = w.whatif(&[(addr("a!B3"), n("-0.01"))], &[addr("'SHEET 2'!A1")]);
    let target = &result.targets[0];
    assert!(target.reliable);
    assert_eq!(target.before_value, Some(Value::Text("up".into())));
    assert_eq!(target.after_value, Some(Value::Text("down".into())));
    assert!(target.delta.is_none());
    assert_eq!(
        w.trace(&addr("'SHEET 2'!A1")).root.unwrap().children[0].cell,
        addr("A!B3")
    );
}

#[test]
fn controlled_writer_preserves_unrelated_parts_and_reproduces_outputs() {
    use std::{collections::BTreeMap, fs, io::Read};
    let dir = tempfile::tempdir_in(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"))
        .unwrap();
    let source = dir.path().join("original.xlsx");
    let dest = dir.path().join("staged.xlsx");
    let content=package(&[
        ("xl/worksheets/a.xml",r#"<worksheet><sheetData><row r="1"><c r="A1" s="1"><v>5</v></c><c r="B1" s="1"><f>10/A1</f><v>2</v></c><c r="C1"><f>B1*2</f><v/></c><c r="D1"><f>IF(A1=4,"up","down")</f><v>0</v></c></row></sheetData></worksheet>"#),
        ("xl/worksheets/b.xml",r#"<worksheet><sheetData><row r="1"><c r="A1"><v>999</v></c></row></sheetData></worksheet>"#),
        ("xl/styles.xml",r#"<styleSheet><cellXfs><xf numFmtId="0"/><xf numFmtId="2"/></cellXfs></styleSheet>"#),
    ]).into_inner();
    fs::write(&source, &content).unwrap();
    let inputs = BTreeMap::from([(addr("A!A1"), n("4"))]);
    let targets = [addr("A!C1")];
    let out = pe_excel::write_verified_inputs(&source, &dest, &inputs, &targets).unwrap();
    assert_eq!(out[&targets[0]], n("5"));
    assert_eq!(fs::read(&source).unwrap(), content);
    let w = Workbook::open(&dest).unwrap();
    assert_eq!(w.cell(&addr("A!B1")).unwrap().style, 1);
    assert_eq!(
        w.cell(&addr("A!B1"))
            .unwrap()
            .formula
            .as_ref()
            .unwrap()
            .text,
        "10/A1"
    );
    assert_eq!(
        w.cell(&addr("A!D1")).unwrap().value,
        Value::Text("up".into())
    );
    let entry = |p: &std::path::Path, name: &str| {
        let mut z = zip::ZipArchive::new(fs::File::open(p).unwrap()).unwrap();
        let mut v = vec![];
        z.by_name(name).unwrap().read_to_end(&mut v).unwrap();
        v
    };
    for name in [
        "xl/styles.xml",
        "xl/workbook.xml",
        "xl/_rels/workbook.xml.rels",
        "xl/worksheets/b.xml",
    ] {
        assert_eq!(entry(&source, name), entry(&dest, name));
    }
    for (r, v) in [("A!A1", "0"), ("A!B1", "3"), ("A!A9", "9")] {
        assert!(pe_excel::write_verified_inputs(
            &source,
            &dest,
            &BTreeMap::from([(addr(r), n(v))]),
            &targets
        )
        .is_err());
    }
    assert_eq!(fs::read(&source).unwrap(), content);
}

#[test]
fn whatif_refreshes_stale_baseline_and_unchanged_formula_dependencies() {
    let mut w = Workbook::open(fixture("星河科技经营模型_虚构演示.xlsx")).unwrap();
    let a = |s: &str| addr(&format!("经营模型!{s}"));
    let sh = w.sheets.get_mut("经营模型").unwrap();
    for (cell, cache) in [("D6", "1200"), ("D8", "420")] {
        sh.cells.get_mut(&a(cell).coord).unwrap().value = Value::Number(n(cache));
    }
    let result = w.whatif(&[(a("D7"), n("0.4"))], &[a("D6"), a("D8")]);
    assert!(result.targets.iter().all(|row| row.reliable));
    assert_eq!(result.targets[0].before, Some(n("1416")));
    assert_eq!(result.targets[0].after, Some(n("1416")));
    assert_eq!(result.targets[1].before, Some(n("495.6")));
    assert_eq!(result.targets[1].after, Some(n("566.4")));
    assert_eq!(result.targets[1].delta, Some(n("70.8")));
    assert_eq!(w.cell(&a("D8")).unwrap().value, Value::Number(n("420")));
}

#[test]
fn approval_rejects_an_unbalanced_total_even_when_the_formula_recalculates() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("balance.xlsx");
    let staged = dir.path().join("staged.xlsx");
    let bytes = package(&[
        ("xl/worksheets/a.xml", r#"<worksheet><sheetData>
        <row r="6"><c r="C6"><v>1200</v></c></row>
        <row r="10"><c r="C10"><v>1200</v></c></row>
        <row r="11"><c r="A11" t="str"><v>勾稽校验</v></c><c r="C11"><f>C6-C10</f><v>50</v></c></row>
        </sheetData></worksheet>"#),
        ("xl/worksheets/b.xml","<worksheet/>"),
    ]).into_inner();
    std::fs::write(&source, &bytes).unwrap();
    let mut inputs = std::collections::BTreeMap::from([(addr("A!C6"), n("1250"))]);
    let targets = [addr("A!C11")];
    let err = pe_excel::write_verified_inputs(&source, &staged, &inputs, &targets).unwrap_err();
    assert!(
        err.to_string().contains("勾稽校验未通过 A!C11（0 → 50）"),
        "{err}"
    );
    assert!(!staged.exists());
    assert_eq!(std::fs::read(&source).unwrap(), bytes);
    inputs.insert(addr("A!C10"), n("1250"));
    let verified = pe_excel::write_verified_inputs(&source, &staged, &inputs, &targets).unwrap();
    assert_eq!(verified[&targets[0]], Decimal::ZERO);
}

#[test]
fn qualifiers_are_not_units_and_a_merged_value_cannot_belong_to_one_year() {
    let w = workbook(&[
        (
            "xl/worksheets/a.xml",
            r#"<worksheet><sheetData>
        <row r="1"><c r="A1" t="str"><v>甲公司 · 单位：人民币万元</v></c><c r="B1" t="str"><v>2024年</v></c><c r="C1" t="str"><v>2023年</v></c></row>
        <row r="2"><c r="A2" t="str"><v>净利润（归属于普通股股东）</v></c><c r="B2"><v>80</v></c><c r="C2"><v>40</v></c></row>
        <row r="3"><c r="A3" t="str"><v>资产（亿元）</v></c><c r="B3"><v>99</v></c></row>
        </sheetData><mergeCells><mergeCell ref="B3:C3"/></mergeCells></worksheet>"#,
        ),
        ("xl/worksheets/b.xml", "<worksheet><sheetData/></worksheet>"),
    ]);
    let f = w.fact(&addr("A!B2")).unwrap();
    assert_eq!(f.metric, "净利润（归属于普通股股东）");
    assert_eq!(f.unit, Unit::WanYuan);
    assert_eq!(f.currency, Currency::Cny);
    assert_eq!(f.column_header.as_deref(), Some("2024年"));
    let m = w.fact(&addr("A!B3")).unwrap();
    assert_eq!(m.raw_value, Value::Number(n("99")));
    assert!(m.column_header.is_none());
}

#[test]
fn lazy_branch_breaks_a_possible_cycle_but_never_uses_stale_values() {
    let w = workbook(&[
        (
            "xl/worksheets/a.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1"><v>1</v></c><c r="B1"><f>IF(A1=1,5,C1)</f><v>42</v></c><c r="C1"><f>B1+1</f><v>42</v></c><c r="D1"><f>C1*2</f><v>84</v></c></row></sheetData></worksheet>"#,
        ),
        ("xl/worksheets/b.xml", "<worksheet/>"),
    ]);
    let t = [addr("A!D1")];
    let x = w.calculate(&t);
    assert_eq!(x.targets[0].after, Some(n("12")));
    assert!(x.cycle_cells.is_empty());
    let x = w.whatif(&[(addr("A!A1"), n("2"))], &t);
    assert!(!x.targets[0].reliable);
    assert_eq!(x.cycle_cells.len(), 2);
}

#[test]
fn approved_literals_round_trip_and_recalculate_without_touching_shared_strings() {
    use Value::{Bool, Number, Text};
    let file = package(&[
        ("xl/sharedStrings.xml", r#"<sst><si><t>No</t></si></sst>"#),
        (
            "xl/worksheets/a.xml",
            r#"<worksheet><sheetData><row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1"><v>3</v></c><c r="C1"><f>IF(A1="Yes",B1*2,B1)</f><v>3</v></c><c r="D1" t="b"><v>0</v></c><c r="E1" t="inlineStr"><is><t>旧</t></is></c><c r="F1" t="s"><v>0</v></c></row></sheetData></worksheet>"#,
        ),
        ("xl/worksheets/b.xml", "<worksheet><sheetData/></worksheet>"),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("base.xlsx");
    let dst = dir.path().join("edited.xlsx");
    std::fs::write(&src, file.get_ref()).unwrap();
    let changes = [
        (addr("A!A1"), Text("Yes".into())),
        (addr("A!B1"), Number(n("4"))),
        (addr("A!D1"), Bool(true)),
        (addr("A!E1"), Text("新 & <值>".into())),
    ]
    .into_iter()
    .collect();
    assert_eq!(
        pe_excel::write_verified_copy(&src, &dst, &changes).unwrap(),
        changes
    );
    let original = Workbook::open(&src).unwrap();
    let scenario = original.whatif_values(
        &changes
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect::<Vec<_>>(),
        &[addr("A!C1"), addr("A!D1")],
    );
    assert_eq!(scenario.targets[0].before_value, Some(Number(n("3"))));
    assert_eq!(scenario.targets[0].after_value, Some(Number(n("8"))));
    assert_eq!(scenario.targets[1].after_value, Some(Bool(true)));
    assert_eq!(
        original.cell(&addr("A!A1")).unwrap().value,
        Text("No".into())
    );
    let book = Workbook::open(&dst).unwrap();
    assert_eq!(book.cell(&addr("A!C1")).unwrap().value, Number(n("8")));
    assert!(book.cell(&addr("A!C1")).unwrap().formula.is_some());
    assert_eq!(book.cell(&addr("A!F1")).unwrap().value, Text("No".into()));
    for (key, v) in [
        ("A!A1", Text("=1+2".into())),
        ("A!A1", Text(" +1".into())),
        ("A!B1", Text("4".into())),
        ("A!C1", Number(n("8"))),
        ("A!D1", Number(n("1"))),
    ] {
        assert!(
            pe_excel::write_verified_copy(&src, &dst, &[(addr(key), v)].into_iter().collect())
                .is_err()
        );
    }
    assert_eq!(std::fs::read(&src).unwrap(), *file.get_ref());
}

#[test]
fn iteration_needs_opt_in_and_rejects_unstable_or_seed_dependent_cycles() {
    let xml = r#"<worksheet><sheetData><row r="1">
    <c r="A1"><v>2</v></c>
    <c r="B1"><f>IF(C1&gt;9,A1+3,A1+2)</f><v>999</v></c>
    <c r="C1"><f>2*B1</f><v>888</v></c>
    <c r="D1"><f>C1+B1</f><v>1234</v></c>
    <c r="E1"><f>E1+1</f><v>6</v></c>
    <c r="F1"><f>F1</f><v>7</v></c>
    <c r="G1"><f>1-G1</f><v>8</v></c>
    <c r="H1"><f>G1+E1</f><v>9</v></c>
    <c r="I1"><f>I1/0</f><v>23</v></c>
    </row></sheetData></worksheet>"#;
    let parts = [
        ("xl/worksheets/a.xml", xml),
        ("xl/worksheets/b.xml", "<worksheet/>"),
    ];
    let cells = ["A!D1", "A!E1", "A!F1", "A!G1", "A!H1", "A!I1"].map(addr);
    for config in [
        "",
        r#"<calcPr iterate="false"/>"#,
        r#"<calcPr iterate="1" iterateCount="1"/>"#,
    ] {
        let w = Workbook::read(package_with_calculation(&parts, config)).unwrap();
        assert!(w
            .calculate(&cells)
            .targets
            .iter()
            .all(|r| !r.reliable && r.after.is_none()));
    }
    let file = package_with_calculation(
        &parts,
        r#"<calcPr iterate="true" iterateCount="12" iterateDelta="1"/>"#,
    );
    let w = Workbook::read(file).unwrap();
    let got = w.calculate(&cells);
    assert_eq!(got.targets[0].after, Some(n("12")));
    assert!(got.targets[1..]
        .iter()
        .all(|r| !r.reliable && r.after.is_none()));
    assert_eq!(got.cycle_cells, ["A!E1", "A!F1", "A!G1", "A!I1"].map(addr));
    let changed = w.whatif(&[(addr("A!A1"), n("8"))], &cells[..1]);
    assert_eq!(changed.targets[0].before, Some(n("12")));
    assert_eq!(changed.targets[0].after, Some(n("33")));
    assert_eq!(w.calculate(&cells[..1]).targets[0].after, Some(n("12")));
}

#[test]
fn iterative_ratio_can_start_at_a_singularity_but_a_real_division_error_stays_blocked() {
    let xml = r#"<worksheet><sheetData><row r="1">
      <c r="A1"><f>5+10/B1</f><v>333</v></c>
      <c r="B1"><f>100/A1</f><v>999</v></c>
      <c r="C1"><f>1/(C1-C1)</f><v>42</v></c>
    </row></sheetData></worksheet>"#;
    let file = package_with_calculation(
        &[
            ("xl/worksheets/a.xml", xml),
            ("xl/worksheets/b.xml", "<worksheet/>"),
        ],
        r#"<calcPr iterate="1"/>"#,
    );
    let w = Workbook::read(file).unwrap();
    let out = w.calculate(&["A!B1", "A!C1"].map(addr));
    let b = out.targets[0].after.unwrap();
    assert!((b - n("18")).abs() < n("0.00000001"));
    assert!(!out.targets[1].reliable);
    assert!(out.targets[1].after.is_none());
}
