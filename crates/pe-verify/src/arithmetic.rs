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

pub(crate) fn normalized(expr: &str) -> String {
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
        .replace(['÷', '／'], "/")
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
fn inputs(expr: &str, ledger: &Ledger, infer_counts: bool) -> Option<Vec<usize>> {
    let mut parents = Vec::new();
    for mut n in numbers::scan(expr) {
        if infer_counts && n.unit == Unit::Unknown {
            n.value = ledger.expand_count(n.value)?;
        }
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
        if let Some(p) = inputs(expr, l, false).filter(|p| l.operands_in_scope(p, expr)) {
            let unit = if expr.contains(['/', '÷']) {
                Unit::DecimalRatio
            } else {
                Unit::Unknown
            };
            l.derive(reported, unit, &p, "calc");
        }
    }
}
/// Resolve the expression tree before comparing to the displayed result.
/// Infer missing money and share scales only from unambiguous source values.
fn typed_value(
    expr: &str,
    shown: Unit,
    ledger: &Ledger,
    infer: bool,
    assumptions: &[Number],
) -> Option<Decimal> {
    use formula::{Expr, Op};
    let normalized = normalized(expr);
    let token = patterns::typed_number();
    let mut leaves = Vec::new();
    let mut formula = String::new();
    let mut end = 0;
    for c in token.captures_iter(&normalized) {
        let m = c.get(0)?;
        formula.push_str(&normalized[end..m.start()]);
        formula.push_str(&format!("A{}", leaves.len() + 1));
        let mut value = c["n"].parse::<Decimal>().ok()?;
        let unit = match c.name("unit") {
            Some(u) => {
                if let Some(scale) = numbers::count_multiplier(u.as_str()) {
                    value = value.checked_mul(scale)?;
                }
                numbers::written_unit(u.as_str())
            }
            None if !infer || normalized[m.end()..].starts_with('%') => Unit::Unknown,
            None => {
                value = ledger.expand_count(value)?;
                let mut hints = assumptions.iter().filter(|n| n.value == value);
                if let Some(n) = hints.next() {
                    hints.all(|other| other.unit == n.unit).then_some(n.unit)?
                } else {
                    match ledger.inferred_arithmetic_unit(value)? {
                        // A bare count is scalar. Its spelling can also be the
                        // final conversion factor, handled below.
                        Unit::Count if shown != Unit::Count => Unit::Unknown,
                        u => u,
                    }
                }
            }
        };
        leaves.push((value, unit));
        end = m.end();
    }
    if leaves.iter().all(|(_, u)| *u == Unit::Unknown) {
        return value(expr);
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
                    Op::Div if numbers::is_money(u) && numbers::is_shares(v) => {
                        let amount = numbers::converted(x, u, Unit::Yuan)?;
                        let shares = numbers::converted(y, v, Unit::Shares)?;
                        Some((amount.checked_div(shares)?, Unit::PerShare))
                    }
                    Op::Mul
                        if numbers::is_shares(u) && matches!(v, Unit::Yuan | Unit::PerShare) =>
                    {
                        Some((
                            numbers::converted(x, u, Unit::Shares)?.checked_mul(y)?,
                            Unit::Yuan,
                        ))
                    }
                    Op::Mul
                        if numbers::is_shares(v) && matches!(u, Unit::Yuan | Unit::PerShare) =>
                    {
                        Some((
                            numbers::converted(y, v, Unit::Shares)?.checked_mul(x)?,
                            Unit::Yuan,
                        ))
                    }
                    Op::Mul if u == Unit::Count && numbers::is_money(v) => {
                        Some((x.checked_mul(y)?, v))
                    }
                    Op::Mul if v == Unit::Count && numbers::is_money(u) => {
                        Some((x.checked_mul(y)?, u))
                    }
                    Op::Div if v == Unit::Count && numbers::is_money(u) => {
                        Some((x.checked_div(y)?, u))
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
    let tree = formula::parse(&formula).ok()?;
    let (val, unit) = typed(&tree, &leaves)?;
    if unit == Unit::DecimalRatio && shown == Unit::Unknown {
        return Some(val);
    }
    if unit == Unit::PerShare && shown == Unit::Yuan {
        return Some(val);
    }
    if unit == Unit::DecimalRatio && shown == Unit::PercentagePoints {
        return val.checked_mul(Decimal::ONE_HUNDRED);
    }
    // An explicit final × or ÷ can be the currency conversion itself.
    // A matching number of units sold or people paid is a business input.
    if unit != shown && numbers::is_money(unit) && numbers::is_money(shown) {
        if let Expr::Binary(op, _, rhs) = &tree {
            if let Expr::Ref(a) = rhs.as_ref() {
                let (factor, u) = *leaves.get(a.coord.row as usize - 1)?;
                let scale = match op {
                    Op::Mul => numbers::converted(Decimal::ONE, unit, shown),
                    Op::Div => numbers::converted(Decimal::ONE, shown, unit),
                    _ => None,
                };
                if u == Unit::Unknown
                    && scale == Some(factor)
                    && (!ledger.stated_quantity(factor)
                        || leaves[..leaves.len() - 1].iter().any(|(v, _)| *v == factor))
                {
                    return Some(val);
                }
            }
        }
    }
    numbers::converted(val, unit, shown)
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
// Use the same operator alphabet on both sides of an equation. Otherwise
// a full-width operator can make the first operand look like the total.
fn operator(c: char) -> bool {
    "+＋-－−*＊×/／÷^²³".contains(c)
}
fn is_math(c: char) -> bool {
    c.is_ascii_digit() || operator(c) || ".,()%％（）".contains(c) || c == ' ' || c == '\t'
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
        let units = [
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
        ];
        if let Some(unit) = patterns::count_suffix()
            .find(p)
            .map(|m| m.as_str())
            .or_else(|| units.into_iter().find(|u| p.ends_with(u)))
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
fn with_intermediates(expr: &str, ledger: &Ledger) -> Option<String> {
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
    replaced.then_some(exact)
}
fn rhs_number(s: &str) -> Option<Number> {
    let n = numbers::scan(s).next()?;
    if !s[..n.start].trim().is_empty() {
        return None;
    }
    // In 3x + 4 the coefficient alone isn't the displayed result.
    // Require a continuing operator so a trailing unit still gets checked.
    let rest = s[n.end..].trim_start();
    if matches!(n.unit, Unit::Unknown | Unit::Percent)
        && patterns::formula_identifier()
            .find(rest)
            .is_some_and(|id| rest[id.end()..].trim_start().starts_with(operator))
    {
        return None;
    }
    Some(n)
}
// In √(a+b)=√c=d the second equality does not prove the first one.
// Only compare wholly numeric expressions with a single displayed radicand.
fn check_roots(lhs: &str, rhs: &str, ledger: &Ledger, out: &mut VerifyReport) {
    let Some(right) = ["√", "sqrt", "SQRT"]
        .iter()
        .find_map(|op| rhs.trim_start().strip_prefix(op))
    else {
        return;
    };
    let left = normalized(lhs);
    let Some(inner) = left.strip_prefix("SQRT(").and_then(|x| x.strip_suffix(')')) else {
        return;
    };
    if !inner.chars().all(is_math) || !inner.contains(['+', '-', '*', '/', '^']) {
        return;
    }
    let right = right.trim_start();
    let bracketed = right.starts_with(['(', '（']);
    let right = right.trim_start_matches(['(', '（']).trim_start();
    let Some(n) = rhs_number(right).filter(|n| n.unit == Unit::Unknown) else {
        return;
    };
    let rest = right[n.end..].trim_start();
    if bracketed && !rest.starts_with([')', '）']) {
        return;
    }
    if rest
        .trim_start_matches([')', '）'])
        .trim_start()
        .starts_with(|c| operator(c) || matches!(c, '%' | '％'))
    {
        return;
    }
    let Some(computed) = value(inner) else {
        return;
    };
    if !numbers::rounded(computed, &n)
        && !with_intermediates(inner, ledger)
            .as_deref()
            .and_then(value)
            .is_some_and(|v| numbers::rounded(v, &n))
    {
        out.block(Code::ArithmeticMismatch, lhs, format!("根号内按展示算式复算为{}，与所写{}不一致。请核对交叉项、相关系数和百分数换算，修正代入式后再开方。",computed.normalize(),n.raw));
    }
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
        if !verbal {
            check_roots(expr, &text[tail..], l, out);
        }
        let Some(n) = rhs_number(&text[tail..]) else {
            continue;
        };
        let after = text[tail + n.end..].trim_start();
        if after.starts_with(operator) {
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
                .is_some_and(|c| matches!(c, '÷' | '×' | '/' | '／' | '*' | '＊' | '−' | '－'))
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
        let scale_money =
            (numbers::is_money(n.unit) || n.unit == Unit::PerShare) && normal.contains(['*', '/']);
        // A share count stated only in this sentence can explain the units
        // of its formula. It cannot establish the underlying number of shares.
        let mut assumptions = vec![];
        if scale_money {
            let clause = prefix
                .rsplit(['。', '；', ';', '\n'])
                .next()
                .unwrap_or_default();
            assumptions.extend(numbers::scan(clause).filter(|s| {
                numbers::is_shares(s.unit)
                    && l.inferred_arithmetic_unit(s.value) == Some(Unit::Unknown)
                    && numbers::scan(expr).any(|v| v.value == s.value && v.unit == Unit::Unknown)
            }));
        }
        let infer_units = scale_money || n.unit == Unit::Count;
        let parents = if assumptions.is_empty() {
            inputs(expr, l, infer_units)
        } else {
            None
        };
        // Both the displayed formula and the full-precision retry need
        // to use the same source unit and the same display scale.
        let evaluate_shown = |formula: &str| {
            if !pure_math || infer_units {
                return typed_value(formula, n.unit, l, infer_units, &assumptions);
            }
            let amount = value(formula)?;
            if show_percent {
                return amount.checked_mul(Decimal::ONE_HUNDRED);
            }
            if numbers::is_money(n.unit) && !normal.contains('^') {
                let mut units = parents
                    .iter()
                    .flatten()
                    .map(|i| l.fact(*i).unit)
                    .filter(|u| numbers::is_money(*u));
                if let Some(u) = units.next() {
                    if units.all(|x| x == u) {
                        return numbers::converted(amount, u, n.unit);
                    }
                }
            }
            Some(amount)
        };
        let Some(mut want) = evaluate_shown(&normal) else {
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
                .as_deref()
                .and_then(evaluate_shown)
                .filter(|&v| matches(v))
            {
                want = v;
            }
        }
        if !matches(want) && pure_math {
            if let Some(full) = l
                .scenario_check
                .as_ref()
                .and_then(|check| check.dcf_rounding(ctx, &normal, &n))
            {
                want = full;
                out.issue(Severity::Warning,Code::ArithmeticMismatch,&text[begin..tail+n.end],
                    "按未舍入的两项现值相加，总额正确。请用约等号或注明总额由未舍入数计算，避免展示尾差。");
            }
        }
        if !matches(want) {
            out.block(
                Code::ArithmeticMismatch,
                &text[begin..tail + n.end],
                format!(
                    "复算应为 {}{}（精确值 {}）",
                    // Use the same midpoint convention as the comparison.
                    numbers::display(
                        want,
                        if show_percent {
                            n.places.max(2)
                        } else {
                            n.places
                        }
                    )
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
            } else if let Some(p) = inputs(&c[2], l, false).filter(|p| l.operands_in_scope(p, ctx))
            {
                let i = l.derive(v, Unit::Percent, &p, &c[2]);
                l.use_fact(i);
                covered.push(c.get(0).unwrap().range());
            }
        }
    }
    covered
}

/// Check the order of two *written* quantities. Never infer what an implicit
/// comparator (a forecast, a threshold, an unnamed company) would be worth.
pub(crate) fn comparisons(text: &str, out: &mut VerifyReport) {
    use std::cmp::Ordering;
    for sentence in text.split_inclusive(['。', '；', ';', '\n', '？', '?']) {
        if sentence.ends_with(['？', '?'])
            || patterns::denial().is_match(sentence)
            || sentence.contains([
                '“', '”', '「', '」', '"', '若', '假', '如', '否', '未', '不',
            ])
            || [
                "阈值", "门槛", "条件", "原话", "转述", "反例", "声称", "除非", "能否", "一旦",
                "假设", "须", "需要",
            ]
            .iter()
            .any(|w| sentence.contains(w))
        {
            continue;
        }
        // Parenthesised changes decorate, but do not replace, their amounts.
        let amounts: Vec<_> = numbers::scan(sentence)
            .filter(|n| !numbers::metadata(sentence, n))
            .filter(|n| {
                !(n.unit == Unit::Percent
                    && sentence[..n.start].trim_end().ends_with(['(', '（'])
                    && sentence[n.end..].trim_start().starts_with([')', '）']))
            })
            .collect();
        for pair in amounts.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            let mut mid = sentence[a.end..b.start].trim();
            let mut end = b.end;
            // A naked magnitude can only be compared to the same written
            // magnitude. It does not supply a currency for evidence matching.
            if a.unit == Unit::Unknown || b.unit == Unit::Unknown {
                let Some(scale) = ["万亿", "亿", "万"].into_iter().find(|scale| {
                    mid.starts_with(scale) && sentence[b.end..].trim_start().starts_with(scale)
                }) else {
                    continue;
                };
                if a.unit != b.unit {
                    continue;
                }
                let tail = &sentence[b.end..].trim_start()[scale.len()..];
                if tail.starts_with(char::is_alphabetic) {
                    continue;
                }
                end = sentence.len() - tail.len();
                mid = mid[scale.len()..].trim_start();
            }
            if sentence[end..]
                .trim_start()
                .starts_with(char::is_alphabetic)
                || a.unit == Unit::Count
                || sentence[b.end..].trim_start().starts_with(operator)
            {
                continue;
            }
            let Some(right) = numbers::converted(b.value, b.unit, a.unit) else {
                continue;
            };
            if let Some(rest) = mid.strip_prefix(['(', '（']) {
                let Some((note, tail)) = rest.split_once([')', '）']) else {
                    continue;
                };
                if !numbers::scan(note).any(|n| {
                    n.unit == Unit::Percent
                        && note[..n.start].trim().is_empty()
                        && note[n.end..].trim().is_empty()
                }) {
                    continue;
                }
                mid = tail.trim();
            }
            mid = mid.trim_start_matches(['，', ',']).trim_start();
            let Some((operator, expected)) = [
                ("高于", Ordering::Greater),
                ("大于", Ordering::Greater),
                ("低于", Ordering::Less),
                ("小于", Ordering::Less),
                (">", Ordering::Greater),
                ("＞", Ordering::Greater),
                ("<", Ordering::Less),
                ("＜", Ordering::Less),
            ]
            .into_iter()
            .find(|(op, _)| mid.starts_with(op)) else {
                continue;
            };
            let label = mid[operator.len()..].trim();
            if pe_core::Currency::parse(&sentence[..a.start]) != pe_core::Currency::parse(label) {
                continue;
            }
            // Only a short intervening label is allowed. No second predicate,
            // formula or currency qualifier can change the comparison.
            if label.chars().count() > 12
                || !label.chars().all(|x| x.is_alphabetic() || x == ' ')
                || label.contains([
                    '增', '减', '升', '降', '涨', '跌', '超', '达', '约', '率', '至', '需', '差',
                    '倍', '预', '比',
                ])
            {
                continue;
            }
            if a.value.cmp(&right) != expected {
                let relation = match a.value.cmp(&right) {
                    Ordering::Greater => "大于",
                    Ordering::Less => "小于",
                    Ordering::Equal => "等于",
                };
                out.block(
                    Code::ArithmeticMismatch,
                    &sentence[a.start..end],
                    format!(
                        "按所列数值换算后，{}{}{}。请核对比较方向。",
                        a.raw, relation, b.raw
                    ),
                );
            }
        }
    }
}
