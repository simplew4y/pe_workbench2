//! Recompute explicitly stated margins and enterprise-to-equity bridges within one scenario.
use crate::{markdown::Document, numbers, patterns, Code, VerifyReport, VerifyRequest};
use pe_core::{scenario::Scenario, Decimal, Unit};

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
            format!(
                "毛利率应为毛利额 ÷ 收入 = {:.2}%，请核对分母。",
                numbers::display(expected, 2)
            ),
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
    if (ev.unit == Unit::Unknown) != (debt.unit == Unit::Unknown) {
        return;
    }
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
    if common == Unit::Unknown && shares.unit == Unit::Unknown && price.unit == Unit::Unknown {
        if let Some(want) = net.checked_div(shares.value) {
            compare(want, price.value, "(EV − 净债务) ÷ 股数 = 每股价值", out)
        }
    } else if let Some(want) = numbers::converted(net, common, Unit::Yuan)
        .and_then(|n| n.checked_div(numbers::converted(shares.value, shares.unit, Unit::Shares)?))
    {
        compare(want, price.value, "(EV − 净债务) ÷ 股数 = 每股价值", out);
    }
}

/// Bind a single unambiguous pair of weights to the user's own premises.
/// Never infer equal weights from two names, or from the model's examples.
pub(crate) fn portfolio_weight(req: &VerifyRequest) -> Option<Decimal> {
    let mut found = None;
    for q in req.prior_questions.iter().chain([&req.question]) {
        if patterns::portfolio_equal().is_match(q) && q.contains("组合") {
            if found.replace(Decimal::from(50)).is_some() {
                return None;
            }
        } else if q.contains("权重") || q.contains("调仓") || q.contains("换仓") {
            if q.contains("权重不变") && !q.contains('%') && !q.contains('％') {
                continue;
            }
            let mut matches = patterns::portfolio_weights().captures_iter(q);
            let c = matches.next()?;
            let a: Decimal = c[1].parse().ok()?;
            let b: Decimal = c[2].parse().ok()?;
            if matches.next().is_some()
                || a.checked_add(b)? != Decimal::ONE_HUNDRED
                || found.replace(a).is_some()
            {
                return None;
            }
        }
    }
    found
}

// Read the hypothetical outcomes and the claimed total from the same sentence.
// The local calculation uses the stated returns, never the model's coefficients.
pub(crate) fn realized_returns(doc: &Document, req: &VerifyRequest, out: &mut VerifyReport) {
    if !req.question.contains("收益") && !req.question.contains("亏损") {
        return;
    }
    let Some(weight) = portfolio_weight(req) else {
        return;
    };
    let signed = |s: &str, verb: &str| -> Option<Decimal> {
        let value: Decimal = s
            .replace(['－', '−'], "-")
            .replace('＋', "+")
            .parse()
            .ok()?;
        Some(if matches!(verb, "跌" | "下降") {
            -value.abs()
        } else {
            value
        })
    };
    for line in doc
        .blocks
        .iter()
        .flat_map(|b| b.text.split(['。', '；', ';', '\n']))
    {
        if patterns::denial().is_match(line)
            || [
                "误算",
                "调仓",
                "改权重",
                "杠杆",
                "扣费",
                "税后",
                "净收益",
                "对冲后",
                "多期",
                "复利",
                "持仓变化",
                "改为",
            ]
            .iter()
            .any(|word| line.contains(word))
        {
            continue;
        }
        let mut pairs = patterns::realized_pair().captures_iter(line);
        let Some(c) = pairs.next() else { continue };
        if pairs.next().is_some() {
            continue;
        }
        let (Some(a), Some(b)) = (
            signed(&c[2], c.get(1).map_or("", |v| v.as_str())),
            signed(&c[4], c.get(3).map_or("", |v| v.as_str())),
        ) else {
            continue;
        };
        let tail = &line[c.get(0).unwrap().end()..];
        let Some(label) = patterns::realized_total().find(tail) else {
            continue;
        };
        let between = &tail[..label.start()];
        if between.contains(['%', '％']) && !patterns::restated_weights().is_match(between) {
            continue;
        }
        let formula = tail[label.end()..].replace("，即", "=").replace(",即", "=");
        let last = formula
            .split(['，', ',', '、'])
            .next()
            .unwrap_or("")
            .rsplit(['=', '＝', '≈'])
            .next()
            .unwrap_or("")
            .trim();
        let Some(shown) = numbers::scan(last)
            .next()
            .filter(|n| n.start == 0 && n.unit == Unit::Percent)
        else {
            continue;
        };
        if !last[shown.end..].trim().is_empty() {
            continue;
        }
        let Ok(expected) = pe_core::scenario::weighted_return_pct(weight, a, b) else {
            continue;
        };
        if !numbers::rounded(expected, &shown) {
            out.block(Code::ArithmeticMismatch,line,format!("按题设权重复算单期组合收益，{}% × ({}%) + {}% × ({}%) = {:+.2}%。每项收益只乘一次权重，勿套用方差的权重平方。",weight,a,Decimal::ONE_HUNDRED-weight,b,numbers::display(expected,2)));
        }
    }
}

