use pe_core::{CellRef, Decimal};
use pe_excel::{fixture::generate_large, Workbook};
use std::io::Cursor;
fn address(s: &str) -> CellRef {
    s.parse().unwrap()
}
fn n(s: &str) -> Decimal {
    s.parse().unwrap()
}
fn value_last_sheet(new_rate: Decimal) -> Decimal {
    let mut prior = Decimal::ZERO;
    for s in 1..=10 {
        let b = Decimal::from(500 + 100 * s);
        let base = b + b + Decimal::from(20);
        let f = base + prior;
        let step = Decimal::ONE + if s == 1 { new_rate } else { n("0.1") };
        // Discount the four end-of-period cashflows by Horner's rule.
        prior = (((b / step + base) / step + f * n("0.1")) / step + f) / step;
    }
    prior
}
#[test]
fn reproducible_50000_cell_model_and_cross_sheet_discount_sensitivity() {
    let mut a = Cursor::new(vec![]);
    let mut b = Cursor::new(vec![]);
    generate_large(&mut a).unwrap();
    generate_large(&mut b).unwrap();
    assert!(a.get_ref() == b.get_ref());
    let w = Workbook::read(a).unwrap();
    assert_eq!(w.sheet_order.len(), 10);
    assert_eq!(w.cell_count(), 50000);
    assert_eq!(w.formula_count(), 5000);
    let target = address("S10!J500");
    let rate = n("0.12");
    let z = w.whatif(&[(address("S1!D2"), rate)], std::slice::from_ref(&target));
    let val = &z.targets[0];
    assert!(val.reliable);
    assert_eq!(z.recalculated_cells, 2800);
    assert!(z.unsupported_formulas.is_empty());
    assert!(z.cycle_cells.is_empty());
    assert!((val.before.unwrap() - value_last_sheet(n("0.1"))).abs() < n("0.00000000001"));
    assert!((val.after.unwrap() - value_last_sheet(rate)).abs() < n("0.00000000001"));
    assert!(val.delta_pct.unwrap() < Decimal::ZERO);
    assert_eq!(w.cell(&target).unwrap().value.decimal(), val.before);
}
