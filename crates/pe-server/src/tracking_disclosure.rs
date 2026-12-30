use crate::{
    bad, conflict, materials,
    tracking::{arr, s},
    tracking_files, App,
};
use anyhow::Result;
use pe_core::{BasisType, Currency, Decimal, Period, Quantity, Unit};
use serde_json::{json, Value};
use std::{fs, path::Path};

fn fact(metric: &str, value: &str, unit: &str, period: &str, locator: &str) -> Option<Value> {
    let n = value.trim().parse::<Decimal>().ok()?;
    if metric.trim().is_empty() {
        return None;
    }
    Some(json!({
        "id": locator,
        "factId": locator,
        "metric": metric.trim(),
        "value": n.normalize().to_string(),
        "unit": unit.trim(),
        "period": period.trim(),
        "basis_type": Period::with_basis(period).1,
        "locator": locator,
        "evidence": format!("{metric} {value} {unit} {period}")
    }))
}
fn field<'a>(r: &'a Value, k: &str) -> &'a str {
    r[k].as_str().unwrap_or("")
}
pub fn currency_code(currency: Currency) -> &'static str {
    match currency {
        Currency::Cny => "CNY",
        Currency::Usd => "USD",
        Currency::Hkd => "HKD",
        Currency::Unknown => "",
    }
}
fn record_basis(row: &mut Value, label: &str) {
    let basis = match label.trim().to_ascii_lowercase().as_str() {
        "e" | "forecast" | "预测" => BasisType::Forecast,
        "assumption" | "假设" => BasisType::Assumption,
        "a" | "actual" | "实际" | "实绩" => BasisType::Actual,
        _ => return,
    };
    if row["basis_type"] == "Unknown" || basis != BasisType::Actual {
        row["basis_type"] = json!(basis);
    }
}
pub fn unit_name(unit: Unit) -> &'static str {
    use Unit::*;
    match unit {
        Yuan => "元",
        QianYuan => "千元",
        WanYuan => "万元",
        BaiWanYuan => "百万元",
        YiYuan => "亿元",
        WanYiYuan => "万亿元",
        Percent => "%",
        DecimalRatio => "ratio",
        PercentagePoints => "百分点",
        Multiple => "倍",
        Shares => "股",
        WanShares => "万股",
        BaiWanShares => "百万股",
        YiShares => "亿股",
        PerShare => "元/股",
        Gigabit => "Gb",
        Gigabyte => "GB",
        PricePerGb => "元/Gb",
        PricePerGB => "元/GB",
        Count => "个",
        Unknown => "",
    }
}
pub fn period_name(period: &Period) -> String {
    match period {
        Period::Annual(y) => y.to_string(),
        Period::Quarter(y, q) => format!("{y}Q{q}"),
        Period::Half(y, h) => format!("{y}H{h}"),
        Period::NineMonth(y) => format!("{y}9M"),
        Period::Date(s) | Period::Raw(s) => s.clone(),
    }
}
fn labelled(line: &str, locator: &str) -> Option<Value> {
    let line = line.trim();
    let (label, amount) = if let Some(pair) = line.split_once('：').or_else(|| line.split_once(':'))
    {
        pair
    } else {
        let at = line.char_indices().find_map(|(at, _)| {
            let prefix = &line[..at];
            let next = line[at..].split_whitespace().next()?;
            (prefix.ends_with(char::is_whitespace) && next.parse::<Decimal>().is_ok()).then_some(at)
        })?;
        (&line[..at], &line[at..])
    };
    let mut parts = amount.split_whitespace();
    let number = parts.next()?;
    let suffix = parts.collect::<Vec<_>>().join(" ");
    let currency = Currency::parse(&suffix);
    let unit = Unit::parse(&suffix);
    // Ambiguous table columns and trailing narrative need a human interpretation.
    if !suffix.is_empty()
        && (suffix.chars().any(|c| c.is_numeric())
            || (currency == Currency::Unknown && unit == Unit::Unknown))
    {
        return None;
    }
    let unit = if currency != Currency::Unknown && unit == Unit::Unknown {
        "元"
    } else {
        unit_name(unit)
    };
    let mut row = fact(label, number, unit, "", locator)?;
    row["currency"] = json!(currency_code(currency));
    row["evidence"] = json!(line);
    Some(row)
}
fn lines(text: &str, origin: &str, facts: &mut Vec<Value>) {
    let mut header: Option<Vec<String>> = None;
    for (i, line) in text.lines().enumerate() {
        let split = if line.contains('\t') {
            '\t'
        } else if line.contains('|') {
            '|'
        } else {
            ','
        };
        let cols = line
            .trim()
            .trim_matches('|')
            .split(split)
            .map(str::trim)
            .collect::<Vec<_>>();
        if cols.iter().any(|s| matches!(*s, "metric" | "指标"))
            && cols.iter().any(|s| matches!(*s, "value" | "数值"))
        {
            header = Some(cols.iter().map(|s| s.to_string()).collect());
            continue;
        }
        let row = if let Some(h) = &header {
            if cols.len() != h.len() {
                continue;
            }
            let col = |en: &str, zh: &str| {
                h.iter()
                    .position(|k| k == en || k == zh)
                    .and_then(|i| cols.get(i).copied())
                    .unwrap_or("")
            };
            let mut row = fact(
                col("metric", "指标"),
                col("value", "数值"),
                col("unit", "单位"),
                col("period", "期间"),
                &format!("{origin}:{}", i + 1),
            );
            if let Some(f) = &mut row {
                f["currency"] = json!(col("currency", "币种"));
                f["entity"] = json!(col("entity", "主体"));
                record_basis(f, col("basis_type", "口径"));
            }
            row
        } else {
            labelled(line, &format!("{origin}:{}", i + 1))
        };
        if let Some(f) = row {
            facts.push(f)
        }
    }
}
fn read_facts(name: &str, path: &Path) -> Result<Vec<Value>> {
    let ext = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    let mut facts = vec![];
    match ext.as_str() {
        "json" => {
            let doc: Value = serde_json::from_reader(fs::File::open(path)?)
                .map_err(|_| bad("公告 JSON 无法解析"))?;
            for (n, r) in doc
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(arr(&doc, "facts"))
                .iter()
                .enumerate()
            {
                let value = r["value"]
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| r["value"].to_string());
                if let Some(mut f) = fact(
                    s(r, "metric"),
                    &value,
                    s(r, "unit"),
                    s(r, "period"),
                    &format!("facts[{n}]"),
                ) {
                    f["currency"] = json!(s(r, "currency"));
                    f["entity"] = json!(s(r, "entity"));
                    record_basis(&mut f, s(r, "basis_type"));
                    facts.push(f)
                }
            }
        }
        "csv" | "tsv" | "txt" | "md" => lines(&fs::read_to_string(path)?, "line", &mut facts),
        "pdf" => pe_agent::visit_pdf_pages(path, |page, text| {
            lines(text, &format!("page={page}"), &mut facts)
        })?,
        "xlsx" => {
            let w = pe_excel::Workbook::open(path)?;
            for sheet in &w.sheet_order {
                let sh = &w.sheets[sheet];
                let mut coords = sh.cells.keys().collect::<Vec<_>>();
                coords.sort();
                for coord in coords {
                    let addr = pe_core::CellRef {
                        sheet: sheet.clone(),
                        coord: *coord,
                    };
                    if let Some(f) = w.fact(&addr) {
                        if f.is_hardcoded {
                            if let Some(n) = f.raw_value.decimal() {
                                if let Some(mut row) = fact(
                                    &f.metric,
                                    &n.to_string(),
                                    unit_name(f.unit),
                                    &f.period.as_ref().map(period_name).unwrap_or_default(),
                                    &addr.to_string(),
                                ) {
                                    row["currency"] = json!(currency_code(f.currency));
                                    row["entity"] = json!(f.entity);
                                    row["basis_type"] = json!(f.basis_type);
                                    row["evidence"] = json!(format!(
                                        "{} {} {:?}",
                                        s(&row, "evidence"),
                                        currency_code(f.currency),
                                        f.basis_type
                                    ));
                                    facts.push(row)
                                }
                            }
                        }
                    }
                }
            }
        }
        _ => return Err(bad("不支持的公告文件类型")),
    }
    Ok(facts)
}
pub fn inventory(
    a: &App,
    p: &str,
    t: &Value,
    state: &Value,
    requested: Option<&str>,
) -> Result<Value> {
    let root = a.project(p)?;
    let docs = materials::list(&root, p)?;
    let names=docs.as_array().into_iter().flatten().filter(|m|m["kind"]=="input"&&m["id"]!=t["targetId"]&&
        s(m,"name")!="analysis-state.json"&&["json","csv","tsv","txt","md","pdf","xlsx"].contains(&s(m,"name").rsplit('.').next().unwrap_or("").to_ascii_lowercase().as_str()))
        .map(|m|json!({"file":m["relPath"],"source":m["relPath"],"name":m["name"],"version":m["version"],"sha256":m["versions"][0]["sha256"]})).collect::<Vec<_>>();
    let selected = requested
        .or(state["model"]["disclosure_file"].as_str())
        .or_else(|| (names.len() == 1).then(|| s(&names[0], "source")));
    let Some(selected) = selected else {
        return Ok(
            json!({"candidates":names,"facts":[],"issues":["请选择公告版本"],"source":null}),
        );
    };
    let id = materials::bound(&root, p, selected)?;
    let rel = format!("uploads/{id}");
    let meta = names
        .iter()
        .find(|m| m["source"] == rel)
        .ok_or_else(|| bad("请选择项目中登记的公告材料"))?;
    let (_, path, _) = materials::blob(&root, p, &id, None)?;
    if tracking_files::hash(&path)? != meta["sha256"] {
        return Err(conflict("公告归档哈希已变化"));
    }
    let facts = read_facts(&id, &path)?;
    let issues = if facts.is_empty() {
        vec!["未提取到可确认的数值事实"]
    } else {
        vec![]
    };
    Ok(
        json!({"source":rel,"materialId":id,"version":meta["version"],"sha256":meta["sha256"],"candidates":names,"facts":facts,"issues":issues}),
    )
}
fn candidate(b: &Value, f: &Value, inv: &Value) -> Option<Value> {
    if b["metric"] != f["metric"] {
        return None;
    }
    let (target, source) = (field(b, "entity").trim(), field(f, "entity").trim());
    if !target.is_empty() && !source.is_empty() && !target.eq_ignore_ascii_case(source) {
        return None;
    }
    let (expected, actual) = (field(b, "period"), field(f, "period"));
    if [b, f].iter().any(|row| {
        matches!(field(row, "basis_type"), "Forecast" | "Assumption")
            || Period::with_basis(field(row, "period")).1 == BasisType::Forecast
    }) {
        return None;
    }
    if !expected.is_empty()
        && (actual.is_empty() || Period::parse(expected) != Period::parse(actual))
    {
        return None;
    }
    let (src, dst) = (field(f, "unit"), field(b, "unit"));
    let from_currency = Currency::parse(&format!("{} {src}", s(f, "currency")));
    let to_currency = Currency::parse(&format!("{} {dst}", s(b, "currency")));
    if from_currency != to_currency {
        return None;
    }
    let n = field(f, "value").parse::<Decimal>().ok()?;
    let input = if src == dst {
        n
    } else {
        Quantity {
            value: n,
            unit: Unit::parse(src),
            currency: from_currency,
        }
        .converted(Unit::parse(dst))?
    };
    let mut row = f.clone();
    row["sheet"] = b["sheet"].clone();
    row["cell"] = b["cell"].clone();
    row["bindingVerified"] = b["verified"].clone();
    row["source"] = inv["source"].clone();
    row["disclosedValue"] = f["value"].clone();
    row["inputUnit"] = json!(dst);
    row["value"] = json!(input.normalize().to_string());
    Some(row)
}
pub fn candidates(inv: &Value, bindings: &[Value]) -> Vec<Value> {
    bindings
        .iter()
        .filter(|b| b["verified"] == true)
        .flat_map(|b| {
            arr(inv, "facts")
                .iter()
                .filter_map(|f| candidate(b, f, inv))
        })
        .collect()
}
// Match only verified cells. Values and locators always come from the pinned
// inventory, never from the client or the research model.
pub fn mapping(inv: &Value, bindings: &[Value], selection: Option<&Value>) -> Result<Vec<Value>> {
    let facts = arr(inv, "facts");
    let mut out = vec![];
    let selected = match selection {
        None => None,
        Some(v) => Some(v.as_array().ok_or_else(|| bad("actuals 须为数组"))?),
    };
    for b in bindings.iter().filter(|b| b["verified"] == true) {
        let chosen = selected.and_then(|list| {
            list.iter()
                .find(|r| r["sheet"] == b["sheet"] && r["cell"] == b["cell"])
        });
        if selected.is_some() && chosen.is_none() {
            continue;
        }
        let candidates = facts
            .iter()
            .filter(|f| chosen.is_none_or(|r| r["factId"] == f["id"]))
            .filter_map(|f| candidate(b, f, inv))
            .collect::<Vec<_>>();
        if let [row] = candidates.as_slice() {
            out.push(row.clone());
        }
    }
    if selected.is_some_and(|list| list.len() != out.len()) {
        return Err(bad("所选披露事实与确认的输入不匹配或存在歧义"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn approval_evidence_carries_only_verified_cell_bindings() -> Result<()> {
        let revenue =
            json!({"sheet":"经营模型","cell":"C6","metric":"收入","unit":"万元","verified":true});
        let mut unchecked = revenue.clone();
        unchecked["cell"] = json!("D6");
        unchecked["verified"] = json!(false);
        let bindings = [revenue, unchecked];
        let inventory = json!({"source":"uploads/disclosure.csv","facts":[
            {"id":"line:2","metric":"收入","unit":"万元","value":"1250"}
        ]});

        let rows = mapping(&inventory, &bindings, None)?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["cell"], "C6");
        assert_eq!(rows[0]["bindingVerified"], true);

        let selection =
            json!([{"sheet":"经营模型","cell":"D6","factId":"line:2","bindingVerified":true}]);
        assert!(mapping(&inventory, &bindings, Some(&selection)).is_err());
        Ok(())
    }

    #[test]
    fn confirmed_candidates_convert_units_and_reject_incompatible_basis() {
        let b = json!({"sheet":"模型","cell":"C7","metric":"毛利率","unit":"ratio","period":"2025","currency":"CNY","verified":true});
        let f = json!({"id":"row1","factId":"row1","metric":"毛利率","unit":"%","period":"2025年","value":"38","currency":"CNY"});
        let inv = json!({"source":"uploads/annual.csv","facts":[f]});
        let mapped = mapping(&inv, std::slice::from_ref(&b), None).unwrap();
        assert_eq!(mapped[0]["value"], "0.38");
        assert_eq!(mapped[0]["disclosedValue"], "38");
        for (key, value) in [("unit", "万元"), ("period", "2024"), ("currency", "USD")] {
            let mut changed = f.clone();
            changed[key] = json!(value);
            assert!(candidate(&b, &changed, &inv).is_none());
        }
        let mut double = inv.clone();
        double["facts"].as_array_mut().unwrap().push(f);
        assert!(mapping(&double, &[b], None).unwrap().is_empty());
    }
}

#[cfg(test)]
#[test]
fn reject_forecast_as_disclosed_actual_even_with_matching_period_and_currency() {
    let b = json!({"sheet":"经营模型","cell":"C6","metric":"收入","period":"2025","unit":"万元","currency":"CNY","verified":true});
    let inv = json!({"source":"uploads/source.xlsx"});
    let mut f = json!({"metric":"收入","value":"1250","period":"2025","unit":"万元","currency":"CNY","basis_type":"Forecast"});
    assert!(candidate(&b, &f, &inv).is_none());
    f["basis_type"] = json!("Actual");
    f["period"] = json!("2025E");
    assert!(candidate(&b, &f, &inv).is_none());
    f["period"] = json!("2025A");
    assert!(candidate(&b, &f, &inv).is_some());
    f["currency"] = json!("");
    assert!(candidate(&b, &f, &inv).is_none());
}