/// Normalize a price/volume example only if *every* required change and
/// the initial gross margin are given. An unchanged total cost is different
/// from an unchanged cost per unit. Never silently assume one from the other.
pub fn explicit_margin(question: &str) -> Option<Scenario> {
    if !question.contains("毛利率")
        || patterns::scenario_alternatives().is_match(question)
        || [
            "原价",
            "原单价",
            "原售价",
            "单位成本为",
            "总成本",
            "不变价",
            "分别",
            "至多",
            "至少",
            "不超过",
            "不低于",
            "不含税价",
            "区间",
        ]
        .iter()
        .any(|word| question.contains(word))
        || question.contains(['~', '～', '±'])
    {
        return None;
    }
    let mut bases = patterns::initial_margin().captures_iter(question);
    let margin: Decimal = bases.next()?[1].parse().ok()?;
    if bases.next().is_some() || margin > Decimal::ONE_HUNDRED {
        return None;
    }
    let mut volume = None;
    let mut price = None;
    let mut cost = None;
    for c in patterns::operating_change().captures_iter(question) {
        let field = match &c[1] {
            "销量" | "销售量" | "出货量" | "出货" => &mut volume,
            "单价" | "售价" | "销售价格" => &mut price,
            _ => &mut cost,
        };
        let value = if let Some(number) = c.get(3) {
            let x: Decimal = number.as_str().parse().ok()?;
            if matches!(
                &c[2],
                "下降" | "下滑" | "减少" | "下跌" | "降" | "跌" | "−" | "-" | "－"
            ) {
                -x
            } else {
                x
            }
        } else {
            Decimal::ZERO
        };
        if field.replace(value).is_some() {
            return None;
        }
    }
    let inputs = Scenario::Margin {
        price: Decimal::ONE,
        unit_cost: Decimal::ONE - margin / Decimal::ONE_HUNDRED,
        volume_change_pct: volume?,
        price_change_pct: price?,
        cost_change_pct: cost?,
    };
    inputs.calculate().ok().map(|_| inputs)
}

