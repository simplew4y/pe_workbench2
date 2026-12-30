use pe_core::{scenario::Scenario, Decimal as D};

fn value(s: &str) -> D {
    s.parse().unwrap()
}
fn base() -> Scenario {
    Scenario::Dcf {
        fcff: D::from(70),
        growth_pct: D::from(8),
        years: 5,
        discount_pct: D::from(11),
        terminal_pct: D::from(4),
        net_debt: D::from(-30),
        shares: D::from(25),
    }
}
#[test]
fn cashflow_and_sensitivity_use_full_precision_and_the_next_period() {
    let demo = base().calculate().unwrap();
    let mut future = 70f64;
    let mut explicit = 0.;
    for i in 1..=5 {
        future *= 1.08;
        explicit += future / 1.11f64.powi(i);
    }
    let tv = future * 1.04 / 0.07;
    let ev = explicit + tv / 1.11f64.powi(5);
    for (k, want) in [
        ("terminal_value", tv),
        ("ev", ev),
        ("equity", ev + 30.),
        ("per_share", (ev + 30.) / 25.),
    ] {
        let got = demo.value(k).unwrap().to_string().parse::<f64>().unwrap();
        assert!((want - got).abs() < 1e-9);
    }
    let s = demo.sensitivity().unwrap();
    assert_eq!(s.values[2][2], demo.value("per_share"));
    assert!(s.values[1][2] > s.values[2][2]);
    assert!(s.values[2][1] < s.values[2][2]);
}
#[test]
fn no_finite_terminal_value_never_looks_like_a_zero_price() {
    let mut s = base();
    if let Scenario::Dcf { terminal_pct, .. } = &mut s {
        *terminal_pct = D::from(10);
    }
    let grid = s.calculate().unwrap().sensitivity().unwrap();
    assert_eq!(grid.values[1][2], None);
    assert_eq!(grid.values[2][4], None);
    assert!(grid.values[2][3].is_some());
    if let Scenario::Dcf { terminal_pct, .. } = &mut s {
        *terminal_pct = D::from(11);
    }
    assert!(s.calculate().is_err());
}
#[test]
fn gross_profit_volume_and_percent_points_are_not_interchangeable() {
    let mut input = Scenario::Margin {
        price: D::from(50),
        unit_cost: D::from(30),
        volume_change_pct: D::from(20),
        price_change_pct: D::from(-10),
        cost_change_pct: D::from(5),
    };
    let a = input.calculate().unwrap();
    assert_eq!(a.value("revenue_change_pct"), Some(D::from(8)));
    assert_eq!(a.value("gross_change_pct"), Some(D::from(-19)));
    assert_eq!(a.value("margin_pct"), Some(D::from(30)));
    assert_eq!(a.value("margin_delta_pp"), Some(D::from(-10)));
    if let Scenario::Margin {
        volume_change_pct, ..
    } = &mut input
    {
        *volume_change_pct = D::from(-100);
    }
    assert!(input.calculate().unwrap().value("margin_pct").is_none());
    if let Scenario::Margin { unit_cost, .. } = &mut input {
        *unit_cost = D::from(60);
    }
    assert!(input
        .calculate()
        .unwrap()
        .value("gross_change_pct")
        .is_none());
}
#[test]
fn portfolio_endpoints_and_fractional_weights() {
    let mut s = Scenario::Portfolio {
        weight_a_pct: D::from(40),
        return_a_pct: D::from(15),
        return_b_pct: D::from(5),
        volatility_a_pct: D::from(30),
        volatility_b_pct: D::from(20),
        correlation: D::NEGATIVE_ONE,
    };
    let low = s.calculate().unwrap();
    assert_eq!(low.value("volatility_pct"), Some(D::ZERO));
    assert_eq!(low.value("return_pct"), Some(D::from(9)));
    assert_eq!(low.sensitivity().unwrap().values[2][1], None);
    if let Scenario::Portfolio { correlation, .. } = &mut s {
        *correlation = D::ONE;
    }
    assert_eq!(
        s.calculate().unwrap().value("volatility_pct"),
        Some(D::from(24))
    );
    if let Scenario::Portfolio {
        correlation,
        weight_a_pct,
        ..
    } = &mut s
    {
        *correlation = value("0.25");
        *weight_a_pct = value("25.5");
    }
    let c = s.calculate().unwrap();
    assert_eq!(c.value("return_pct"), Some(value("7.55")));
    assert_eq!(
        c.sensitivity().unwrap().values[2][2],
        c.value("volatility_pct")
    );
}
#[test]
fn invalid_or_ambiguous_inputs_are_refused_without_rounding_overflow() {
    let mut s = base();
    if let Scenario::Dcf { growth_pct, .. } = &mut s {
        *growth_pct = D::MAX;
    }
    assert!(s.calculate().is_err());
    let input = serde_json::json!({"kind":"margin","price":"26","unit_cost":"3.50","volume_change_pct":-7,"price_change_pct":"2","cost_change_pct":1.25});
    let parsed = serde_json::from_value::<Scenario>(input.clone()).unwrap();
    assert_eq!(
        parsed.calculate().unwrap().value("price"),
        Some(value("26.52"))
    );
    let mut bad = input;
    bad["currency"] = serde_json::json!("USD");
    assert!(serde_json::from_value::<Scenario>(bad).is_err());
}

#[test]
fn expansion_can_reduce_effective_output_and_impossible_thresholds_are_flagged() {
    let mut s = Scenario::Capacity {
        capacity_change_pct: D::from(10),
        old_utilization_pct: D::from(90),
        utilization_pct: D::from(60),
        old_yield_pct: D::from(90),
        yield_pct: D::from(95),
    };
    let calc = s.calculate().unwrap();
    assert_eq!(calc.value("old_output"), Some(D::from(81)));
    assert_eq!(calc.value("new_output"), Some(value("62.7")));
    assert_eq!(
        calc.value("output_change_pct").unwrap().round_dp(2),
        value("-22.59")
    );
    assert!(calc.value("required_yield_pct").unwrap() > D::ONE_HUNDRED);
    assert!(!calc.warnings.is_empty());
    assert_eq!(
        calc.sensitivity().unwrap().values[2][2],
        calc.value("output_change_pct")
    );
    if let Scenario::Capacity { old_yield_pct, .. } = &mut s {
        *old_yield_pct = D::ZERO;
    }
    assert_eq!(s.calculate().unwrap().value("output_change_pct"), None);
    if let Scenario::Capacity {
        utilization_pct, ..
    } = &mut s
    {
        *utilization_pct = D::from(101);
    }
    assert!(s.calculate().is_err());
}
