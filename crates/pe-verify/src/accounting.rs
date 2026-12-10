use crate::{markdown::Document, numbers, patterns, Code, VerifyReport, VerifyRequest};
use pe_core::Decimal;
fn denies(s: &str) -> bool {
    patterns::denial().is_match(s)
}
fn conditional(s: &str) -> bool {
    patterns::cash_payment_condition().is_match(s)
}
const COVERAGE: &str = "分红覆盖倍数 = 自由现金流 ÷ 分红。小于 1 倍表示自由现金流不足以覆盖分红。";

/// Compare a stated two-company ranking against the answer's own explicitly labelled ratios.
pub(crate) fn coverage_ranking(doc: &crate::markdown::Document, out: &mut VerifyReport) {
    use std::collections::BTreeMap;
    let mut values = BTreeMap::new();
    for line in doc.blocks.iter().flat_map(|b| b.text.lines()) {
        let Some(company) = patterns::coverage_entity().captures(line) else {
            continue;
        };
        let Some(r) = patterns::stated_coverage().captures(line) else {
            continue;
        };
        let Ok(mut n) = r[1].parse::<Decimal>() else {
            continue;
        };
        if matches!(&r[2], "%" | "％") {
            n /= Decimal::ONE_HUNDRED;
        }
        let prev = values.insert(company[1].to_owned(), n);
        if prev.is_some_and(|v| v != n) {
            return;
        } // Multiple periods or scenarios are ambiguous.
    }
    if values.len() != 2 {
        return;
    }
    for clause in doc
        .blocks
        .iter()
        .flat_map(|b| b.text.split(['。', '，', ',', '；', ';', '\n']))
    {
        if denies(clause)
            || ["若", "如果", "假如", "未必", "不一定"]
                .iter()
                .any(|s| clause.contains(s))
        {
            continue;
        }
        for c in patterns::coverage_winner().captures_iter(clause) {
            if let Some(v) = values.get(&c[1]) {
                if let Some((other, higher)) = values.iter().find(|(_, n)| *n > v) {
                    out.block(
                        Code::AccountingError,
                        &c[0],
                        format!(
                            "{COVERAGE} 正文列出 {} 为 {} 倍、{} 为 {} 倍，请纠正覆盖能力排序。",
                            &c[1], v, other, higher
                        ),
                    );
                }
            }
        }
    }
}
pub fn check(text: &str, ctx: &str, r: &VerifyRequest, out: &mut VerifyReport) {
    let premise = format!("{} {}", r.prior_questions.join(" "), r.question);
    let tax = patterns::tax_context().is_match(ctx) || patterns::tax_context().is_match(&premise);
    if tax {
        tax_cash_timing(text, ctx.strip_suffix(text).unwrap_or(""), r, out);
    }
    for sentence in text.split(['。', '；', ';', '\n']) {
        for clause in patterns::contrast().split(sentence) {
            if denies(clause) {
                continue;
            }
            if patterns::inverse_coverage().is_match(clause)
                || patterns::high_payout_coverage().is_match(clause)
            {
                out.block(Code::AccountingError, clause, COVERAGE);
            }
            for part in clause.split(['，', ',', '、']) {
                if patterns::inventory_context().is_match(part)
                    && (patterns::turnover().is_match(part)
                        || patterns::turnover().is_match(ctx.strip_suffix(text).unwrap_or("")))
                    && !patterns::other_turnover().is_match(part)
                    && patterns::revenue_denominator().find_iter(part).any(|m| {
                        let tail = part[m.end()..].trim_start();
                        !["增速", "增幅", "增长率", "增长速度"]
                            .iter()
                            .any(|word| tail.starts_with(word))
                    })
                {
                    out.block(
                        Code::InventoryDenominator,
                        part,
                        "标准存货周转使用营业成本与平均存货。缺成本时保留未能计算的结论。",
                    );
                }
            }
            if patterns::reversed_contract_liability().is_match(clause) {
                out.block(
                    Code::ContractLiabilityDirection,
                    clause,
                    "履约确认此前递延的收入通常冲减合同负债。",
                );
            }
            if patterns::stock_flow_equivalence().is_match(clause) {
                out.block(
                    Code::ReceivableStockFlow,
                    clause,
                    "期末应收是存量，不能识别当年未收比例或虚构收入上限。",
                );
            }
            if patterns::bookings_equivalence().is_match(clause) {
                out.block(
                    Code::BookingsRecognition,
                    clause,
                    "签约与履约确认分开列示，尚未履约部分不能直接确认为当期收入。",
                );
            }
        }
    }
    if r.scenario || patterns::scenario().is_match(&premise) {
        for c in patterns::invented_year().captures_iter(text) {
            if !premise.contains(&c[1]) && !denies(&c[0]) {
                out.block(
                    Code::InventedPremiseOrUnit,
                    &c[0],
                    "题设没有该历史年度和天数；应说明需要的数据。",
                );
            }
        }
        for c in patterns::transaction_count().captures_iter(text) {
            let associated = crate::numbers::scan(&premise)
                .any(|n| n.raw.trim_end_matches(['元', '万', '亿']) == &c[1]);
            let before = &text[..c.get(0).unwrap().start()];
            let refuted = [
                "并非",
                "不是",
                "不能写成",
                "不能说是",
                "不可写成",
                "不能称为",
            ]
            .iter()
            .any(|s| before.trim_end().ends_with(s));
            let rest = text[c.get(0).unwrap().end()..]
                .split(['。', '；', '\n'])
                .next()
                .unwrap_or("");
            let discusses_wording = before.ends_with('“')
                && rest.starts_with('”')
                && ["并无", "未给", "并非", "不可", "错误", "未披露"]
                    .iter()
                    .any(|s| rest.contains(s));
            if associated && !refuted && !discusses_wording && !premise.contains(&c[0]) {
                out.block(
                    Code::InventedPremiseOrUnit,
                    &c[0],
                    "题设给的是金额；交易笔数需要独立凭证。",
                );
            }
        }
    }
}

