use crate::formula::{rectangle, Atom, Expr, Op};
use pe_core::{CellCoord, CellRef, Decimal};
use rust_decimal::{prelude::ToPrimitive, MathematicalOps, RoundingStrategy};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
pub enum Value {
    Number(Decimal),
    Text(String),
    Bool(bool),
    Error(String),
    #[default]
    Blank,
}
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
    Excel(String),
    Unreliable(String),
}
type Res<T> = Result<T, Failure>;
fn err(s: &str) -> Failure {
    Failure::Excel(s.into())
}
fn checked(n: Option<Decimal>) -> Res<Decimal> {
    n.ok_or_else(|| err("#NUM!"))
}
impl Value {
    pub fn text(&self) -> String {
        match self {
            Self::Number(d) => d.normalize().to_string(),
            Self::Text(t) | Self::Error(t) => t.clone(),
            Self::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
            Self::Blank => String::new(),
        }
    }
    pub fn decimal(&self) -> Option<Decimal> {
        if let Self::Number(d) = self {
            Some(*d)
        } else {
            None
        }
    }
    fn number(&self) -> Res<Decimal> {
        match self {
            Self::Number(n) => Ok(*n),
            Self::Bool(b) => Ok(Decimal::from(u8::from(*b))),
            Self::Blank => Ok(Decimal::ZERO),
            Self::Text(x) => x.parse().map_err(|_| err("#VALUE!")),
            Self::Error(e) => Err(err(e)),
        }
    }
    fn truth(&self) -> Res<bool> {
        match self {
            Self::Text(s) if s.eq_ignore_ascii_case("TRUE") => Ok(true),
            Self::Text(s) if s.eq_ignore_ascii_case("FALSE") => Ok(false),
            v => Ok(!v.number()?.is_zero()),
        }
    }
    fn rank(&self) -> u8 {
        match self {
            Self::Blank | Self::Number(_) => 0,
            Self::Text(_) => 1,
            Self::Bool(_) => 2,
            Self::Error(_) => 3,
        }
    }
}
fn cmp(a: &Value, b: &Value) -> Res<Ordering> {
    use Value::*;
    Ok(match (a, b) {
        (Error(e), _) | (_, Error(e)) => return Err(err(e)),
        (Blank, Text(y)) => String::new().cmp(&y.to_uppercase()),
        (Text(x), Blank) => x.to_uppercase().cmp(&String::new()),
        (Bool(x), Bool(y)) => x.cmp(y),
        (Text(x), Text(y)) => x.to_uppercase().cmp(&y.to_uppercase()),
        (Number(_) | Blank, Number(_) | Blank) => a.number()?.cmp(&b.number()?),
        _ => a.rank().cmp(&b.rank()),
    })
}
fn exact_i(v: &Value) -> Res<i32> {
    let n = v.number()?;
    if !n.fract().is_zero() {
        return Err(err("#VALUE!"));
    }
    n.to_i32().ok_or_else(|| err("#NUM!"))
}
fn index1(v: &Value) -> Res<usize> {
    let n = exact_i(v)?;
    usize::try_from(n)
        .ok()
        .and_then(|i| i.checked_sub(1))
        .ok_or_else(|| err("#REF!"))
}
#[derive(Debug)]
struct Grid {
    rows: usize,
    cols: usize,
    cells: Vec<Value>,
    literal: bool,
}
impl Grid {
    fn single(v: Value, literal: bool) -> Self {
        Self {
            rows: 1,
            cols: 1,
            cells: vec![v],
            literal,
        }
    }
    fn scalar(&self) -> Res<&Value> {
        if self.cells.len() != 1 {
            return Err(err("#VALUE!"));
        }
        Ok(&self.cells[0])
    }
}
pub fn supported(n: &str) -> bool {
    matches!(
        n,
        "SUM"
            | "AVERAGE"
            | "MIN"
            | "MAX"
            | "COUNT"
            | "COUNTA"
            | "ABS"
            | "ROUND"
            | "ROUNDUP"
            | "ROUNDDOWN"
            | "INT"
            | "IF"
            | "IFS"
            | "IFERROR"
            | "AND"
            | "OR"
            | "NOT"
            | "SUMIF"
            | "SUMIFS"
            | "COUNTIF"
            | "INDEX"
            | "MATCH"
            | "VLOOKUP"
            | "NPV"
            | "IRR"
            | "POWER"
            | "LN"
            | "LOG"
            | "LOG10"
            | "EXP"
            | "SQRT"
            | "PRODUCT"
            | "NORMSDIST"
            | "NORM.S.DIST"
            | "SUMPRODUCT"
    )
}
pub fn evaluate(x: &Expr, sheet: &str, get: &impl Fn(&CellRef) -> Res<Value>) -> Res<Value> {
    run(x, sheet, get)?.scalar().cloned()
}
fn run(x: &Expr, sheet: &str, get: &impl Fn(&CellRef) -> Res<Value>) -> Res<Grid> {
    let value = match x {
        Expr::Literal(a) => match a {
            Atom::Text(s) => Value::Text(s.clone()),
            Atom::Number(n) => Value::Number(*n),
            Atom::Bool(b) => Value::Bool(*b),
            Atom::Blank => Value::Blank,
            Atom::Error(e) => return Err(err(e)),
        },
        Expr::Ref(a) => return Ok(Grid::single(get(&a.resolve(sheet))?, false)),
        Expr::Range(a, b) => {
            let (sn, l, h) = rectangle(a, b, sheet).map_err(Failure::Unreliable)?;
            let rows = (h.row - l.row + 1) as usize;
            let cols = (h.col - l.col + 1) as usize;
            let mut cells = Vec::with_capacity(rows * cols);
            for row in l.row..=h.row {
                for col in l.col..=h.col {
                    cells.push(get(&CellRef {
                        sheet: sn.clone(),
                        coord: CellCoord { row, col },
                    })?);
                }
            }
            return Ok(Grid {
                rows,
                cols,
                cells,
                literal: false,
            });
        }
        Expr::Percent(e) => Value::Number(checked(
            evaluate(e, sheet, get)?
                .number()?
                .checked_div(Decimal::ONE_HUNDRED),
        )?),
        Expr::Unary(neg, e) => {
            let n = evaluate(e, sheet, get)?.number()?;
            Value::Number(if *neg { -n } else { n })
        }
        Expr::Binary(op, a, b) => {
            let a = evaluate(a, sheet, get)?;
            let b = evaluate(b, sheet, get)?;
            binary(*op, &a, &b)?
        }
        Expr::Call(n, args) => {
            let ev = |i: usize| -> Res<Value> {
                evaluate(args.get(i).ok_or_else(|| err("#VALUE!"))?, sheet, get)
            };
            match n.as_str() {
                "IF" if (2..=3).contains(&args.len()) => {
                    if ev(0)?.truth()? {
                        ev(1)?
                    } else if args.len() == 3 {
                        ev(2)?
                    } else {
                        Value::Bool(false)
                    }
                }
                "IFS" if args.len() >= 2 && args.len().is_multiple_of(2) => {
                    let mut chosen = None;
                    for i in (0..args.len()).step_by(2) {
                        if ev(i)?.truth()? {
                            chosen = Some(i + 1);
                            break;
                        }
                    }
                    ev(chosen.ok_or_else(|| err("#N/A"))?)?
                }
                "IFERROR" if args.len() == 2 => match ev(0) {
                    Ok(Value::Error(_)) | Err(Failure::Excel(_)) => ev(1)?,
                    other => other?,
                },
                _ => {
                    if !supported(n) {
                        return Err(Failure::Unreliable(n.clone()));
                    }
                    let a = args
                        .iter()
                        .map(|e| run(e, sheet, get))
                        .collect::<Res<Vec<_>>>()?;
                    function(n, &a)?
                }
            }
        }
    };
    Ok(Grid::single(value, matches!(x, Expr::Literal(_))))
}
fn binary(op: Op, a: &Value, b: &Value) -> Res<Value> {
    use Op::*;
    if let Value::Error(e) = a {
        return Err(err(e));
    }
    if let Value::Error(e) = b {
        return Err(err(e));
    }
    if op == Concat {
        return Ok(Value::Text(format!("{}{}", a.text(), b.text())));
    }
    if matches!(op, Eq | Ne | Lt | Le | Gt | Ge) {
        let o = cmp(a, b)?;
        return Ok(Value::Bool(match op {
            Eq => o.is_eq(),
            Ne => o.is_ne(),
            Lt => o.is_lt(),
            Le => o.is_le(),
            Gt => o.is_gt(),
            _ => o.is_ge(),
        }));
    }
    let (a, b) = (a.number()?, b.number()?);
    Ok(Value::Number(checked(match op {
        Add => a.checked_add(b),
        Sub => a.checked_sub(b),
        Mul => a.checked_mul(b),
        Div if b.is_zero() => return Err(err("#DIV/0!")),
        Div => a.checked_div(b),
        Pow => a.checked_powd(b),
        _ => unreachable!(),
    })?))
}
fn numbers(gs: &[Grid]) -> Res<Vec<Decimal>> {
    let mut nums = Vec::new();
    for g in gs {
        for v in &g.cells {
            match v {
                Value::Number(n) => nums.push(*n),
                Value::Error(e) => return Err(err(e)),
                Value::Bool(_) | Value::Text(_) if g.literal => nums.push(v.number()?),
                _ => {}
            }
        }
    }
    Ok(nums)
}
fn sum(xs: impl IntoIterator<Item = Decimal>) -> Res<Decimal> {
    xs.into_iter()
        .try_fold(Decimal::ZERO, |a, b| checked(a.checked_add(b)))
}
fn equal_pattern(pattern: &str, text: &str) -> bool {
    let chars: Vec<_> = text.to_uppercase().chars().collect();
    let mut dp = vec![false; chars.len() + 1];
    dp[0] = true;
    let upper = pattern.to_uppercase();
    let mut pat = upper.chars();
    while let Some(c) = pat.next() {
        if c == '*' {
            for i in 1..dp.len() {
                dp[i] |= dp[i - 1]
            }
        } else {
            let escaped = c == '~';
            let token = if escaped {
                pat.next().unwrap_or('~')
            } else {
                c
            };
            for i in (1..dp.len()).rev() {
                dp[i] = dp[i - 1] && (token == chars[i - 1] || (!escaped && token == '?'))
            }
            dp[0] = false
        }
    }
    dp[chars.len()]
}
fn criterion(v: &Value, c: &Value) -> Res<bool> {
    let Value::Text(s) = c else {
        return Ok(cmp(v, c)?.is_eq());
    };
    let (op, tail) = ["<>", ">=", "<=", ">", "<", "="]
        .into_iter()
        .find_map(|op| s.strip_prefix(op).map(|t| (op, t)))
        .unwrap_or(("=", s));
    let rhs = if let Ok(n) = tail.parse::<Decimal>() {
        Value::Number(n)
    } else if tail.eq_ignore_ascii_case("true") || tail.eq_ignore_ascii_case("false") {
        Value::Bool(tail.eq_ignore_ascii_case("true"))
    } else {
        Value::Text(tail.into())
    };
    if matches!(op, "=" | "<>") && matches!(rhs, Value::Text(_)) {
        return Ok(equal_pattern(tail, &v.text()) ^ (op == "<>"));
    }
    let number_text;
    let value = if matches!(rhs, Value::Number(_)) {
        if let Value::Text(t) = v {
            if let Ok(n) = t.parse::<Decimal>() {
                number_text = Value::Number(n);
                &number_text
            } else {
                return Ok(false);
            }
        } else {
            v
        }
    } else {
        v
    };
    let o = cmp(value, &rhs)?;
    Ok(match op {
        "<>" => o.is_ne(),
        ">=" => o.is_ge(),
        "<=" => o.is_le(),
        ">" => o.is_gt(),
        "<" => o.is_lt(),
        _ => o.is_eq(),
    })
}
fn lookup(hay: &[Value], needle: &Value, mode: i32) -> Res<usize> {
    let mut best = None;
    for (i, v) in hay.iter().enumerate() {
        // Padding at the end of a table is not an approximate match.
        // Keep original indices so a gap never shifts the returned row.
        if mode != 0 && matches!(v, Value::Blank) {
            continue;
        }
        if mode == 0 && matches!((needle, v), (Value::Text(_), Value::Text(_))) {
            if equal_pattern(&needle.text(), &v.text()) {
                return Ok(i);
            }
            continue;
        }
        let o = cmp(v, needle)?;
        if mode == 0 && o.is_eq() {
            return Ok(i);
        }
        if (mode > 0 && o.is_le()) || (mode < 0 && o.is_ge()) {
            best = Some(i)
        }
    }
    best.ok_or_else(|| err("#N/A"))
}
fn finance_npv(rate: Decimal, flow: &[Decimal], at_zero: bool) -> Res<Decimal> {
    let step = checked(Decimal::ONE.checked_add(rate))?;
    let mut discount = if at_zero { Decimal::ONE } else { step };
    let mut total = Decimal::ZERO;
    for (i, n) in flow.iter().enumerate() {
        total = checked(total.checked_add(checked(n.checked_div(discount))?))?;
        if i + 1 < flow.len() {
            discount = checked(discount.checked_mul(step))?
        }
    }
    Ok(total)
}
fn irr(cf: &[Decimal], guess: Decimal) -> Res<Decimal> {
    if !cf.iter().any(Decimal::is_sign_negative)
        || !cf.iter().any(|v| *v > Decimal::ZERO)
        || guess <= -Decimal::ONE
    {
        return Err(err("#NUM!"));
    }
    let mut r = guess;
    let eps = Decimal::new(1, 15);
    for _ in 0..100 {
        let val = finance_npv(r, cf, true)?;
        if val.is_zero() {
            return Ok(r);
        }
        let base = checked(Decimal::ONE.checked_add(r))?;
        let mut disc = base;
        let mut slope = Decimal::ZERO;
        for (i, v) in cf.iter().enumerate().skip(1) {
            disc = checked(disc.checked_mul(base))?;
            let term = checked(checked(v.checked_mul(Decimal::from(i)))?.checked_div(disc))?;
            slope = checked(slope.checked_sub(term))?
        }
        let next = checked(r.checked_sub(checked(val.checked_div(slope))?))?;
        if next <= -Decimal::ONE {
            return Err(err("#NUM!"));
        }
        if (next - r).abs() < eps {
            return Ok(next);
        }
        r = next;
    }
    Err(err("#NUM!"))
}
fn function(n: &str, a: &[Grid]) -> Res<Value> {
    use Value::{Bool, Number};
    let v = |i: usize| a.get(i).ok_or_else(|| err("#VALUE!"))?.scalar();
    let num = |i| v(i)?.number();
    let arity = |lo, hi| {
        if (lo..=hi).contains(&a.len()) {
            Ok(())
        } else {
            Err(err("#VALUE!"))
        }
    };
    match n {
        "NORMSDIST" | "NORM.S.DIST" => {
            let modern = n == "NORM.S.DIST";
            let length = if modern { 2 } else { 1 };
            arity(length, length)?;
            let x = num(0)?.to_f64().ok_or_else(|| err("#NUM!"))?;
            let density = (-0.5 * x * x).exp() / (2.0 * std::f64::consts::PI).sqrt();
            let probability = if modern && !v(1)?.truth()? {
                density
            } else if x.abs() >= 8.3 {
                if x > 0.0 {
                    1.0
                } else {
                    0.0
                }
            } else {
                // Marsaglia's expansion of the integral divided by the density.
                let mut term = x;
                let mut sum = x;
                for divisor in (3..=511).step_by(2) {
                    term *= x * x / f64::from(divisor);
                    let next = sum + term;
                    if next == sum {
                        break;
                    }
                    sum = next;
                }
                (0.5 + density * sum).clamp(0.0, 1.0)
            };
            Ok(Number(
                Decimal::try_from(probability).map_err(|_| err("#NUM!"))?,
            ))
        }
        "COUNT" | "COUNTA" => {
            arity(1, usize::MAX)?;
            let k = a
                .iter()
                .map(|g| {
                    g.cells
                        .iter()
                        .filter(|v| {
                            if n == "COUNTA" {
                                !matches!(v, Value::Blank)
                            } else {
                                matches!(v, Number(_))
                                    || (g.literal
                                        && !matches!(v, Value::Blank)
                                        && v.number().is_ok())
                            }
                        })
                        .count()
                })
                .sum::<usize>();
            Ok(Number(Decimal::from(k)))
        }
        "SUM" | "AVERAGE" | "MIN" | "MAX" | "PRODUCT" => {
            arity(1, usize::MAX)?;
            let ns = numbers(a)?;
            let k = Decimal::from(ns.len());
            let x = match n {
                "SUM" => sum(ns)?,
                "AVERAGE" if k.is_zero() => return Err(err("#DIV/0!")),
                "AVERAGE" => checked(sum(ns)?.checked_div(k))?,
                "MIN" => ns.into_iter().min().unwrap_or_default(),
                "MAX" => ns.into_iter().max().unwrap_or_default(),
                "PRODUCT" if ns.is_empty() => Decimal::ZERO,
                _ => ns
                    .into_iter()
                    .try_fold(Decimal::ONE, |x, y| checked(x.checked_mul(y)))?,
            };
            Ok(Number(x))
        }
        "ABS" | "INT" | "SQRT" | "LN" | "EXP" => {
            arity(1, 1)?;
            let x = num(0)?;
            Ok(Number(match n {
                "ABS" => x.abs(),
                "INT" => x.floor(),
                "SQRT" => checked(x.sqrt())?,
                "LN" => checked(x.checked_ln())?,
                _ => checked(x.checked_exp())?,
            }))
        }
        "LOG" | "LOG10" => {
            arity(1, if n == "LOG10" { 1 } else { 2 })?;
            let value = num(0)?;
            let base = if a.len() == 1 { Decimal::TEN } else { num(1)? };
            if value <= Decimal::ZERO || base <= Decimal::ZERO {
                return Err(err("#NUM!"));
            }
            if base == Decimal::ONE {
                return Err(err("#DIV/0!"));
            }
            let log = checked(value.checked_log10())?;
            if base == Decimal::TEN {
                return Ok(Number(log));
            }
            Ok(Number(checked(
                log.checked_div(checked(base.checked_log10())?),
            )?))
        }
        "POWER" => {
            arity(2, 2)?;
            Ok(Number(checked(num(0)?.checked_powd(num(1)?))?))
        }
        "ROUND" | "ROUNDUP" | "ROUNDDOWN" => {
            arity(2, 2)?;
            let k = exact_i(v(1)?)?;
            let strategy = match n {
                "ROUNDUP" => RoundingStrategy::AwayFromZero,
                "ROUNDDOWN" => RoundingStrategy::ToZero,
                _ => RoundingStrategy::MidpointAwayFromZero,
            };
            let x = num(0)?;
            let result = if k >= 0 {
                x.round_dp_with_strategy((k as u32).min(28), strategy)
            } else {
                let m = checked(Decimal::TEN.checked_powu(k.unsigned_abs().into()))?;
                checked(
                    checked(x.checked_div(m))?
                        .round_dp_with_strategy(0, strategy)
                        .checked_mul(m),
                )?
            };
            Ok(Number(result))
        }
        "AND" | "OR" => {
            arity(1, usize::MAX)?;
            let mut result = n == "AND";
            let mut found = false;
            for g in a {
                for x in &g.cells {
                    if !g.literal && matches!(x, Value::Blank | Value::Text(_)) {
                        continue;
                    }
                    let t = x.truth()?;
                    found = true;
                    if n == "AND" {
                        result &= t
                    } else {
                        result |= t
                    }
                }
            }
            if !found {
                return Err(err("#VALUE!"));
            }
            Ok(Bool(result))
        }
        "NOT" => {
            arity(1, 1)?;
            Ok(Bool(!v(0)?.truth()?))
        }
        "SUMIF" | "SUMIFS" | "COUNTIF" => {
            let multi = n == "SUMIFS";
            if multi {
                if a.len() < 3 || a.len().is_multiple_of(2) {
                    return Err(err("#VALUE!"));
                }
            } else {
                arity(2, if n == "COUNTIF" { 2 } else { 3 })?
            }
            let target = if multi {
                &a[0]
            } else {
                a.get(2).unwrap_or(&a[0])
            };
            let (filters, _) = (if multi { &a[1..] } else { &a[..2] }).as_chunks::<2>();
            if filters
                .iter()
                .any(|pair| (pair[0].rows, pair[0].cols) != (target.rows, target.cols))
            {
                return Err(err("#VALUE!"));
            }
            let mut total = Decimal::ZERO;
            for i in 0..target.cells.len() {
                let mut accept = true;
                for pair in filters {
                    if !criterion(&pair[0].cells[i], pair[1].scalar()?)? {
                        accept = false;
                        break;
                    }
                }
                if accept {
                    let inc = match (n, &target.cells[i]) {
                        ("COUNTIF", _) => Decimal::ONE,
                        (_, Number(x)) => *x,
                        (_, Value::Error(e)) => return Err(err(e)),
                        _ => Decimal::ZERO,
                    };
                    total = checked(total.checked_add(inc))?
                }
            }
            Ok(Number(total))
        }
        "INDEX" => {
            arity(2, 3)?;
            let g = &a[0];
            let k = index1(v(1)?)?;
            let (row, col) = if a.len() == 3 {
                (k, index1(v(2)?)?)
            } else if g.rows == 1 {
                (0, k)
            } else {
                (k, 0)
            };
            if row >= g.rows || col >= g.cols {
                return Err(err("#REF!"));
            }
            Ok(g.cells[row * g.cols + col].clone())
        }
        "MATCH" => {
            arity(2, 3)?;
            let g = &a[1];
            if g.rows != 1 && g.cols != 1 {
                return Err(err("#N/A"));
            }
            let m = if a.len() == 3 { exact_i(v(2)?)? } else { 1 };
            Ok(Number(Decimal::from(lookup(&g.cells, v(0)?, m)? + 1)))
        }
        "VLOOKUP" => {
            arity(3, 4)?;
            let tab = &a[1];
            let col = index1(v(2)?)?;
            if col >= tab.cols {
                return Err(err("#REF!"));
            }
            let keys: Vec<_> = tab.cells.iter().step_by(tab.cols).cloned().collect();
            let mode = i32::from(a.len() < 4 || v(3)?.truth()?);
            let row = lookup(&keys, v(0)?, mode)?;
            Ok(tab.cells[row * tab.cols + col].clone())
        }
        "SUMPRODUCT" => {
            arity(1, usize::MAX)?;
            let t = &a[0];
            if a.iter().any(|g| (g.rows, g.cols) != (t.rows, t.cols)) {
                return Err(err("#VALUE!"));
            }
            let mut total = Decimal::ZERO;
            for i in 0..t.cells.len() {
                let mut p = Decimal::ONE;
                for g in a {
                    if let Value::Error(e) = &g.cells[i] {
                        return Err(err(e));
                    }
                    p = checked(p.checked_mul(g.cells[i].decimal().unwrap_or_default()))?
                }
                total = checked(total.checked_add(p))?
            }
            Ok(Number(total))
        }
        "NPV" => {
            arity(2, usize::MAX)?;
            Ok(Number(finance_npv(num(0)?, &numbers(&a[1..])?, false)?))
        }
        "IRR" => {
            arity(1, 2)?;
            let guess = if a.len() == 2 {
                num(1)?
            } else {
                Decimal::new(1, 1)
            };
            Ok(Number(irr(&numbers(&a[..1])?, guess)?))
        }
        _ => Err(err("#VALUE!")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn criteria_distinguish_text_from_numeric_comparisons_and_escaped_wildcards() {
        let text = |s: &str| Value::Text(s.to_owned());
        assert!(criterion(&text("A*1"), &text("a~*?")).unwrap());
        assert!(!criterion(&text("AA1"), &text("a~*?")).unwrap());
        assert!(!criterion(&text("东部"), &text(">0")).unwrap());
        assert!(criterion(&text("12"), &text(">10")).unwrap());
        assert!(index1(&Value::Number(Decimal::from(i32::MIN))).is_err());
    }
}
