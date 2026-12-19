use pe_core::{CellRef, Decimal};
use pe_excel::{
    eval::{evaluate, Failure},
    formula::parse,
    Value,
};
fn d(s: &str) -> Decimal {
    s.parse().unwrap()
}
fn result(s: &str) -> Result<Value, Failure> {
    evaluate(&parse(s).unwrap(), "IS", &|r: &CellRef| {
        let v = match (r.sheet.as_str(), r.coord.col, r.coord.row) {
            ("IS", 1, 1..=3) => Value::Number(Decimal::from(r.coord.row * 10)),
            ("IS", 2, 1 | 3) => Value::Text("东".into()),
            ("IS", 2, 2) => Value::Text("西".into()),
            ("IS", 3, 1..=3) => Value::Number(Decimal::from(r.coord.row)),
            ("IS", 4, 1) => Value::Number(d("-100")),
            ("IS", 4, 2) => Value::Number(d("60")),
            ("IS", 4, 3) => Value::Number(d("60")),
            ("Income Statement", 2, 2) => Value::Number(d("100")),
            _ => Value::Blank,
        };
        Ok(v)
    })
}
#[test]
fn arithmetic_logic_and_lazy_errors() {
    for (s, want) in [
        ("1+2*3^2", "19"),
        ("20%*'Income Statement'!$B$2", "20"),
        ("ABS(-2)", "2"),
        ("ROUND(2.345,2)", "2.35"),
        ("ROUNDUP(-2.341,2)", "-2.35"),
        ("ROUNDDOWN(-2.349,2)", "-2.34"),
        ("ROUND(149,-1)", "150"),
        ("INT(-2.1)", "-3"),
        ("IF(5<>4,2,1/0)", "2"),
        ("IFS(1>2,1/0,2>=2,5)", "5"),
        ("IFERROR(1/0,3)", "3"),
        ("IF(AND(2<3,OR(FALSE,TRUE),NOT(FALSE)),4,9)", "4"),
        ("POWER(2,3)", "8"),
        ("SQRT(16)", "4"),
        ("1e-2+0.09", "0.1"),
    ] {
        assert_eq!(result(s).unwrap(), Value::Number(d(want)), "{s}")
    }
    assert_eq!(
        result(r#""a""b"&"c""#).unwrap(),
        Value::Text("a\"bc".into())
    );
    assert_eq!(result("1<=1").unwrap(), Value::Bool(true));
    assert!(result("IFERROR(WHATEVER(2),5)").is_err());
    assert!((result("LN(EXP(1))").unwrap().decimal().unwrap() - d("1")).abs() < d("0.0000000001"));
}
#[test]
fn aggregations_lookups_and_finance() {
    for (s, want) in [
        ("SUM(A1:A3)", "60"),
        ("AVERAGE(A1:A3)", "20"),
        ("MIN(A1:A3)", "10"),
        ("MAX(A1:A3)", "30"),
        ("COUNT(A1:B3)", "3"),
        ("COUNTA(A1:B3)", "6"),
        ("PRODUCT(C1:C3)", "6"),
        ("SUMPRODUCT(A1:A3,C1:C3)", "140"),
        ("SUMIF(B1:B3,\"东\",A1:A3)", "40"),
        ("COUNTIF(A1:A3,\">=20\")", "2"),
        ("COUNTIF(B1:B3,\"?标*\")", "0"),
        ("SUMIFS(A1:A3,B1:B3,\"东\",C1:C3,\">1\")", "30"),
        ("INDEX(A1:C3,2,1)", "20"),
        ("MATCH(20,A1:A3,0)", "2"),
        ("MATCH(28,A1:A3,1)", "2"),
        ("INDEX(A1:A3,MATCH(\"西\",B1:B3,0))", "20"),
        ("VLOOKUP(20,A1:C3,3,FALSE)", "2"),
        ("VLOOKUP(25,A1:C3,3,TRUE)", "2"),
    ] {
        assert_eq!(result(s).unwrap(), Value::Number(d(want)), "{s}")
    }
    let npv = result("NPV(10%,D2:D3)").unwrap().decimal().unwrap();
    assert!((npv - d("104.13223140495868")).abs() < d("0.00000000001"));
    let irr = result("IRR(D1:D3)").unwrap().decimal().unwrap();
    assert!((irr - d("0.1306623862918075")).abs() < d("0.00000000001"));
    for f in [
        "MATCH(99,A1:A3,0)",
        "INDEX(A1:B2,5,1)",
        "IRR(A1:A3)",
        "SQRT(-1)",
        "LN(0)",
        "SUMIFS(A1:A3,B1:B2,\"东\")",
    ] {
        assert!(result(f).is_err(), "{f}")
    }
}

#[test]
fn normal_distribution_functions() {
    for (expr, expected) in [
        ("NORMSDIST(0)", "0.5"),
        ("NORMSDIST(-1)", "0.158655253931457"),
        ("NORM.S.DIST(2,TRUE)", "0.977249868051821"),
        ("NORM.S.DIST(0,FALSE)", "0.398942280401433"),
    ] {
        assert!(
            (result(expr).unwrap().decimal().unwrap() - d(expected)).abs() < d("0.00000000001")
        );
    }
    assert!(result("NORMSDIST()").is_err());
}

#[test]
fn approximate_search_skips_padding_and_retains_original_row_numbers() {
    for (formula, expected) in [
        ("VLOOKUP(25,A1:C8,3)", "2"),
        ("MATCH(20,A1:A8,1)", "2"),
        ("VLOOKUP(100,A1:C8,3,TRUE)", "3"),
        ("VLOOKUP(20,A1:C8,3,FALSE)", "2"),
    ] {
        assert_eq!(result(formula).unwrap().decimal(), Some(d(expected)));
    }
    let lookup = |s: &str| {
        evaluate(&parse(s).unwrap(), "IS", &|r| {
            Ok(match (r.coord.row, r.coord.col) {
                (1, 1) => Value::Text("A".into()),
                (3, 1) => Value::Text("D".into()),
                (5, 1) => Value::Text("K".into()),
                (r, 2) => Value::Number(Decimal::from(r)),
                _ => Value::Blank,
            })
        })
    };
    assert_eq!(
        lookup(r#"VLOOKUP("Delta",A1:B8,2)"#).unwrap().decimal(),
        Some(d("3"))
    );
    assert_eq!(
        lookup(r#"MATCH("K",A1:A8,1)"#).unwrap().decimal(),
        Some(d("5"))
    );
    assert!(matches!(
        lookup(r#"MATCH("A",A6:A8,1)"#),
        Err(Failure::Excel(_))
    ));
    assert!(matches!(
        lookup(r#"MATCH("Delta",A1:A8,0)"#),
        Err(Failure::Excel(_))
    ));
}

#[test]
fn logarithms_support_growth_decomposition_and_reject_invalid_bases() {
    for (expr, expected) in [
        ("LOG(1000)", "3"),
        ("LOG10(0.01)", "-2"),
        ("LOG(32,2)", "5"),
        ("LOG(4,0.5)", "-2"),
        ("LOG(2)/LOG(4)", "0.5"),
        ("LOG(A1)", "1"),
    ] {
        let actual = result(expr).unwrap().decimal().unwrap();
        assert!(
            (actual - d(expected)).abs() < d("0.0000000001"),
            "{expr} = {actual}"
        );
    }
    for expr in ["LOG(-1)", "LOG10(0)", "LOG(5,-3)", "LOG(5,1)", "LOG10(3,4)"] {
        assert!(matches!(result(expr), Err(Failure::Excel(_))), "{expr}");
    }
}
