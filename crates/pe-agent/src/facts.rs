//! A project index points to inspectable cells. It never indexes claims
//! extracted from generated text, nor can a lookup replace the original.
use crate::llm::Call;
use pe_core::{MaterialId, Quantity, SourceKind};
use pe_store::Fact;
use std::collections::BTreeMap;

pub(crate) fn from_receipts(
    receipts: &[pe_verify::Receipt],
    materials: &BTreeMap<String, pe_verify::Material>,
) -> Vec<Fact> {
    let mut facts = BTreeMap::new();
    for receipt in receipts {
        let result = &receipt.result;
        let Some(material_version) = result["version"]
            .as_u64()
            .and_then(|v| u32::try_from(v).ok())
        else {
            continue;
        };
        if !result["file"]
            .as_str()
            .and_then(|f| materials.get(f))
            .is_some_and(|m| m.version == material_version && result["sha256"] == m.sha256)
        {
            continue;
        }
        for cell in pe_verify::evidence::source_cells(receipt) {
            let Some(origin) = cell.origin else { continue };
            let Some(period) = cell.period else { continue };
            let source_kind = if origin.page.is_some() {
                SourceKind::PdfTableCell
            } else {
                SourceKind::WorkbookCell
            };
            let fact_id = pe_verify::publish::hash(
                serde_json::json!([cell.file, cell.locator])
                    .to_string()
                    .as_bytes(),
            );
            let fact = Fact {
                fact_id: fact_id.clone(),
                material_id: MaterialId(cell.file),
                material_version,
                locator: cell.locator,
                entity: cell.entity,
                metric: cell.metric,
                period,
                basis_type: cell.basis_type,
                quantity: Quantity {
                    value: cell.value,
                    unit: cell.unit,
                    currency: cell.currency,
                },
                source_kind,
                origin,
            };
            let entry = facts.entry(fact_id).or_insert_with(|| Some(fact.clone()));
            if entry.as_ref() != Some(&fact) {
                *entry = None;
            }
        }
    }
    facts.into_values().flatten().collect()
}

/// Return positions only. No prior value, quotation, answer or expression
/// crosses sessions. The caller must read this version of the source again.
pub(crate) fn locators(
    store: &pe_store::Store,
    project: &pe_core::ProjectId,
    file: &crate::tools::Asset,
    args: &serde_json::Value,
) -> anyhow::Result<serde_json::Value> {
    use serde_json::json;
    let material = MaterialId(file.name.clone());
    let period = args["period"].as_str().map(pe_core::Period::parse);
    anyhow::ensure!(
        !matches!(period, Some(pe_core::Period::Raw(_))),
        "期间格式应为 YYYY、YYYYH1、YYYYQ1 或 YYYY-MM-DD"
    );
    let query = pe_store::FactQuery {
        material: Some(&material),
        metric: args["metric"].as_str().filter(|s| !s.is_empty()),
        entity: args["entity"].as_str().filter(|s| !s.is_empty()),
        period: period.as_ref(),
        basis_type: args
            .get("basis")
            .map(|v| serde_json::from_value(v.clone()))
            .transpose()?,
        limit: Some(41),
        ..Default::default()
    };
    let found = store.query_facts(project, &query)?;
    let truncated = found.len() > 40;
    let facts=found.into_iter().take(40)
        .filter(|x|x.sha256==file.material.sha256 && x.fact.material_version==file.material.version)
        .map(|x|{let f=x.fact;
            json!({"file":file.name,"version":f.material_version,"entity":f.entity,"period":f.period,
                "metric":f.metric,"basis":f.basis_type,"measure":f.origin.measure,"locator":f.locator,"page":f.origin.page})
        }).collect::<Vec<_>>();
    Ok(
        json!({"kind":"locator_index","facts":facts,"truncated":truncated,"note":"仅供定位，请读取当前文件的原页或单元格。"}),
    )
}

pub(crate) struct IndexedRead {
    pub call: Call,
    // Never sent to the model. A successful page read alone is insufficient
    // if the extractor can no longer reproduce the cells on that page.
    expected: Vec<Fact>,
}
impl IndexedRead {
    pub fn confirmed(
        &self,
        read: &[pe_verify::Receipt],
        materials: &BTreeMap<String, pe_verify::Material>,
    ) -> bool {
        let actual = from_receipts(read, materials);
        self.expected.iter().all(|f| actual.contains(f))
    }
}

/// A narrow shortcut for unambiguous lookups on a newly bound document.
/// A miss or unusable re-read falls back to normal material selection.
pub(crate) fn indexed_read(
    store: &pe_store::Store,
    project: &pe_core::ProjectId,
    file: &crate::tools::Asset,
    question: &str,
    period: &pe_core::Period,
) -> anyhow::Result<Option<IndexedRead>> {
    use crate::research::call;
    use serde_json::json;
    let material = MaterialId(file.name.clone());
    let rows = store.query_facts(
        project,
        &pe_store::FactQuery {
            material: Some(&material),
            period: Some(period),
            limit: Some(257),
            ..Default::default()
        },
    )?;
    if rows.len() > 256 {
        return Ok(None);
    }
    let expected: Vec<_> = rows
        .into_iter()
        .filter(|r| {
            r.sha256 == file.material.sha256
                && r.fact.material_version == file.material.version
                && pe_verify::review_packet::single_lookup(question, &r.fact.entity, &r.fact.metric)
                && r.fact.basis_type != pe_core::BasisType::Forecast
        })
        .map(|r| r.fact)
        .collect();
    let Some((row, rest)) = expected.split_first() else {
        return Ok(None);
    };
    let read = if let Some(page) = row.origin.page {
        // More than one column (e.g. amount and YoY) is fine only if
        // the *single page* will recover all of them.
        if rest.iter().any(|r| {
            r.origin.page != Some(page)
                || r.entity != row.entity
                || r.origin.table != row.origin.table
                || r.origin.row != row.origin.row
        }) {
            return Ok(None);
        }
        call(
            "pdf_read",
            json!({"file":file.name,"mode":"page","page":page}),
        )
    } else {
        if !rest.is_empty() {
            return Ok(None);
        }
        call(
            "workbook_query",
            json!({"file":file.name,"mode":"range","address":row.locator}),
        )
    };
    Ok(Some(IndexedRead {
        call: read,
        expected,
    }))
}
