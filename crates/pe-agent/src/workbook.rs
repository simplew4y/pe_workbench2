use crate::tools::field;
use anyhow::{anyhow, bail, Context, Result};
use pe_core::{CellRef, Currency, Decimal, Quantity, Unit};
use pe_excel::{
    eval::{evaluate, Failure},
    formula, CellFact, TraceNode, Workbook,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Normalize only explicit, unambiguous read coordinates. The bound file
/// remains authoritative. A missing sheet is never inferred from its peers.
pub(crate) fn normalize_read_address(name: &str, args: &mut Value) -> Result<()> {
    if !(name == "workbook_trace" || (name == "workbook_query" && args["mode"] == "range")) {
        return Ok(());
    }
    let Some(raw) = args["address"].as_str() else {
        return Ok(());
    };
    let raw = raw.trim();
    let explicit = args["sheet"].as_str().filter(|s| !s.is_empty());
    let mut location = raw.to_owned();
    if !raw.contains('!') {
        let Some(sheet) = explicit else {
            return Ok(());
        };
        location = format!("{}!{}", pe_core::format_sheet(sheet), raw);
    } else if raw.parse::<pe_core::CellRange>().is_err() {
        if let Some((prefix, rest)) = raw.split_once('!') {
            if !rest.contains('!') || args["file"] != prefix {
                return Ok(());
            }
            location = rest.to_owned();
        }
    }
    let Ok(range) = location.parse::<pe_core::CellRange>() else {
        return Ok(());
    };
    if explicit.is_some_and(|s| !s.eq_ignore_ascii_case(&range.sheet)) {
        bail!("工作表参数与格址不一致");
    }
    args["address"] = Value::String(location);
    Ok(())
}

fn decimal(v: &Value) -> Result<Decimal> {
    Ok(match v.as_str() {
        Some(n) => n.parse()?,
        None => v.to_string().parse()?,
    })
}
fn scenario_input(cell: &CellFact, arg: &Value) -> Result<pe_excel::Value> {
    use pe_excel::Value as Excel;
    let addr = &cell.reference;
    if cell.formula.is_some() {
        let refs = cell
            .upstream_refs
            .iter()
            .take(6)
            .map(ToString::to_string)
            .collect::<Vec<_>>();
        if refs.is_empty() {
            bail!("{addr} 是公式格，不能直接修改。可在表外单独计算调整金额。");
        }
        bail!(
            "{addr} 是公式格，不能直接修改。请先核对上游输入格：{}",
            refs.join("、")
        );
    }
    anyhow::ensure!(cell.is_hardcoded, "{addr} 需要已有的常量输入");
    match &cell.raw_value {
        Excel::Text(_) => {
            let text = arg
                .as_str()
                .filter(|s| pe_excel::valid_input_text(s))
                .with_context(|| format!("{addr} 需要文本常量，不接受公式"))?;
            Ok(Excel::Text(text.to_owned()))
        }
        Excel::Bool(_) => {
            let b = arg
                .as_bool()
                .or_else(|| arg.as_str()?.to_ascii_lowercase().parse::<bool>().ok())
                .with_context(|| format!("{addr} 需要 true 或 false"))?;
            Ok(Excel::Bool(b))
        }
        Excel::Number(_) => {
            let pct = arg
                .as_str()
                .and_then(|s| s.trim().strip_suffix(['%', '％']));
            let value = if let Some(p) = pct.filter(|_| cell.unit == Unit::DecimalRatio) {
                p.trim()
                    .parse::<Decimal>()
                    .ok()
                    .and_then(|n| n.checked_div(Decimal::ONE_HUNDRED))
                    .with_context(|| format!("{addr} 百分比格式无效"))?
            } else {
                decimal(arg).with_context(|| {
                    format!("{addr} 需要无单位的十进制数，只有比例格可使用百分号")
                })?
            };
            Ok(Excel::Number(value))
        }
        _ => bail!("{addr} 不是可试算输入格"),
    }
}

fn fact(f: &CellFact) -> Value {
    json!({"cell":f.reference.to_string(),"metric":f.metric,"entity":f.entity,"column_header":f.column_header,"row_label":f.row_label,"period":f.period,"basis_type":f.basis_type,"unit":f.unit,"currency":f.currency,"value":f.raw_value.text(),"display":f.display_value,"formula":f.formula})
}
fn cache_status(cached: &pe_excel::Value, recalculated: Option<&pe_excel::Value>) -> &'static str {
    use pe_excel::Value::{Blank, Number};
    match (cached, recalculated) {
        (Blank, _) => "missing",
        (_, None) => "unverified",
        (a, Some(b)) if a == b => "matches_recalculation",
        // Preserve both raw numbers even when the only difference is beyond
        // Excel's 15 significant digits. Never compare formatted displays.
        (Number(a), Some(Number(b)))
            if a.round_sf(15)
                .zip(b.round_sf(15))
                .is_some_and(|(a, b)| a == b) =>
        {
            "matches_at_15_significant_digits"
        }
        _ => "differs_from_recalculation",
    }
}

