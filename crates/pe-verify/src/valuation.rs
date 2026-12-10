//! Recompute explicitly stated margins and enterprise-to-equity bridges within one scenario.
use crate::{markdown::Document, numbers, patterns, Code, VerifyReport};
use pe_core::{Decimal, Unit};

#[derive(Clone, Copy, PartialEq)]
struct Amount {
    value: Decimal,
    unit: Unit,
}

/// Recompute only when the same scenario explicitly states both totals and the resulting margin.
fn check_margin(text: &str, out: &mut VerifyReport) {
    if !text.contains("毛利率") || patterns::valuation_example().is_match(text) {
        return;
    }
    let mut fields = patterns::margin_field().find_iter(text).peekable();
    let (mut revenue, mut profit, mut margin) = (None, None, None);
    while let Some(field) = fields.next() {
        let before = text[..field.start()].trim_end();
        if ["单位", "每股", "每件", "人均"]
            .iter()
            .any(|s| before.ends_with(s))
        {
            continue;
        }
        let end = fields.peek().map_or(text.len(), |m| m.start());
        let expr = text[field.end()..end]
            .split(['，', '。', '；', ';', '、', '\n'])
            .next()
            .unwrap_or("");
        if !expr
            .trim_start()
            .starts_with(|c: char| c.is_ascii_alphanumeric() || "+-−（(.".contains(c))
        {
            continue;
        }
        // In an explicit chain the operand before the last equals sign can be the incorrect unit price.
        let result = expr.rsplit(['=', '＝', '≈']).next().unwrap_or("").trim();
        let Some(n) = numbers::scan(result).next().filter(|n| n.start == 0) else {
            continue;
        };
        let dest = if field.as_str().starts_with("毛利率") {
            if n.unit != Unit::Percent {
                continue;
            }
            &mut margin
        } else {
            if n.unit != Unit::Unknown && !numbers::is_money(n.unit) {
                continue;
            }
            if field.as_str().starts_with("毛利额") {
                &mut profit
            } else {
                &mut revenue
            }
        };
        let amount = Amount {
            value: n.value,
            unit: n.unit,
        };
        if dest.replace(amount).is_some_and(|old| old != amount) {
            return;
        }
    }
    let (Some(rev), Some(gross), Some(shown)) = (revenue, profit, margin) else {
        return;
    };
    if (rev.unit == Unit::Unknown) != (gross.unit == Unit::Unknown) {
        return;
    }
    let Some(expected) = numbers::converted(gross.value, gross.unit, rev.unit)
        .and_then(|v| v.checked_div(rev.value))
        .and_then(|v| v.checked_mul(Decimal::ONE_HUNDRED))
    else {
        return;
    };
    if expected
        .checked_sub(shown.value)
        .is_some_and(|d| d.abs() > Decimal::new(2, 1))
    {
        out.block(
            Code::ArithmeticMismatch,
            format!("毛利率 {}%", shown.value).as_str(),
            format!("毛利率应为毛利额 ÷ 收入 = {expected:.2}%，请核对分母。"),
        );
    }
}

fn check_bridge(text: &str, out: &mut VerifyReport) {
    if patterns::valuation_example().is_match(text) {
        return;
    }
    // FX conversion needs an exchange rate outside the bridge.
    if ["人民币", "美元", "港元", "欧元"]
        .iter()
        .filter(|c| text.contains(**c))
        .count()
        > 1
    {
        return;
    }
    let (mut ev, mut debt, mut shares, mut per_share, mut equity) = (None, None, None, None, None);
    for field in patterns::valuation_field().captures_iter(text) {
        let tail = &text[field.get(0).unwrap().end()..];
        let Some(n) = numbers::scan(tail).next().filter(|n| n.start == 0) else {
            continue;
        };
        let unit = field
            .get(2)
            .map_or(n.unit, |h| numbers::written_unit(h.as_str()));
        if n.unit != Unit::Unknown && field.get(2).is_some() && n.unit != unit {
            return;
        }
        let dest = match field[1].to_ascii_lowercase().as_str() {
            "ev" | "企业价值" => &mut ev,
            key if key == "净债务" || key.starts_with("net") => &mut debt,
            "股数" | "总股数" => &mut shares,
            "股权价值" => &mut equity,
            _ => &mut per_share,
        };
        let amount = Amount {
            value: n.value,
            unit,
        };
        if dest.replace(amount).is_some_and(|prior| prior != amount) {
            return;
        }
    }
    let (Some(ev), Some(debt)) = (ev, debt) else {
        return;
    };
    let common = if ev.unit == Unit::Unknown {
        debt.unit
    } else {
        ev.unit
    };
    if common != Unit::Unknown && !numbers::is_money(common) {
        return;
    }
    let Some(net) =
        numbers::converted(debt.value, debt.unit, common).and_then(|v| ev.value.checked_sub(v))
    else {
        return;
    };
    let compare = |want: Decimal, shown: Decimal, label: &str, out: &mut VerifyReport| {
        let tolerance = Decimal::new(2, 2).max(want.abs() * Decimal::new(5, 3));
        if want.checked_sub(shown).is_none_or(|v| v.abs() > tolerance) {
            out.block(
                Code::ArithmeticMismatch,
                label,
                format!(
                    "{label}，按正文同口径重算应为 {}。",
                    want.round_dp(4).normalize()
                ),
            );
        }
    };
    if let Some(q) = equity {
        if let Some(want) = numbers::converted(net, common, q.unit) {
            compare(want, q.value, "EV − 净债务 = 股权价值", out);
        }
    }
    let (Some(shares), Some(price)) = (shares, per_share) else {
        return;
    };
    if shares.value <= Decimal::ZERO
        || !matches!(price.unit, Unit::Unknown | Unit::Yuan | Unit::PerShare)
    {
        return;
    }
    // With omitted units, use a common display scale. When specified, reduce money to yuan and count to shares.
    if common == Unit::Unknown && !matches!(shares.unit, Unit::Unknown | Unit::Shares)
        || shares.unit == Unit::Unknown && !matches!(common, Unit::Unknown | Unit::Yuan)
    {
        return;
    }
    if let Some(want) = numbers::converted(net, common, Unit::Yuan)
        .and_then(|n| n.checked_div(numbers::converted(shares.value, shares.unit, Unit::Shares)?))
    {
        compare(want, price.value, "(EV − 净债务) ÷ 股数 = 每股价值", out);
    }
}

pub(crate) fn check(doc: &Document, out: &mut VerifyReport) {
    for b in &doc.blocks {
        if !b.column.is_empty() || patterns::valuation_example().is_match(&b.heading) {
            continue;
        }
        if b.text.contains("毛利率") && !patterns::valuation_example().is_match(&b.text) {
            let mut start = 0;
            for boundary in patterns::margin_scenario().find_iter(&b.text) {
                check_margin(&b.text[start..boundary.start()], out);
                start = boundary.start();
            }
            check_margin(&b.text[start..], out);
        }
        if patterns::valuation_example().is_match(&b.text) {
            for scenario in b.text.split(['。', '；', ';', '\n']) {
                check_bridge(scenario, out);
            }
        } else {
            check_bridge(&b.text, out);
        }
    }
    for t in &doc.tables {
        if patterns::valuation_example().is_match(&t.heading) {
            continue;
        }
        for row in &t.rows {
            let scenario = t
                .headers
                .iter()
                .zip(row)
                .map(|(h, v)| format!("{h} = {v}"))
                .collect::<Vec<_>>()
                .join("，");
            check_margin(&scenario, out);
            check_bridge(&scenario, out);
        }
    }
}