fn check_margin_changes(doc: &Document, question: &str, out: &mut VerifyReport) {
    let Some(result) = explicit_margin(question).and_then(|s| s.calculate().ok()) else {
        return;
    };
    for b in doc.blocks.iter().filter(|b| b.column.is_empty()) {
        if patterns::scenario_alternatives().is_match(&b.heading) {
            continue;
        }
        for phrase in b.text.split(['。', '；', ';', '\n']) {
            if patterns::denial().is_match(phrase)
                || patterns::valuation_example().is_match(phrase)
                || [
                    "假如",
                    "若",
                    "举例",
                    "目标",
                    "阈值",
                    "实际披露",
                    "另一情景",
                    "反过来",
                    "需要达到",
                    "假设改为",
                ]
                .iter()
                .any(|s| phrase.contains(s))
            {
                continue;
            }
            for c in patterns::operating_claim().captures_iter(phrase) {
                let label = c.get(1).unwrap();
                if [
                    "单位", "单件", "每股", "每件", "基期", "原", "上年", "上期", "历史", "其他",
                    "实际", "预计", "净", "分部",
                ]
                .iter()
                .any(|w| phrase[..label.start()].trim_end().ends_with(w))
                {
                    continue;
                }
                let tail = &phrase[c.get(0).unwrap().end()..];
                let Some(mut shown) = numbers::scan(tail).next().filter(|n| n.start == 0) else {
                    continue;
                };
                if tail[shown.end..].trim_start().starts_with([
                    '×', '÷', '+', '-', '−', '*', '/', '→', '至', '到', '~', '～', '＝', '=',
                ]) {
                    continue;
                }
                let verb = c.get(2).map_or("", |x| x.as_str());
                let key = match (label.as_str(), shown.unit) {
                    ("毛利率" | "新毛利率", Unit::PercentagePoints) => "margin_delta_pp",
                    ("新毛利率", Unit::Percent) if verb.is_empty() => "margin_pct",
                    ("收入" | "营收" | "营业收入" | "毛利额", Unit::Percent)
                        if !verb.is_empty() || shown.raw.starts_with(['+', '-', '－', '−']) =>
                    {
                        if label.as_str() == "毛利额" {
                            "gross_change_pct"
                        } else {
                            "revenue_change_pct"
                        }
                    }
                    _ => continue,
                };
                if matches!(verb, "下降" | "减少" | "下滑" | "下跌" | "降" | "降幅") {
                    shown.value = -shown.value.abs();
                }
                let Some(expected) = result.value(key) else {
                    continue;
                };
                if !numbers::rounded(expected, &shown) {
                    let metric = result.metrics.iter().find(|m| m.key == key).unwrap();
                    out.block(Code::ArithmeticMismatch,&phrase[label.start()..c.get(0).unwrap().end()+shown.end],
                        format!("按同一基期的销量、单价和单位成本复算，{}应为 {:.2}{}。计算关系为 {}。请区分毛利额增速和毛利率的百分点变动。",metric.label,numbers::display(expected,2),metric.unit,metric.formula));
                }
            }
        }
    }
}

/// Parse a single explicit capacity bridge. Do not infer either period from
/// a change in percentage points or mix different lines or scenarios.
pub fn explicit_capacity(question: &str) -> Option<Scenario> {
    if !question.contains("产能") || patterns::scenario_alternatives().is_match(question) {
        return None;
    }
    let mut changes = patterns::capacity_delta().captures_iter(question);
    let change = changes.next()?;
    if changes.next().is_some() {
        return None;
    }
    let mut capacity_change_pct: Decimal = change[2].parse().ok()?;
    if matches!(&change[1], "下降" | "减少" | "降" | "-" | "−") {
        capacity_change_pct = -capacity_change_pct;
    }
    let (mut load, mut good) = (None, None);
    for rates in patterns::capacity_ratio().captures_iter(question) {
        let pair = if matches!(&rates[1], "利用率" | "开工率") {
            &mut load
        } else {
            &mut good
        };
        if pair
            .replace((rates[2].parse().ok()?, rates[3].parse().ok()?))
            .is_some()
        {
            return None;
        }
    }
    let (old_utilization_pct, utilization_pct) = load?;
    let (old_yield_pct, yield_pct) = good?;
    Some(Scenario::Capacity {
        capacity_change_pct,
        old_utilization_pct,
        utilization_pct,
        old_yield_pct,
        yield_pct,
    })
}

fn check_capacity(doc: &Document, question: &str, out: &mut VerifyReport) {
    let Some(expected) = explicit_capacity(question)
        .and_then(|s| s.calculate().ok())
        .and_then(|v| v.value("output_change_pct"))
    else {
        return;
    };
    for b in &doc.blocks {
        if !b.column.is_empty() || patterns::scenario_alternatives().is_match(&b.heading) {
            continue;
        }
        for claim in patterns::capacity_answer().captures_iter(&b.text) {
            let matched = claim.get(0).unwrap();
            let before = &b.text[..matched.start()];
            let prefix = before.rsplit(['。', '；', '\n']).next().unwrap_or_default();
            if patterns::scenario_alternatives().is_match(prefix)
                || patterns::denial().is_match(prefix)
            {
                continue;
            }
            let tail = &b.text[matched.end()..];
            let Some(mut n) = numbers::scan(tail)
                .next()
                .filter(|n| n.start == 0 && n.unit == Unit::Percent)
            else {
                continue;
            };
            if tail[n.end..]
                .trim_start()
                .starts_with(['+', '-', '×', '÷', '*', '/', '至', '~', '～', '−'])
            {
                continue;
            }
            if claim
                .get(1)
                .is_some_and(|s| matches!(s.as_str(), "下降" | "减少" | "下滑" | "降"))
            {
                n.value = -n.value.abs();
            }
            if !numbers::rounded(expected, &n) {
                out.block(Code::ArithmeticMismatch,&format!("有效产出变化 {}%",n.value),
                    format!("按两期产能、利用率与良率复算，合格产出增速应为 {:.2}%。核对首行结论与正文。", numbers::display(expected, 2)));
                return;
            }
        }
    }
}