pub(crate) fn internal_meta(text: &str, question: &str, out: &mut VerifyReport) {
    const CORRECTION: &str =
        "请只保留面向研究员的结论、依据与边界，去除内部工具名、台账和核验自白。";
    let question = question.to_ascii_lowercase();
    for tool in patterns::internal_tool().find_iter(text) {
        if !patterns::internal_tool()
            .find_iter(&question)
            .any(|q| q.as_str().eq_ignore_ascii_case(tool.as_str()))
        {
            out.block(Code::InternalMetaLeak, tool.as_str(), CORRECTION);
        }
    }
    // “materials” also occurs in ordinary investment prose (e.g. raw materials).
    if !question.contains("materials") && patterns::material_tool_use().is_match(text) {
        out.block(Code::InternalMetaLeak, "materials", CORRECTION);
    }
    for captures in patterns::internal_template().captures_iter(text) {
        if let Some(term) = captures.iter().skip(1).flatten().next() {
            if !question.contains(term.as_str()) {
                out.block(Code::InternalMetaLeak, term.as_str(), CORRECTION);
            }
        }
    }
}

fn cash_values(c: &regex::Captures<'_>) -> Option<(numbers::Number, Option<numbers::Number>)> {
    let a = numbers::scan(&c[3]).next()?;
    let b = if let Some(m) = c.name("last") {
        Some(numbers::scan(m.as_str()).next()?)
    } else {
        None
    };
    Some((a, b))
}
fn is_free(label: &str) -> bool {
    label.starts_with("自由") || label.eq_ignore_ascii_case("FCF")
}
fn is_capex(label: &str) -> bool {
    label.starts_with("资本") || label.eq_ignore_ascii_case("CAPEX")
}

