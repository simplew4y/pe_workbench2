//! The only promotion path from original tool output to reusable facts.
//! No labels or dates are extracted from answer prose here.
use super::{field, simple, valid_receipt};
use crate::{Fact, FactKind, Receipt};
use pe_core::{BasisType, CellOrigin, CellRef, Currency, Decimal, Measure, Period, Unit};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct TableCell {
    entity: String,
    metric: String,
    period: Period,
    unit: Unit,
    currency: Currency,
    value: Decimal,
    #[serde(flatten)]
    origin: CellOrigin,
}

fn promote(f: &mut Fact, origin: CellOrigin) {
    if !f.entity.trim().is_empty()
        && !f.metric.trim().is_empty()
        && f.period
            .as_ref()
            .is_some_and(|p| origin.has_axes(&f.metric, p))
        && !matches!(f.basis_type, BasisType::Assumption | BasisType::Forecast)
        && !f.hypothetical
        && origin.matches(&f.locator, f.unit, f.value)
    {
        f.kind = FactKind::RootFact;
        f.origin = Some(origin);
    }
}

fn pdf_cell(t: &Receipt, cell: &Value) -> Option<Fact> {
    let v = &t.result;
    let c = TableCell::deserialize(cell).ok()?;
    let page = c.origin.page?;
    if t.args["file"] != v["file"]
        || t.args["page"] != page
        || v["page"] != page
        || !matches!(t.args["mode"].as_str(), Some("page" | "tables"))
        || !v["nextOffset"].is_null()
        || t.args["offset"].as_u64().unwrap_or(0) != 0
        || v["text_unavailable"] == true
        || v["layout_error"].is_string()
        || field(v, "text").trim().is_empty()
    {
        return None;
    }
    let mut f = simple(
        c.value,
        c.unit,
        field(v, "file"),
        &c.origin.pdf_locator()?,
        &c.metric,
    );
    f.period = Some(c.period);
    f.entity = c.entity;
    f.column = c.origin.headers.join(" / ");
    f.currency = c.currency;
    f.basis_type = BasisType::Actual;
    promote(&mut f, c.origin);
    (f.kind == FactKind::RootFact).then_some(f)
}

pub(super) fn workbook_cell(file: &str, c: &Value) -> Option<Fact> {
    let loc = field(c, "cell");
    let addr = loc.parse::<CellRef>().ok()?;
    if c["reliable"] == false || c["formula"].is_string() && c["reliable"] != true {
        return None;
    }
    let unit = Unit::deserialize(&c["unit"]).unwrap_or_default();
    let mut f = simple(
        field(c, "value").parse().ok()?,
        unit,
        file,
        loc,
        field(c, "metric"),
    );
    f.period = Period::deserialize(&c["period"]).ok();
    f.entity = field(c, "entity").into();
    f.basis_type = BasisType::deserialize(&c["basis_type"]).unwrap_or_default();
    f.currency = Currency::deserialize(&c["currency"]).unwrap_or_default();
    f.hypothetical = f.basis_type == BasisType::Assumption;
    let header = field(c, "column_header");
    f.column = header.into();
    // Formula outputs are usable for a local check, never raw observations.
    if let Some(measure) = Measure::from_unit(unit).filter(|_| c["formula"].is_null()) {
        let origin = CellOrigin {
            page: None,
            report_period: None,
            table: addr.sheet,
            row: addr.coord.row,
            col: addr.coord.col,
            row_label: c["row_label"].as_str().unwrap_or(&f.metric).to_owned(),
            headers: vec![header.to_owned()],
            measure,
            raw_text: field(c, "value").into(),
            bbox: None,
        };
        promote(&mut f, origin);
    }
    Some(f)
}

/// Read-only cells from original files. The caller binds the receipt to the
/// current project and file version before using or persisting any of these.
pub fn source_cells(t: &Receipt) -> Vec<Fact> {
    let v = &t.result;
    let file = field(v, "file");
    if !valid_receipt(t)
        || file.is_empty()
        || v["truncated"] == true
        || t.args["file"].is_string() && t.args["file"] != file
    {
        return vec![];
    }
    match t.name.as_str() {
        "pdf_read" => v["table_cells"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| pdf_cell(t, c))
            .collect(),
        "workbook_query" | "workbook_trace" => v["cells"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| workbook_cell(file, c))
            .filter(|f| f.kind == FactKind::RootFact)
            .collect(),
        _ => vec![],
    }
}