// Catch a direct headline that disagrees with the worked calculation.
// Never infer an operand from another period, company or example. This check
// deliberately leaves multiple scenarios and corrections to the reviewer.
fn check_summary(doc: &Document, question: &str, out: &mut VerifyReport) {
    if ![
        "销量",
        "销售量",
        "出货",
        "销售数量",
        "组合波动率",
        "相关系数",
    ]
    .iter()
    .any(|term| question.contains(term))
        || patterns::scenario_alternatives().is_match(question)
        || doc.blocks.iter().any(|b| {
            patterns::scenario_alternatives().is_match(&b.text)
                || patterns::scenario_alternatives().is_match(&b.heading)
        })
    {
        return;
    }
    let mut direct = Vec::new();
    let mut computed = Vec::new();
    for block in doc.blocks.iter().filter(|b| b.column.is_empty()) {
        let text = &block.text;
        for cap in patterns::scenario_result().captures_iter(text) {
            let field = cap.name("field").unwrap();
            let before = text[..field.start()].trim_end();
            if ["单位", "每股", "单件", "每件", "基准", "原", "上一期"]
                .iter()
                .any(|s| before.ends_with(s))
            {
                continue;
            }
            let verb = cap.name("direction").map_or("", |m| m.as_str());
            let expr = text[cap.get(0).unwrap().end()..]
                .split(['，', '。', '；', ';', '、', '\n'])
                .next()
                .unwrap_or("")
                .trim();
            let mut terms = expr.rsplitn(2, ['=', '＝', '≈']);
            let result = terms.next().unwrap_or("").trim();
            let formula = terms.next();
            let Some(mut number) = numbers::scan(result)
                .next()
                .filter(|n| n.start == 0 && n.unit == Unit::Percent)
            else {
                continue;
            };
            let field = match field.as_str() {
                "毛利额" if matches!(verb, "增至" | "降至") => continue,
                "毛利额"
                    if !verb.is_empty()
                        || formula.is_some_and(|f| f.contains(['÷', '/', '／'])) =>
                {
                    "毛利额增速"
                }
                "毛利额" => continue,
                "收入增速" | "营业收入增速" => "收入增速",
                "新毛利率" if verb.is_empty() || matches!(verb, "增至" | "降至") => {
                    "新毛利率"
                }
                "组合波动率" if verb.is_empty() || matches!(verb, "增至" | "降至") => {
                    "组合波动率"
                }
                _ => continue,
            };
            if matches!(
                verb,
                "同比下降" | "下降" | "降" | "减少" | "下跌" | "下滑" | "降幅"
            ) {
                number.value = -number.value.abs();
            }
            if let Some(f) = formula {
                if f.contains(['×', '÷', '/', '*', '−', '-', '+', '√']) {
                    computed.push((field, number));
                }
            } else {
                direct.push((field, number));
            }
        }
    }
    for (key, answer) in direct {
        let mut results = computed.iter().filter(|(k, _)| *k == key);
        let Some((_, value)) = results.next() else {
            continue;
        };
        if results.any(|(_, other)| other.value != value.value)
            || numbers::rounded(value.value, &answer)
            || numbers::rounded(answer.value, value)
        {
            continue;
        }
        out.block(Code::ArithmeticMismatch,&format!("{key} {}%",answer.value),
            format!("同一情景的{key}在结论与算式中不一致，算式末尾为 {}%。请从原始题设重新计算并统一两处。",value.value));
    }
}

pub(crate) fn check(doc: &Document, question: &str, out: &mut VerifyReport) {
    check_capacity(doc, question, out);
    check_margin_changes(doc, question, out);
    check_summary(doc, question, out);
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
