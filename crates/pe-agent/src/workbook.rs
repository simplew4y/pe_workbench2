use crate::tools::field;
use anyhow::{anyhow, bail, Context, Result};
use pe_core::{CellRef, Currency, Decimal, Quantity, Unit};
use pe_excel::{
    eval::{evaluate, Failure},
    formula, CellFact, TraceNode, Workbook,
};
use serde_json::{json, Value};
use std::collections::BTreeSet;

fn decimal(v: &Value) -> Result<Decimal> {
    Ok(match v.as_str() {
        Some(n) => n.parse()?,
        None => v.to_string().parse()?,
    })
}
fn fact(f: &CellFact) -> Value {
    json!({"cell":f.reference.to_string(),"metric":f.metric,"entity":f.entity,"period":f.period,"unit":f.unit,"currency":f.currency,"value":f.raw_value.text(),"display":f.display_value,"formula":f.formula})
}
fn facts(w: &Workbook, refs: impl IntoIterator<Item = CellRef>) -> Vec<Value> {
    refs.into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter_map(|a| w.fact(&a).map(|f| fact(&f)))
        .collect()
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
            let mut result = json!({"cells":rows.iter().take(120).map(fact).collect::<Vec<_>>(),"matches":rows.len(),"sheet_dimensions":dims.iter().map(|s|dim(s)).collect::<Vec<_>>(),"truncated":rows.len()>120});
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
                .map(|(k, v)| Ok((k.parse().map_err(anyhow::Error::msg)?, decimal(v)?)))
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
            let value = evaluate(&ast, sheet, &|addr| {
                book.and_then(|w| w.cell(addr))
                    .map(|c| c.value.clone())
                    .ok_or_else(|| Failure::Unreliable(format!("缺少 {addr}")))
            })
            .map_err(|e| anyhow!("{e:?}"))?;
            let mut v = json!({"expression":expr,"value":value.text()});
            if let Some(w) = book {
                let mut refs = vec![];
                ast.references(sheet, &mut refs)
                    .map_err(anyhow::Error::msg)?;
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
