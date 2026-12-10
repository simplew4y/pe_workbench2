use crate::{
    evidence::Ledger,
    numbers::{self, Number},
    patterns, Code, Severity, VerifyReport,
};
use pe_core::{Decimal, Unit};
use pe_excel::{
    eval::{evaluate, Failure},
    formula,
};
use std::ops::Range;

fn normalized(expr: &str) -> String {
    let expanded = patterns::radical_number().replace_all(expr, |c: &regex::Captures<'_>| {
        format!("SQRT({})", c.get(1).or(c.get(2)).unwrap().as_str())
    });
    expanded
        .replace("√", "SQRT")
        .replace("开方", "SQRT")
        .replace("sqrt", "SQRT")
        .replace([' ', '\t', ','], "")
        .replace(['−', '－'], "-")
        .replace('＋', "+")
        .replace(['×', '＊'], "*")
        .replace('÷', "/")
        .replace('％', "%")
        .replace('（', "(")
        .replace('）', ")")
        .replace('²', "^2")
        .replace('³', "^3")
}
fn value(expr: &str) -> Option<Decimal> {
    let s = normalized(expr);
    let expr = formula::parse(&s).ok()?;
    evaluate(&expr, "", &|_| {
        Err(Failure::Unreliable("unbound cell".into()))
    })
    .ok()?
    .decimal()
}
fn inputs(expr: &str, ledger: &Ledger) -> Option<Vec<usize>> {
    let mut parents = Vec::new();
    for n in numbers::scan(expr) {
        let prefix = expr[..n.start].trim_end();
        if let Some(i) = ledger.operand(&n) {
            parents.push(i);
        } else if !(n.unit == Unit::Unknown
            && (n.value.abs() == Decimal::ONE
                && (prefix.ends_with(['÷', '/', '(', '（'])
                    || expr.contains(['÷', '/', '%', '％']))
                || n.value == Decimal::ONE_HUNDRED && expr.contains(['%', '％'])))
        {
            return None;
        }
    }
    parents.sort_unstable();
    parents.dedup();
    (!parents.is_empty()).then_some(parents)
}
pub(crate) fn receipt(expr: &str, reported: Decimal, l: &mut Ledger) {
    if value(expr) == Some(reported) {
        if let Some(p) = inputs(expr, l) {
            let unit = if expr.contains(['/', '÷']) {
                Unit::DecimalRatio
            } else {
                Unit::Unknown
            };
            l.derive(reported, unit, &p, "calc");
        }
    }
}
/// When a formula contains written units, resolve its dimensions before comparing the result.
fn written_value(expr: &str, shown: Unit) -> Option<Decimal> {
    let normalized = normalized(expr);
    let token = patterns::typed_number();
    let mut leaves = Vec::new();
    let mut formula = String::new();
    let mut end = 0;
    for c in token.captures_iter(&normalized) {
        let m = c.get(0)?;
        formula.push_str(&normalized[end..m.start()]);
        formula.push_str(&format!("A{}", leaves.len() + 1));
        leaves.push((
            c["n"].parse::<Decimal>().ok()?,
            numbers::written_unit(c.name("unit").map_or("", |m| m.as_str())),
        ));
        end = m.end();
    }
    if leaves.iter().all(|(_, u)| *u == Unit::Unknown) {
        return None;
    }
    formula.push_str(&normalized[end..]);
    fn typed(x: &formula::Expr, leaves: &[(Decimal, Unit)]) -> Option<(Decimal, Unit)> {
        use formula::{Expr, Op};
        use Unit::{DecimalRatio, Unknown};
        match x {
            Expr::Ref(a) => leaves.get(a.coord.row as usize - 1).copied(),
            Expr::Percent(e) => {
                let (v, u) = typed(e, leaves)?;
                (u == Unknown).then(|| (v / Decimal::ONE_HUNDRED, DecimalRatio))
            }
            Expr::Unary(minus, e) => {
                let (v, u) = typed(e, leaves)?;
                Some((if *minus { -v } else { v }, u))
            }
            Expr::Binary(op, a, b) => {
                let (x, u) = typed(a, leaves)?;
                let (y, v) = typed(b, leaves)?;
                match op {
                    Op::Add | Op::Sub => {
                        let unit = if u == Unknown { v } else { u };
                        let rhs = numbers::converted(y, v, unit)?;
                        Some((
                            if *op == Op::Add {
                                x.checked_add(rhs)?
                            } else {
                                x.checked_sub(rhs)?
                            },
                            unit,
                        ))
                    }
                    Op::Mul
                        if matches!(u, Unknown | DecimalRatio)
                            || matches!(v, Unknown | DecimalRatio) =>
                    {
                        Some((
                            x.checked_mul(y)?,
                            if matches!(u, Unknown | DecimalRatio) {
                                v
                            } else {
                                u
                            },
                        ))
                    }
                    Op::Div if matches!(v, Unknown | DecimalRatio) => Some((x.checked_div(y)?, u)),
                    Op::Div => Some((x.checked_div(numbers::converted(y, v, u)?)?, DecimalRatio)),
                    _ => None,
                }
            }
            _ => None,
        }
    }
    let (val, u) = typed(&formula::parse(&formula).ok()?, &leaves)?;
    if u == Unit::DecimalRatio && shown == Unit::PercentagePoints {
        val.checked_mul(Decimal::ONE_HUNDRED)
    } else {
        numbers::converted(val, u, shown)
    }
}
pub(crate) fn cell_receipt(
    expr: &str,
    sheet: &str,
    reported: Decimal,
    cells: &[usize],
    ledger: &mut Ledger,
) {
    let Ok(ast) = formula::parse(expr) else {
        return;
    };
    let get = |addr: &pe_core::CellRef| {
        cells
            .iter()
            .map(|i| ledger.fact(*i))
            .find(|f| f.locator == addr.to_string())
            .map(|f| pe_excel::Value::Number(f.value))
            .ok_or_else(|| Failure::Unreliable("missing native cell".into()))
    };
    if evaluate(&ast, sheet, &get).ok().and_then(|v| v.decimal()) != Some(reported) {
        return;
    }
    let mut parents = cells.to_vec();
    // Coordinates are resolved above; every other numeric literal is an input or a structural constant.
    let literals = patterns::formula_reference().replace_all(expr, " ");
    for n in numbers::scan(&literals) {
        if n.value.abs() == Decimal::ONE || n.value == Decimal::ONE_HUNDRED {
            continue;
        }
        if let Some(i) = ledger.operand(&n) {
            parents.push(i)
        } else {
            return;
        }
    }
    ledger.derive(
        reported,
        if expr.contains('/') {
            Unit::DecimalRatio
        } else {
            Unit::Unknown
        },
        &parents,
        "工作簿计算",
    );
}
fn is_math(c: char) -> bool {
    c.is_ascii_digit() || ".,+＋-*/^()%％－−×÷（）²³".contains(c) || c == ' ' || c == '\t'
}
fn left(s: &str, end: usize) -> Option<(usize, &str)> {
    let prefix = &s[..end];
    let mut i = end;
    while i > 0 {
        let p = &s[..i];
        let c = p.chars().next_back()?;
        if is_math(c) {
            i -= c.len_utf8();
            continue;
        }
        if let Some(op) = ["SQRT", "sqrt", "√", "的平方根", "开方"]
            .into_iter()
            .find(|op| p.ends_with(op))
        {
            i -= op.len();
            continue;
        }
        if let Some(unit) = [
            "个百分点",
            "万亿元",
            "百万元",
            "亿元",
            "万元",
            "千元",
            "元/股",
            "元/GB",
            "元/Gb",
            "百万股",
            "万股",
            "亿股",
            "股",
            "件",
            "天",
            "笔",
            "款",
            "人",
            "台",
            "元",
            "GB",
            "Gb",
        ]
        .into_iter()
        .find(|u| p.ends_with(u))
        {
            let j = i - unit.len();
            if s[..j]
                .trim_end()
                .chars()
                .next_back()
                .is_some_and(|d| d.is_ascii_digit())
            {
                i = j;
                continue;
            }
        }
        break;
    }
    // A prose label or an amount can introduce a parenthesized calculation.
    // Use only the expression inside its unmatched opening delimiter.
    let mut openings = Vec::new();
    for (offset, c) in prefix[i..].char_indices() {
        if matches!(c, '(' | '（') {
            openings.push(i + offset + c.len_utf8());
        }
        if matches!(c, ')' | '）') {
            openings.pop();
        }
    }
    if let Some(&inside) = openings.last() {
        i = inside;
    }
    let x = prefix[i..].trim().trim_start_matches(',').trim();
    if !x.chars().any(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((prefix.trim_end().len() - x.len(), x))
}
// Re-evaluate using a previously computed unrounded intermediate only when its
// displayed fractional value unambiguously identifies that intermediate.
fn with_intermediates(expr: &str, ledger: &Ledger) -> Option<Decimal> {
    let s = normalized(expr);
    let mut exact = String::new();
    let mut end = 0;
    let mut replaced = false;
    for m in patterns::typed_number().captures_iter(&s) {
        let n = m.name("n")?;
        let shown: Decimal = n.as_str().parse().ok()?;
        exact.push_str(&s[end..n.start()]);
        let matches = ledger
            .computed
            .iter()
            .filter(|v| shown.scale() > 0 && v.round_dp(shown.scale()) == shown);
        let precise = matches.clone().max_by_key(|v| v.scale());
        // More than one printed precision can represent the very same computed value.
        if let Some(v) =
            precise.filter(|v| **v != shown && matches.clone().all(|a| v.round_dp(a.scale()) == *a))
        {
            exact.push_str(&v.to_string());
            replaced = true;
        } else {
            exact.push_str(n.as_str());
        }
        end = n.end();
    }
    exact.push_str(&s[end..]);
    replaced.then(|| value(&exact)).flatten()
}
fn rhs_number(s: &str) -> Option<Number> {
    let n = numbers::scan(s).next()?;
    s[..n.start].trim().is_empty().then_some(n)
}
pub(crate) fn verify(
    text: &str,
    ctx: &str,
    l: &mut Ledger,
    out: &mut VerifyReport,
) -> Vec<Range<usize>> {
    let mut covered = Vec::new();
    for m in patterns::cell_arithmetic().find_iter(text) {
        if l.cell_formula(&normalized(m.as_str()), ctx) {
            covered.push(m.range());
        }
    }
    for marker in patterns::equation_marker().find_iter(text) {
        let at = marker.start();
        let verbal = !matches!(marker.as_str(), "=" | "＝" | "≈");
        let c = if marker.as_str().contains(['约', '≈']) {
            '≈'
        } else {
            '='
        };
        let end = if c == '≈' {
            text[..at].trim_end().trim_end_matches('…').len()
        } else {
            at
        };
        let Some((begin, expr)) = left(text, end) else {
            continue;
        };
        let tail = marker.end();
        let Some(n) = rhs_number(&text[tail..]) else {
            continue;
        };
        let after = text[tail + n.end..].trim_start();
        if after.starts_with(['+', '-', '−', '－', '×', '÷', '*', '/', '^', '²', '³']) {
            continue;
        }
        let prefix = text[..begin].trim_end();
        let normal = normalized(expr);
        if verbal && !normal.contains("SQRT") && !normal.contains('^') {
            continue;
        }
        let pure_math = normal.replace("SQRT", "").chars().all(is_math);
        let contains_op = normal.contains("SQRT")
            || normal
                .trim_start_matches(['+', '-'])
                .contains(['+', '-', '*', '/', '^']);
        // The digits in a cell address or in "EV−净债务 200" are not the left side of an equation.
        if text[..begin].ends_with(|c: char| c.is_ascii_alphanumeric() || c == '$' || c == '_')
            || text[..begin]
                .chars()
                .next_back()
                .is_some_and(|c| matches!(c, '÷' | '×' | '/' | '*' | '−' | '－'))
            || (!contains_op
                && c != '≈'
                && !prefix.ends_with(['=', '＝', '≈'])
                && !prefix.is_empty()
                && !prefix.ends_with(['：', ':', '（', '(', '，', '。', '；', ';', '、']))
        {
            continue;
        }
        let show_percent = matches!(n.unit, Unit::Percent | Unit::PercentagePoints)
            && !normalized(expr).ends_with("*100");
        let parents = inputs(expr, l);
        let want = if pure_math {
            value(expr).and_then(|v| {
                if show_percent {
                    v.checked_mul(Decimal::ONE_HUNDRED)
                } else {
                    if numbers::is_money(n.unit)
                        && !expr.contains(['÷', '/', '^'])
                        && (!expr.contains(['×', '*']) || expr.contains(['%', '％']))
                    {
                        let mut units = parents
                            .iter()
                            .flatten()
                            .map(|i| l.fact(*i).unit)
                            .filter(|u| numbers::is_money(*u));
                        if let Some(u) = units.next() {
                            if units.all(|x| x == u) {
                                return numbers::converted(v, u, n.unit);
                            }
                        }
                    }
                    Some(v)
                }
            })
        } else {
            written_value(expr, n.unit)
        };
        let Some(mut want) = want else {
            if contains_op {
                out.issue(
                    Severity::Warning,
                    Code::UnsupportedValue,
                    expr,
                    "未能确定该表达式的完整口径，请独立审校核对。",
                );
                covered.push(begin..tail + n.end);
            }
            continue;
        };
        let matches = |v: Decimal| {
            numbers::rounded(v, &n)
                || after.starts_with(['…']) && v.trunc_with_scale(n.places) == n.value
        };
        if !matches(want) && pure_math {
            if let Some(v) = with_intermediates(expr, l)
                .and_then(|v| {
                    if show_percent {
                        v.checked_mul(Decimal::ONE_HUNDRED)
                    } else {
                        Some(v)
                    }
                })
                .filter(|&v| matches(v))
            {
                want = v;
            }
        }
        if !matches(want) {
            out.block(
                Code::ArithmeticMismatch,
                &text[begin..tail + n.end],
                format!(
                    "复算应为 {}{}（精确值 {}）",
                    want.round_dp(if show_percent {
                        n.places.max(2)
                    } else {
                        n.places
                    })
                    .normalize(),
                    if show_percent { "%" } else { "" },
                    want.normalize()
                ),
            );
            covered.push(begin..tail + n.end);
            continue;
        }
        l.computed.insert(want);
        if c == '≈' && !contains_op {
            if let Some(v) = value(expr) {
                l.computed.insert(v);
            }
        }
        covered.push(begin..tail + n.end);
        if let Some(parents) = parents {
            if !l.operands_in_scope(&parents, ctx) {
                out.issue(
                    Severity::Warning,
                    Code::UnsupportedValue,
                    expr,
                    "等式成立，需核对所用操作数的主体或期间。",
                );
                continue;
            }
            let u = if n.unit == Unit::Unknown
                && (expr.contains('%')
                    || expr.contains('％')
                    || expr.contains('÷')
                    || expr.contains('/'))
            {
                Unit::DecimalRatio
            } else {
                n.unit
            };
            let id = l.derive(want, u, &parents, expr);
            l.use_fact(id);
        } else {
            out.issue(
                Severity::Warning,
                Code::UnsupportedValue,
                expr,
                "等式成立，但操作数缺少题设、已读原件或已核实中间值。",
            );
        }
    }
    // Prose often gives the result followed by the reproducing expression in parentheses.
    for c in patterns::parenthetical_ratio().captures_iter(text) {
        let Some(n) = numbers::scan(&c[0]).next() else {
            continue;
        };
        if let Some(v) = value(&c[2]).and_then(|v| v.checked_mul(Decimal::ONE_HUNDRED)) {
            if !numbers::rounded(v, &n) {
                out.block(
                    Code::ArithmeticMismatch,
                    &c[0],
                    format!(
                        "所列分子分母复算为 {}%，请同时核对分子加总。",
                        v.normalize()
                    ),
                );
            } else if let Some(p) = inputs(&c[2], l) {
                let i = l.derive(v, Unit::Percent, &p, &c[2]);
                l.use_fact(i);
                covered.push(c.get(0).unwrap().range());
            }
        }
    }
    covered
}