fn disclosed_cash(question: &str, metric: &str, shown: &numbers::Number) -> bool {
    let mut operating = Vec::new();
    let mut capex = Vec::new();
    for c in patterns::stated_cash_amount().captures_iter(question) {
        let Some((a, b)) = cash_values(&c) else {
            continue;
        };
        if !is_capex(&c[1])
            && is_free(&c[1]) == is_free(metric)
            && [&a]
                .into_iter()
                .chain(b.as_ref())
                .any(|n| numbers::converted(n.value, n.unit, shown.unit) == Some(shown.value))
        {
            return true;
        }
        if is_capex(&c[1]) {
            capex.push((
                a,
                b,
                c.get(2).is_some_and(|m| matches!(m.as_str(), "均" | "各")),
            ));
        } else if !is_free(&c[1]) {
            operating.push((a, b));
        }
    }
    if !is_free(metric) {
        return false;
    }
    let ([(first, second)], [(cost, next_cost, uniform)]) =
        (operating.as_slice(), capex.as_slice())
    else {
        return false;
    };
    // Only pair unambiguous amounts from the same question and period.
    let difference = |op: &numbers::Number, cap: &numbers::Number| {
        let unit = if op.unit == pe_core::Unit::Unknown {
            cap.unit
        } else {
            op.unit
        };
        numbers::converted(cap.value, cap.unit, unit)
            .and_then(|x| op.value.checked_sub(x))
            .and_then(|x| numbers::converted(x, unit, shown.unit))
            == Some(shown.value)
    };
    let second_cost = next_cost.as_ref().or_else(|| uniform.then_some(cost));
    match (second, second_cost) {
        (Some(op), Some(cap)) => difference(first, cost) || difference(op, cap),
        (None, _) if next_cost.is_none() => difference(first, cost),
        _ => false,
    }
}

fn confirmed_cash(s: &str) -> bool {
    patterns::confirmed_cash().find_iter(s).any(|m| {
        let before = s[..m.start()].trim_end();
        !["不", "未", "待", "无法", "不能", "难以"]
            .iter()
            .any(|negative| before.ends_with(negative))
            && !s[m.end()..].starts_with('性')
    })
}

fn unqualified_cash_claim(assertion: &str, confirmed: bool, r: &VerifyRequest) -> bool {
    if patterns::deduction_implies_cash().is_match(assertion) {
        return true;
    }
    let mut start = 0;
    for c in patterns::stated_cash_amount().captures_iter(assertion) {
        let span = c.get(0).unwrap();
        if patterns::asserted_cash_increase().is_match(&assertion[start..span.start()]) {
            return true;
        }
        start = span.end();
        if is_capex(&c[1]) {
            continue;
        }
        let Some((a, b)) = cash_values(&c) else {
            continue;
        };
        if let (Some(b), Some(direction)) = (&b, c.name("direction")) {
            if !matches!(direction.as_str(), "和" | "与") {
                // Each transition has its own direction, including when another metric occurs in the same clause.
                if numbers::converted(b.value, b.unit, a.unit).is_some_and(|v| v > a.value) {
                    return true;
                }
                continue;
            }
        }
        if confirmed
            && [&a].into_iter().chain(b.as_ref()).any(|n| {
                !r.prior_questions
                    .iter()
                    .chain([&r.question])
                    .any(|q| disclosed_cash(q, &c[1], n))
            })
        {
            return true;
        }
    }
    patterns::asserted_cash_increase().is_match(&assertion[start..])
}

fn tax_cash_timing(text: &str, heading: &str, r: &VerifyRequest, out: &mut VerifyReport) {
    let mut confirmed_section = confirmed_cash(heading);
    for sentence in text.split(['。', '！', '？', '\n']) {
        if sentence.trim_start().starts_with("待核") {
            confirmed_section = false;
        }
        let confirmed = confirmed_section || confirmed_cash(sentence);
        if sentence.trim_end().ends_with("已核实") {
            confirmed_section = true;
        }
        let clauses: Vec<_> = sentence.split(['，', ',', '；', ';']).collect();
        for (i, clause) in clauses.iter().enumerate() {
            let nearby = clauses[i.saturating_sub(1)..(i + 2).min(clauses.len())].join("，");
            for assertion in patterns::contrast().split(clause) {
                if denies(assertion) || assertion.contains("无证据") || conditional(&nearby) {
                    continue;
                }
                if unqualified_cash_claim(assertion, confirmed, r) {
                    out.block(
                        Code::TaxCashTiming,
                        assertion.trim(),
                        "可扣除只确定税务口径，须核对实际缴税时点及现金税支付凭证。",
                    );
                }
            }
        }
    }
}

