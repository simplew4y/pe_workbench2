use pe_core::*;
use std::str::FromStr;
fn qty(n: &str, u: Unit, c: Currency) -> Quantity {
    Quantity {
        value: Decimal::from_str(n).unwrap(),
        unit: u,
        currency: c,
    }
}
#[test]
fn financial_dimensions_and_display_rounding() {
    use Currency::*;
    use Unit::*;
    let x = qty("100", YiYuan, Cny);
    assert!(x.equivalent(&qty("10000", BaiWanYuan, Cny)));
    assert!(x.equivalent(&qty("1000000", WanYuan, Cny)));
    assert!(!x.matches_display(&qty("101", YiYuan, Cny), 0));
    assert!(!x.equivalent(&qty("100", WanYuan, Cny)));
    assert!(!x.equivalent(&qty("100", YiYuan, Hkd)));
    assert!(!x.equivalent(&qty("100", PerShare, Cny)));
    let usd = qty("1", PricePerGB, Usd);
    assert!(usd.equivalent(&qty("0.125", PricePerGb, Usd)));
    assert!(!usd.equivalent(&qty("8", PricePerGb, Usd)));
    assert!(qty("0.2", DecimalRatio, Currency::Unknown).equivalent(&qty(
        "20.00",
        Percent,
        Currency::Unknown
    )));
    assert!(qty("0.03975", DecimalRatio, Currency::Unknown)
        .matches_display(&qty("4.0", Percent, Currency::Unknown), 1));
    assert!(!qty("0.039", DecimalRatio, Currency::Unknown)
        .matches_display(&qty("4.0", Percent, Currency::Unknown), 1));
    assert!(!qty("0.2", DecimalRatio, Cny).equivalent(&qty("0.2", Yuan, Cny)));
    assert!(
        !qty("5", PercentagePoints, Currency::Unknown).equivalent(&qty(
            "5",
            Percent,
            Currency::Unknown
        ))
    );
    assert!(qty("1", WanYiYuan, Cny).equivalent(&qty("10000", YiYuan, Cny)));
    assert!(qty("1", YiShares, Currency::Unknown).equivalent(&qty(
        "100",
        BaiWanShares,
        Currency::Unknown
    )));
    assert_eq!(Unit::parse("人民币元/GB"), PricePerGB);
    assert_eq!(Unit::parse("元/Gb"), PricePerGb);
}
#[test]
fn periods_basis_and_currency() {
    use Period::*;
    for s in ["2024年", "FY2024", "2024", "2024A"] {
        assert_eq!(Period::parse(s), Annual(2024))
    }
    for s in ["2024Q1", "2024年第一季度"] {
        assert_eq!(Period::parse(s), Quarter(2024, 1))
    }
    for s in ["2024年第四季", "2024年第4季", "2024年4季度"] {
        assert_eq!(Period::parse(s), Quarter(2024, 4));
    }
    assert_eq!(Period::parse("2024年前三季"), NineMonth(2024));
    assert_eq!(Period::parse("1Q25"), Quarter(2025, 1));
    assert_eq!(Period::parse("2024年上半年"), Half(2024, 1));
    assert_eq!(Period::parse("2024H1"), Half(2024, 1));
    assert_eq!(Period::parse("2024年前三季度"), NineMonth(2024));
    assert!(!Annual(2024).is_same_period(&Quarter(2024, 1)));
    assert!(!Annual(2024).is_same_period(&Half(2024, 1)));
    assert_eq!(Period::parse("2024年2月29日"), Date("2024-02-29".into()));
    assert_eq!(Period::parse("2025-6-1"), Date("2025-06-01".into()));
    for invalid in ["2025年2月29日", "2025-04-31", "2025-00-00", "2Q٢١"] {
        assert!(matches!(Period::parse(invalid), Raw(_)));
    }
    assert_eq!(Unit::parse("万美元"), Unit::WanYuan);
    assert_eq!(Unit::parse("百万港元"), Unit::BaiWanYuan);
    assert_ne!(Period::with_basis("2025E"), Period::with_basis("2025A"));
    assert_eq!(Period::with_basis("2025E").1, BasisType::Forecast);
    for s in ["人民币", "RMB", "cny"] {
        assert_eq!(Currency::parse(s), Currency::Cny)
    }
    for s in ["港元", "港币", "HKD", "HK$"] {
        assert_eq!(Currency::parse(s), Currency::Hkd)
    }
    for s in ["美元", "美金", "USD", "US$"] {
        assert_eq!(Currency::parse(s), Currency::Usd)
    }
    assert!(matches!(Period::parse("2024-06-30"), Date(_)));
    assert!(matches!(Period::parse("2024Q5"), Raw(_)));
}
#[test]
fn address_and_stable_serialization() {
    let r: CellRef = "'O''Brien Sheet'!$B$2".parse().unwrap();
    assert_eq!(r.sheet, "O'Brien Sheet");
    assert_eq!(r.to_string(), "'O''Brien Sheet'!B2");
    assert_eq!(r.to_string().parse::<CellRef>().unwrap(), r);
    for s in ["A1", "XFD1048576", "AA20"] {
        assert_eq!(s.parse::<CellCoord>().unwrap().to_string(), s)
    }
    for s in ["A0", "XFE2", "AAA1048577", "4", "A$-1"] {
        assert!(s.parse::<CellCoord>().is_err())
    }
    assert!("IS!B2:A1".parse::<CellRange>().is_err());
    assert_eq!(
        serde_json::to_string(&r.coord).unwrap(),
        r#"{"row":2,"col":2}"#
    );
    assert_eq!(
        serde_json::from_str::<CellRef>(&serde_json::to_string(&r).unwrap()).unwrap(),
        r
    );
    assert!(!SourceKind::SearchLead.is_authoritative_fact());
    assert!(SourceKind::WorkbookCell.is_authoritative_fact());
}

#[test]
fn deserialization_preserves_coordinate_bounds_and_token_stages() {
    for bad in [r#"{"row":0,"col":1}"#, r#"{"row":1,"col":16385}"#] {
        assert!(serde_json::from_str::<CellCoord>(bad).is_err());
    }
    let mut timing = TurnTiming {
        total_ms: 50,
        first_token_ms: Some(4),
        audit_calls: 2,
        ..Default::default()
    };
    timing.stage_tokens.audit = TokenCount {
        input: 80,
        output: 12,
        cache_read: 16,
    };
    let bytes = serde_json::to_vec(&timing).unwrap();
    assert_eq!(
        serde_json::from_slice::<TurnTiming>(&bytes).unwrap(),
        timing
    );
    assert_eq!(bytes, serde_json::to_vec(&timing).unwrap());
}