fn fresh_facts(w: &Workbook, rows: &[CellFact]) -> Vec<Value> {
    let targets = rows
        .iter()
        .filter(|f| f.formula.is_some())
        .map(|f| f.reference.clone())
        .collect::<Vec<_>>();
    let mut calculated = w.calculate(&targets).targets.into_iter();
    rows.iter()
        .map(|f| {
            if f.formula.is_none() {
                return fact(f);
            }
            let result = calculated.next().expect("one result per formula");
            let computed = result.after_value.as_ref().filter(|_| result.reliable);
            let mut row = if let Some(value) = computed {
                fact(
                    &w.fact_with_value(&f.reference, value)
                        .expect("queried cell"),
                )
            } else {
                let mut row = fact(f);
                row["value"] = Value::Null;
                row["display"] = json!("无法可靠计算");
                row
            };
            // Keep the preview's cachedValue field on every formula receipt.
            // Only a successful recalculation can populate value/display.
            row["reliable"] = json!(computed.is_some());
            row["cachedValue"] = json!(f.raw_value.text());
            row["cache_status"] = json!(cache_status(&f.raw_value, computed));
            row
        })
        .collect()
}
fn facts(w: &Workbook, refs: impl IntoIterator<Item = CellRef>) -> Vec<Value> {
    let rows = refs
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|a| w.fact(&a))
        .collect::<Vec<_>>();
    fresh_facts(w, &rows)
}
fn trace_cells(n: &TraceNode, refs: &mut Vec<CellRef>) {
    refs.push(n.cell.clone());
    for child in &n.children {
        trace_cells(child, refs)
    }
}
pub(crate) fn run(name: &str, a: &Value, book: Option<&Workbook>) -> Result<Value> {
    let w = || book.context("请提供本轮绑定的工作簿");
    match name {
        "workbook_query" => {
            let w = w()?;
            let mode = field(a, "mode")?;
            let dim = |sheet: &str| {
                let s = &w.sheets[sheet];
                json!({"sheet":sheet,"rows":s.cells.keys().map(|c|c.row).max(),"columns":s.cells.keys().map(|c|c.col).max()})
            };
            if mode == "overview" {
                let sheets = w
                    .sheet_order
                    .iter()
                    .map(|k| {
                        let mut v = dim(k);
                        v["metrics"] = json!(w.sheets[k]
                            .rows
                            .values()
                            .take(30)
                            .map(|r| &r.metric)
                            .collect::<Vec<_>>());
                        v
                    })
                    .collect::<Vec<_>>();
                return Ok(json!({"sheets":sheets,"charts":w.charts}));
            }
            let rows = match mode {
                "range" => w.query_ref(field(a, "address")?)?,
                "search" => w.query_keyword(field(a, "keyword")?, 50),
                _ => bail!("未知工作簿读取方式"),
            };
            let dims = rows
                .iter()
                .map(|f| &f.reference.sheet)
                .collect::<BTreeSet<_>>();
            let cells = fresh_facts(w, &rows[..rows.len().min(120)]);
            let mut result = json!({"cells":cells,"matches":rows.len(),"sheet_dimensions":dims.iter().map(|s|dim(s)).collect::<Vec<_>>(),"truncated":rows.len()>120});
            if mode == "search" && rows.is_empty() {
                result["sheets"] = json!(w
                    .sheet_order
                    .iter()
                    .take(24)
                    .map(|s| dim(s))
                    .collect::<Vec<_>>());
            }
            if mode == "range" && !rows.is_empty() && rows.len() <= 120 {
                let mut range: pe_core::CellRange =
                    field(a, "address")?.parse().map_err(anyhow::Error::msg)?;
                range.sheet.clone_from(&rows[0].reference.sheet);
                let dims = dim(&range.sheet);
                if dims["rows"].as_u64() >= Some(range.end.row as u64)
                    && dims["columns"].as_u64() >= Some(range.end.col as u64)
                {
                    result["verified_range"] = json!(range.to_string());
                }
            }
            Ok(result)
        }
        "workbook_trace" => {
            let w = w()?;
            let trace = w.trace_upstream(
                &field(a, "address")?.parse().map_err(anyhow::Error::msg)?,
                6,
                60,
            );
            let mut refs = Vec::new();
            if let Some(n) = &trace.root {
                trace_cells(n, &mut refs);
            }
            let mut v = json!(trace);
            v["cells"] = json!(facts(w, refs));
            Ok(v)
        }
        "model_whatif" => {
            let w = w()?;
            let changes = a["changes"]
                .as_object()
                .context("需要 changes")?
                .iter()
                .map(|(k, v)| {
                    let addr: CellRef = k.parse().map_err(anyhow::Error::msg)?;
                    let input = w.fact(&addr).with_context(|| format!("缺少输入 {addr}"))?;
                    let value = scenario_input(&input, v)?;
                    Ok((input.reference, value))
                })
                .collect::<Result<Vec<_>>>()?;
            let targets = a["targets"]
                .as_array()
                .context("需要 targets")?
                .iter()
                .map(|v| {
                    v.as_str()
                        .context("无效单元格")?
                        .parse()
                        .map_err(anyhow::Error::msg)
                })
                .collect::<Result<Vec<_>>>()?;
            anyhow::ensure!(!changes.is_empty(), "changes 缺少情景输入格及其新数值");
            anyhow::ensure!(!targets.is_empty(), "targets 缺少试算目标格");
            let mut seen = BTreeSet::new();
            for (addr, _) in &changes {
                anyhow::ensure!(seen.insert(addr), "输入重复 {addr}");
            }
            let result = w.whatif_values(&changes, &targets);
            let mut v = json!(result);
            v["partial"] = json!(
                !result.unreliable_cells.is_empty() || result.targets.iter().any(|c| !c.reliable)
            );
            v["scenario_targets"] = json!(result.targets);
            v["cells"] = json!(facts(w, changes.into_iter().map(|(a, _)| a).chain(targets)));
            Ok(v)
        }
        "calc" => {
            let sheet = a["sheet"]
                .as_str()
                .or_else(|| book.and_then(|w| w.sheet_order.first().map(String::as_str)))
                .unwrap_or("");
            let expr = field(a, "expression")?;
            let ast = formula::parse(expr).map_err(anyhow::Error::msg)?;
            let mut refs = vec![];
            ast.references(sheet, &mut refs)
                .map_err(anyhow::Error::msg)?;
            anyhow::ensure!(
                book.is_some() || refs.is_empty(),
                "表达式包含单元格引用，请指定工作簿 file 及工作表 sheet 或使用完整格址"
            );
            let mut computed = BTreeMap::new();
            if let Some(w) = book {
                let formulas = refs
                    .iter()
                    .filter(|addr| w.cell(addr).is_some_and(|c| c.formula.is_some()))
                    .cloned()
                    .collect::<Vec<_>>();
                for (addr, change) in formulas.iter().zip(w.calculate(&formulas).targets) {
                    computed.insert(addr.clone(), change.after_value);
                }
            }
            let value = evaluate(&ast, sheet, &|addr| {
                if let Some(value) = computed.get(addr) {
                    return value
                        .clone()
                        .ok_or_else(|| Failure::Unreliable(format!("公式计算失败 {addr}")));
                }
                book.and_then(|w| w.cell(addr))
                    .map(|c| c.value.clone())
                    .ok_or_else(|| Failure::Unreliable(format!("缺少 {addr}")))
            })
            .map_err(|e| anyhow!("{e:?}"))?;
            let mut v = json!({"expression":expr,"value":value.text()});
            if let Some(w) = book {
                v["cells"] = json!(facts(w, refs));
            }
            Ok(v)
        }
        "unit_convert" => {
            let unit = Unit::parse(field(a, "from")?);
            let to = Unit::parse(field(a, "to")?);
            anyhow::ensure!(unit != Unit::Unknown && to != Unit::Unknown, "未知单位");
            let q = Quantity {
                value: decimal(&a["value"])?,
                unit,
                currency: Currency::parse(a["currency"].as_str().unwrap_or("")),
            };
            Ok(
                json!({"value":q.converted(to).context("单位不兼容")?.normalize().to_string(),"unit":to,"currency":q.currency}),
            )
        }
        _ => bail!("未知工作簿工具 {name}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unicode_arithmetic_does_not_rewrite_quoted_text() {
        let expression = json!({"expression":"(−12.5)×4÷2−(−1)"});
        let result = run("calc", &expression, None).unwrap();
        assert_eq!(decimal(&result["value"]).unwrap(), Decimal::from(-24));
        assert_eq!(result["expression"], expression["expression"]);
        let quoted = run(
            "calc",
            &json!({"expression":"IF(\"a−b\"=\"a-b\",1,2)"}),
            None,
        )
        .unwrap();
        assert_eq!(quoted["value"], "2");
        assert!(run("calc", &json!({"expression":"C7*10"}), None)
            .unwrap_err()
            .to_string()
            .contains("file"));
    }

    #[test]
    fn read_coordinates_follow_the_bound_file_and_never_infer_a_missing_sheet() {
        for (name, location, sheet, expected) in [
            (
                "workbook_query",
                "B8:D9",
                Some("Owner's data"),
                "'Owner''s data'!B8:D9",
            ),
            ("workbook_trace", "budget.xlsx!Plan!B2", None, "Plan!B2"),
            (
                "workbook_query",
                "budget.xlsx!Operating plan!B8:D9",
                None,
                "Operating plan!B8:D9",
            ),
            ("workbook_query", "'A!B'!A1", None, "'A!B'!A1"),
            ("workbook_query", "B8", None, "B8"),
            ("workbook_copy", "B8", Some("Plan"), "B8"),
            (
                "workbook_query",
                "other.xlsx!Plan!B8",
                None,
                "other.xlsx!Plan!B8",
            ),
        ] {
            let mut a =
                json!({"file":"budget.xlsx","mode":"range","address":location,"sheet":sheet});
            normalize_read_address(name, &mut a).unwrap();
            assert_eq!(a["file"], "budget.xlsx");
            assert_eq!(a["address"], expected);
        }
        let mut a = json!({"file":"budget.xlsx","mode":"range","address":"Plan!B2","sheet":"Data"});
        assert!(normalize_read_address("workbook_query", &mut a).is_err());
    }

    #[test]
    fn formula_caches_are_separate_evidence_in_trace_context_and_review() {
        use pe_verify::{review_packet, Material, Receipt, VerifyRequest};
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/星河科技经营模型_虚构演示.xlsx");
        let mut w = Workbook::open(path).unwrap();
        let root: CellRef = "经营模型!D8".parse().unwrap();
        let upstream: CellRef = "经营模型!D6".parse().unwrap();
        let cells = &mut w.sheets.get_mut(&root.sheet).unwrap().cells;
        cells.get_mut(&root.coord).unwrap().value = pe_excel::Value::Blank;
        let old = pe_excel::Value::Number(Decimal::from(-102));
        cells.get_mut(&upstream.coord).unwrap().value = old.clone();
        let file = "model.xlsx";
        let args = json!({"file": file, "address": root.to_string()});
        let mut result = run("workbook_trace", &args, Some(&w)).unwrap();
        let rows = result["cells"].as_array().unwrap();
        let target = rows.iter().find(|r| r["cell"] == root.to_string()).unwrap();
        assert_eq!(target["cache_status"], "missing");
        assert_eq!(target["value"], "495.6");
        let source = rows
            .iter()
            .find(|r| r["cell"] == upstream.to_string())
            .unwrap();
        assert_eq!(source["cache_status"], "differs_from_recalculation");
        assert_eq!(source["cachedValue"], old.text());
        assert_eq!(source["value"], "1416");
        assert!(rows
            .iter()
            .filter(|r| r["formula"].is_null())
            .all(|r| r.get("cachedValue").is_none()));
        assert_eq!(w.cell(&upstream).unwrap().value, old);
        result["file"] = json!(file);
        result["version"] = json!(1);
        result["sha256"] = json!("original");
        let req = VerifyRequest {
            materials: BTreeMap::from([(
                file.into(),
                Material {
                    version: 1,
                    sha256: "original".into(),
                },
            )]),
            evidence: vec![Receipt {
                name: "workbook_trace".into(),
                args,
                result,
                ok: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let context = crate::research::context(&req);
        let excerpt = context[0]["原文节选"].as_str().unwrap();
        assert!(excerpt.contains("重算值=1416 | 原表缓存=-102"), "{excerpt}");
        for packet in [
            json!(review_packet::audit_packet(&req, None, &[])),
            json!(review_packet::repair_packet(&req, None, &[], &[])),
        ] {
            assert_eq!(
                packet["evidence"][0]["result"]["cells"],
                req.evidence[0].result["cells"]
            );
        }
    }

    #[test]
    fn cached_numbers_are_not_a_fallback_for_an_uncomputable_formula() {
        use pe_excel::Value::Number;
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/星河科技经营模型_虚构演示.xlsx");
        let mut w = Workbook::open(path).unwrap();
        let root: CellRef = "经营模型!D6".parse().unwrap();
        let sh = w.sheets.get_mut(&root.sheet).unwrap();
        let c = sh.cells.get_mut(&root.coord).unwrap();
        c.formula = Some(pe_excel::Formula {
            text: "1/0".into(),
            ast: formula::parse("1/0"),
        });
        c.value = Number(Decimal::ZERO);
        let args = json!({"mode":"range","address":root.to_string()});
        let query = run("workbook_query", &args, Some(&w)).unwrap();
        let row = &query["cells"][0];
        assert_eq!(row["cache_status"], "unverified");
        assert_eq!(row["cachedValue"], "0");
        assert_eq!(row["reliable"], false);
        assert!(row["value"].is_null());
        let stored = Number("0.3333333333333333".parse().unwrap());
        let computed = Number(Decimal::ONE / Decimal::from(3));
        assert_eq!(
            cache_status(&stored, Some(&computed)),
            "matches_at_15_significant_digits"
        );
        assert_eq!(
            cache_status(&stored, Some(&stored)),
            "matches_recalculation"
        );
    }

    #[test]
    fn query_calc_and_whatif_share_the_recalculated_baseline() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../fixtures/星河科技经营模型_虚构演示.xlsx");
        let mut w = Workbook::open(&path).unwrap();
        let sh = w.sheets.get_mut("经营模型").unwrap();
        for (cell, value) in [("D6", 1200), ("D8", 420)] {
            sh.cells
                .get_mut(&cell.parse::<pe_core::CellCoord>().unwrap())
                .unwrap()
                .value = pe_excel::Value::Number(Decimal::from(value));
        }
        let args = json!({"mode":"range","address":"经营模型!D6"});
        let query = run("workbook_query", &args, Some(&w)).unwrap();
        assert_eq!(query["cells"][0]["value"], "1416");
        assert_eq!(query["cells"][0]["cachedValue"], "1200");
        assert_eq!(
            query["cells"][0]["cache_status"],
            "differs_from_recalculation"
        );
        assert_eq!(query["cells"][0]["basis_type"], "Forecast");
        assert_eq!(
            query["cells"][0]["value"],
            crate::workbook_query(&path, &args).unwrap()["cells"][0]["value"]
        );
        let calc = run(
            "calc",
            &json!({"expression":"D6*0.4","sheet":"经营模型"}),
            Some(&w),
        )
        .unwrap();
        assert_eq!(calc["value"], "566.4");
        assert_eq!(calc["cells"][0], query["cells"][0]);
        let mut scenario = json!({"changes":{"经营模型!D7":"0.4"},"targets":["经营模型!D8"]});
        let row = run("model_whatif", &scenario, Some(&w)).unwrap();
        assert_eq!(row["partial"], false);
        assert_eq!(
            decimal(&row["scenario_targets"][0]["after"]).unwrap(),
            Decimal::new(5664, 1)
        );
        let mut input = w.fact(&"经营模型!D7".parse().unwrap()).unwrap();
        input.unit = Unit::DecimalRatio;
        assert_eq!(
            scenario_input(&input, &json!("40%")).unwrap(),
            pe_excel::Value::Number(Decimal::new(4, 1))
        );
        input.unit = Unit::Unknown;
        assert!(scenario_input(&input, &json!("40%")).is_err());
        input.raw_value = pe_excel::Value::Text("关闭".into());
        assert_eq!(
            scenario_input(&input, &json!("打开")).unwrap(),
            pe_excel::Value::Text("打开".into())
        );
        assert!(scenario_input(&input, &json!("=TRUE()")).is_err());
        input.raw_value = pe_excel::Value::Bool(false);
        assert_eq!(
            scenario_input(&input, &json!("TRUE")).unwrap(),
            pe_excel::Value::Bool(true)
        );
        assert!(scenario_input(&input, &json!("1")).is_err());
        for invalid in ["文本", "2元"] {
            scenario["changes"] = json!({"经营模型!D7":invalid});
            let err = run("model_whatif", &scenario, Some(&w))
                .unwrap_err()
                .to_string();
            assert!(err.contains("D7") && err.contains("十进制"), "{err}");
        }
        scenario["changes"] = json!({});
        assert!(run("model_whatif", &scenario, Some(&w))
            .unwrap_err()
            .to_string()
            .contains("changes"));
        scenario["changes"] = json!({"经营模型!D6":"1500"});
        assert!(run("model_whatif", &scenario, Some(&w)).is_err());
    }
}