// Reconcile only unambiguous closing stocks and identified lots from user premises.
// Assistant history cannot supply either operand.
pub(crate) fn review_balances(doc: &Document, r: &VerifyRequest, out: &mut VerifyReport) {
    let synthesis = r.question.contains("待核")
        && ["结论", "总结", "汇总", "清单", "余额"]
            .iter()
            .any(|w| r.question.contains(w));
    let explicit = ["剩余", "其余", "余下"]
        .iter()
        .any(|w| r.question.contains(w));
    if !synthesis && !explicit {
        return;
    }
    let questions: Vec<_> = r.prior_questions.iter().chain([&r.question]).collect();
    for account in ["应收", "存货"] {
        if !synthesis && !r.question.contains(account) {
            continue;
        }
        let amount = |re: &regex::Regex, identified: bool| {
            let mut value = None;
            for q in &questions {
                for c in re.captures_iter(q).filter(|c| c[1].starts_with(account)) {
                    let start = c.get(2)?.start();
                    let statement = q[start..].split(['。', '；', ';', '\n', '？']).next()?;
                    if identified {
                        let known = if account == "应收" {
                            ["到账", "收回", "已核实", "已函证"]
                                .iter()
                                .any(|w| statement.contains(w))
                                && !["未到账", "未收回", "未核实"]
                                    .iter()
                                    .any(|w| statement.contains(w))
                        } else {
                            ["滞销", "减值", "可变现净值", "已核实"]
                                .iter()
                                .any(|w| statement.contains(w))
                        };
                        if !known {
                            continue;
                        }
                    }
                    let n = numbers::scan(statement).next()?;
                    if n.unit != pe_core::Unit::Unknown && !numbers::is_money(n.unit) {
                        return None;
                    }
                    let entry = (n.value, n.unit);
                    if value.replace(entry).is_some_and(|old| old != entry) {
                        return None;
                    }
                }
            }
            value
        };
        let (Some((total, unit)), Some((lot, lot_unit))) = (
            amount(patterns::closing_balance(), false),
            amount(patterns::balance_portion(), true),
        ) else {
            continue;
        };
        if (unit == pe_core::Unit::Unknown) != (lot_unit == pe_core::Unit::Unknown) {
            continue;
        }
        let Some(lot) = numbers::converted(lot, lot_unit, unit) else {
            continue;
        };
        if lot > total {
            continue;
        }
        let remaining = total - lot;
        let mut answers = Vec::new();
        let mut read = |text: &str| {
            for clause in text.split(['。', '；', ';', '，', '、', '\n']) {
                if patterns::valuation_example().is_match(clause) || clause.contains("误称") {
                    continue;
                }
                for c in patterns::remaining_balance().captures_iter(clause) {
                    let (label, n) = if let Some(label) = c.get(1) {
                        (label, c.get(2).unwrap())
                    } else if let Some(label) = c.get(4) {
                        (label, c.get(3).unwrap())
                    } else {
                        (c.get(5).unwrap(), c.get(6).unwrap())
                    };
                    if !label.as_str().starts_with(account) {
                        continue;
                    }
                    let tail = &clause[n.start()..];
                    // An explicitly written bridge can give the result after an equals sign.
                    let result = tail
                        .rsplit_once(['=', '＝'])
                        .map_or(tail, |(_, s)| s)
                        .trim_start();
                    if let Some(shown) = numbers::scan(result).next().filter(|n| n.start == 0) {
                        answers.push(numbers::matches(remaining, unit, &shown));
                    }
                }
            }
        };
        for b in &doc.blocks {
            read(&b.text);
        }
        for t in &doc.tables {
            for row in &t.rows {
                for (h, cell) in t.headers.iter().zip(row) {
                    read(&format!("{h} {cell}"));
                }
                if let Some((label, cells)) = row.split_first() {
                    for (h, cell) in t.headers.iter().skip(1).zip(cells) {
                        read(&format!("{label}{h} {cell}"));
                    }
                }
            }
        }
        if answers.is_empty() || answers.contains(&false) {
            out.block(
                Code::AccountingError,
                account,
                format!("请按期末余额分别交代待核{account}：{total} − {lot} = {remaining}（原余额单位）。"),
            );
        }
    }
}
