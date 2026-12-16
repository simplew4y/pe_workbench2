use crate::tools::field;
use anyhow::{anyhow, bail, Context, Result};
use pe_core::{CellRef, Currency, Decimal, Quantity, Unit};
use pe_excel::{
    eval::{evaluate, Failure},
    formula, CellFact, TraceNode, Workbook,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

fn decimal(v: &Value) -> Result<Decimal> {
    Ok(match v.as_str() {
        Some(n) => n.parse()?,
        None => v.to_string().parse()?,
    })
}
fn fact(f: &CellFact) -> Value {
    json!({"cell":f.reference.to_string(),"metric":f.metric,"entity":f.entity,"column_header":f.column_header,"row_label":f.row_label,"period":f.period,"basis_type":f.basis_type,"unit":f.unit,"currency":f.currency,"value":f.raw_value.text(),"display":f.display_value,"formula":f.formula})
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
            if let Some(value) = result.after_value.filter(|_| result.reliable) {
                let mut row = fact(
                    &w.fact_with_value(&f.reference, &value)
                        .expect("queried cell"),
                );
                row["reliable"] = json!(true);
                row
            } else {
                let mut row = fact(f);
                row["reliable"] = json!(false);
                row["value"] = Value::Null;
                row["display"] = json!("无法可靠计算");
                row
            }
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
fn trace_cells(n: &mut TraceNode, refs: &mut Vec<CellRef>) {
    refs.push(n.cell.clone());
    if n.formula.is_some() {
        n.cached_value = None;
    }
    for child in &mut n.children {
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
            let mut trace = w.trace_upstream(
                &field(a, "address")?.parse().map_err(anyhow::Error::msg)?,
                6,
                60,
            );
            let mut refs = Vec::new();
            if let Some(n) = &mut trace.root {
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
                    let value = decimal(v).with_context(|| {
                        format!(
                            "changes 中 {addr} 的值必须是无单位的十进制数，百分比请用小数表示。"
                        )
                    })?;
                    Ok((addr, value))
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
                let input = w.fact(addr).with_context(|| format!("缺少输入 {addr}"))?;
                anyhow::ensure!(
                    input.is_hardcoded && input.raw_value.decimal().is_some(),
                    "{addr} 必须为数值输入格"
                );
                anyhow::ensure!(seen.insert(input.reference), "输入重复 {addr}");
            }
            let result = w.whatif(&changes, &targets);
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
        let mut scenario = json!({"changes":{"经营模型!D7":"0.4"},"targets":["经营模型!D8"]});
        let row = run("model_whatif", &scenario, Some(&w)).unwrap();
        assert_eq!(row["partial"], false);
        assert_eq!(
            decimal(&row["scenario_targets"][0]["after"]).unwrap(),
            Decimal::new(5664, 1)
        );
        for invalid in ["文本", "40%", "2元"] {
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
