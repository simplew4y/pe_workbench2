//! Check model prose against a single local calculation without treating model-
//! extracted inputs as issuer disclosures or as proof of the user's assumptions.
use crate::{markdown::Document, numbers, patterns, Code, Receipt, VerifyReport, VerifyRequest};
use pe_core::{scenario::Scenario, Decimal, Unit};

#[derive(Clone, Copy)]
pub(crate) enum Check {
    Dcf {
        explicit: Decimal,
        terminal: Decimal,
        enterprise: Decimal,
        equity: Decimal,
        per_share: Decimal,
        terminal_share: Decimal,
    },
    Risk {
        base: Option<Decimal>,
        base_correlation: Option<Decimal>,
        current: Decimal,
        expected: Decimal,
        from_question: bool,
    },
}

fn inputs(receipt: &Receipt) -> Option<Scenario> {
    if receipt.name != "scenario_calc"
        || !receipt.ok
        || receipt.partial
        || receipt.result["error"].is_string()
        || receipt.result["partial"] == true
        || receipt.result["ok"] == false
    {
        return None;
    }
    let mut args = receipt.args.clone();
    args.as_object_mut()?.remove("baseline");
    let typed: Scenario = serde_json::from_value(args).ok()?;
    (typed == serde_json::from_value(receipt.result["inputs"].clone()).ok()?).then_some(typed)
}

/// Use only explicit references to an earlier calculation. Don't infer the
/// original when the conversation names a new starting point, or a new model.
pub fn comparison_base(question: &str, prior: &[Receipt], kind: &str) -> Option<Scenario> {
    let original = patterns::original_case().is_match(question);
    let last = [
        "上轮情景",
        "上一轮情景",
        "上次测算",
        "上一轮测算",
        "上一个情景",
    ]
    .iter()
    .any(|s| question.contains(s));
    if original == last
        || [
            "更正",
            "纠正",
            "重新定义",
            "另一个组合",
            "换一个",
            "改用",
            "改以",
            "基准改",
            "不要与",
            "不再与",
        ]
        .iter()
        .any(|s| question.contains(s))
    {
        return None;
    }
    let mut prior = prior
        .iter()
        .filter(|r| r.name == "scenario_calc" && r.result["inputs"]["kind"] == kind);
    let selected = if original {
        let initial = inputs(prior.next()?)?;
        let mut chain = vec![initial];
        for previous in prior {
            let anchor =
                serde_json::from_value::<Scenario>(previous.args["baseline"].clone()).ok()?;
            if !chain.contains(&anchor) {
                return None;
            }
            chain.push(inputs(previous)?);
        }
        initial
    } else {
        inputs(prior.next_back()?)?
    };
    selected.calculate().ok()?;
    Some(selected)
}

/// An omitted baseline, or a mistaken choice among known prior calculations,
/// can be corrected from the user's explicit comparison target. A previously
/// unseen set of assumptions may be a correction supplied in this very turn.
pub fn bind_comparison(question: &str, prior: &[Receipt], args: &mut serde_json::Value) {
    let Some(kind) = args["kind"].as_str() else {
        return;
    };
    if !matches!(kind, "dcf" | "portfolio") {
        return;
    }
    let Some(chosen) = comparison_base(question, prior, kind) else {
        return;
    };
    if !args["baseline"].is_null() {
        let Ok(proposed) = serde_json::from_value::<Scenario>(args["baseline"].clone()) else {
            return;
        };
        if !prior
            .iter()
            .filter_map(inputs)
            .any(|input| input == proposed)
        {
            return;
        }
    }
    args["baseline"] = serde_json::json!(chosen);
}

fn signed(s: &str) -> Option<Decimal> {
    s.replace(['−', '－'], "-").parse().ok()
}

fn correlation(q: &str) -> Option<Decimal> {
    let mut vals = patterns::correlation_level().captures_iter(q);
    let c = vals.next()?;
    let tail = q[c.get(0)?.end()..].trim_start();
    if vals.next().is_some()
        || tail.starts_with(['%', '％', '至', '到', '~', '–', '→', '或', '和', '/', '、'])
    {
        return None;
    }
    signed(&c[1])
}

fn supplied_portfolio(q: &str) -> Option<Scenario> {
    if !q.contains("组合") || q.contains("分别计算") || q.contains("B、A") || q.contains("三资产")
    {
        return None;
    }
    let weight_a_pct = crate::valuation::portfolio_weight(&VerifyRequest {
        question: q.into(),
        ..Default::default()
    })?;
    let (mut means, mut sigmas) = (None, None);
    for pair in patterns::portfolio_pair().captures_iter(q) {
        let dest = if pair["kind"].contains("收益") {
            &mut means
        } else {
            &mut sigmas
        };
        if dest
            .replace((signed(&pair["a"])?, signed(&pair["b"])?))
            .is_some()
        {
            return None;
        }
    }
    let (return_a_pct, return_b_pct) = means?;
    let (volatility_a_pct, volatility_b_pct) = sigmas?;
    let result = Scenario::Portfolio {
        weight_a_pct,
        return_a_pct,
        return_b_pct,
        volatility_a_pct,
        volatility_b_pct,
        correlation: correlation(q)?,
    };
    result.calculate().ok()?;
    Some(result)
}

// Only unambiguous user-supplied inputs are sufficient for a hard check of a
// level. Earlier model prose or extracted parameters alone are not.
pub fn explicit_portfolio(r: &VerifyRequest) -> Option<(Scenario, Option<Scenario>)> {
    let q = &r.question;
    if let Some(p) = supplied_portfolio(q) {
        return Some((p, None));
    }
    // Accept a single, explicit change of correlation or a common relative
    // volatility scale. Mixed changes and alternative cases require review.
    if q.contains(['%', '％'])
        || q.contains("另一个组合")
        || q.contains("分别")
        || q.contains("调仓")
        || q.contains("换仓")
    {
        return None;
    }
    let mut changes = patterns::portfolio_reprice().captures_iter(q);
    let scale = if let Some(c) = changes.next() {
        let tail = q[c.get(0)?.end()..].trim_start();
        if changes.next().is_some()
            || tail.starts_with(['或', '至', '到', '~', '–', '、'])
            || !patterns::weights_unchanged().is_match(q)
            || !patterns::original_case().is_match(q)
        {
            return None;
        }
        if let Some(n) = c.name("multiple") {
            signed(n.as_str())?
        } else if c.name("half").is_some() {
            Decimal::new(5, 1)
        } else {
            Decimal::TWO
        }
    } else if patterns::correlation_only().is_match(q) {
        Decimal::ONE
    } else {
        return None;
    };
    let mut supplied = r
        .prior_questions
        .iter()
        .enumerate()
        .filter_map(|(i, v)| supplied_portfolio(v).map(|s| (i, s)));
    let (at, original) = supplied.next()?;
    if supplied.next().is_some()
        || r.prior_questions[at + 1..].iter().any(|v| {
            [
                "更正",
                "改用",
                "调仓",
                "换仓",
                "另一个组合",
                "新的组合",
                "权重改",
                "收益率改",
                "波动率改",
                "改为三",
            ]
            .iter()
            .any(|s| v.contains(s))
                || patterns::portfolio_pair().is_match(v)
                || patterns::portfolio_reprice().is_match(v)
                || (!patterns::original_case().is_match(q)
                    && patterns::correlation_level().is_match(v))
        })
    {
        return None;
    }
    let mut current = original;
    let Scenario::Portfolio {
        ref mut volatility_a_pct,
        ref mut volatility_b_pct,
        correlation: ref mut rho,
        ..
    } = current
    else {
        return None;
    };
    *rho = correlation(q)?;
    *volatility_a_pct = volatility_a_pct.checked_mul(scale)?;
    *volatility_b_pct = volatility_b_pct.checked_mul(scale)?;
    current.calculate().ok()?;
    Some((current, Some(original)))
}

impl Check {
    pub(crate) fn new(r: &VerifyRequest) -> Option<Self> {
        if let Some((current, base)) = explicit_portfolio(r) {
            let calc = current.calculate().ok()?;
            return Some(Self::Risk {
                base_correlation: base.and_then(|s| match s {
                    Scenario::Portfolio { correlation, .. } => Some(correlation),
                    _ => None,
                }),
                base: base.and_then(|b| b.calculate().ok()?.value("volatility_pct")),
                current: calc.value("volatility_pct")?,
                expected: calc.value("return_pct")?,
                from_question: true,
            });
        }
        let mut tools = r
            .evidence
            .iter()
            .filter(|t| t.name == "scenario_calc" && t.ok && !t.partial);
        let receipt = tools.next()?;
        if tools.next().is_some() {
            return None;
        }
        let current = inputs(receipt)?.calculate().ok()?;
        match current.inputs {
            Scenario::Dcf { .. } => Some(Self::Dcf {
                explicit: current.value("explicit_pv")?,
                terminal: current.value("terminal_pv")?,
                enterprise: current.value("ev")?,
                equity: current.value("equity")?,
                per_share: current.value("per_share")?,
                terminal_share: current.value("terminal_share_pct")?,
            }),
            Scenario::Portfolio { .. } if patterns::original_case().is_match(&r.question) => {
                // A separate historical receipt must corroborate the extracted
                // baseline. Recalculate both values, never trust a textual delta.
                let base = comparison_base(&r.question, &r.previous_evidence, "portfolio")?;
                if Some(base) != serde_json::from_value(receipt.args["baseline"].clone()).ok()
                    || Some(base) != serde_json::from_value(receipt.result["baseline"].clone()).ok()
                {
                    return None;
                }
                Some(Self::Risk {
                    base_correlation: None,
                    base: Some(base.calculate().ok()?.value("volatility_pct")?),
                    expected: current.value("return_pct")?,
                    from_question: false,
                    current: current.value("volatility_pct")?,
                })
            }
            _ => None,
        }
    }

    /// Accept a display-rounding discrepancy only in this exact two-term EV
    /// bridge, with both operands and the total matching independent full precision.
    pub(crate) fn dcf_rounding(
        &self,
        ctx: &str,
        expr: &str,
        n: &numbers::Number,
    ) -> Option<Decimal> {
        let Self::Dcf {
            explicit,
            terminal,
            enterprise,
            ..
        } = *self
        else {
            return None;
        };
        if !(ctx.contains("企业价值") || ctx.to_ascii_uppercase().contains("EV"))
            || n.unit != Unit::Unknown
            || !numbers::rounded(enterprise, n)
        {
            return None;
        }
        let (left, right) = expr.split_once('+')?;
        let value = |s: &str| {
            numbers::scan(s).next().filter(|v| {
                v.start == 0 && v.end == s.len() && v.places > 0 && v.unit == Unit::Unknown
            })
        };
        let (a, b) = (value(left)?, value(right)?);
        ((numbers::rounded(explicit, &a) && numbers::rounded(terminal, &b))
            || (numbers::rounded(explicit, &b) && numbers::rounded(terminal, &a)))
        .then_some(enterprise)
    }

    fn check_levels(&self, doc: &Document, report: &mut VerifyReport) {
        for block in doc.blocks.iter().filter(|b| {
            b.column.is_empty() && !patterns::prior_or_alternative().is_match(&b.heading)
        }) {
            for clause in block.text.split(['。', '；', ';', '\n']) {
                for c in patterns::calculation_level().captures_iter(clause) {
                    let m = c.get(0).unwrap();
                    if clause[..m.start()].trim_end().ends_with('原')
                        || patterns::prior_or_alternative().is_match(&clause[..m.start()])
                        || patterns::valuation_example().is_match(clause)
                        || clause[m.end()..].trim_start().starts_with([
                            '×', '÷', '+', '−', '-', '/', '*', '^', '＝', '=', '→', '至', '~',
                            '倍', '元', '亿', '万',
                        ])
                    {
                        continue;
                    }
                    let Some(n) = numbers::scan(&c["value"]).next() else {
                        continue;
                    };
                    let metric = &c["metric"];
                    let (expected, unit, hard) = match (self, metric) {
                        (
                            Self::Risk {
                                expected,
                                from_question,
                                ..
                            },
                            s,
                        ) if s.contains("收益") => (*expected, Unit::Percent, *from_question),
                        (
                            Self::Risk {
                                current,
                                from_question,
                                ..
                            },
                            s,
                        ) if s.contains("波动率") => (*current, Unit::Percent, *from_question),
                        (Self::Dcf { enterprise, .. }, "企业价值") => {
                            (*enterprise, Unit::Unknown, false)
                        }
                        (Self::Dcf { equity, .. }, "股权价值") => {
                            (*equity, Unit::Unknown, false)
                        }
                        (Self::Dcf { per_share, .. }, "每股价值") => {
                            (*per_share, Unit::Unknown, false)
                        }
                        (Self::Dcf { terminal_share, .. }, "终值现值占比") => {
                            (*terminal_share, Unit::Percent, false)
                        }
                        _ => continue,
                    };
                    if n.unit != unit || numbers::rounded(expected, &n) {
                        continue;
                    }
                    let suffix = if unit == Unit::Percent { "%" } else { "" };
                    let level = if hard {
                        crate::Severity::Blocking
                    } else {
                        crate::Severity::Warning
                    };
                    report.issue(level,Code::ArithmeticMismatch,m.as_str(),format!("按本轮参数重算，{metric}为{:.2}{suffix}。请先用用户原始条件核对输入与比较基准，再统一结论和算式。",numbers::display(expected,2)));
                }
            }
        }
    }
    pub(crate) fn compare(&self, doc: &Document, report: &mut VerifyReport) {
        self.check_levels(doc, report);
        let Self::Risk {
            base: Some(base),
            base_correlation,
            current,
            ..
        } = *self
        else {
            return;
        };
        let Some(delta) = current.checked_sub(base) else {
            return;
        };
        // A previous or individual-asset volatility mentioned elsewhere in
        // the paragraph cannot establish that the current inputs were used.
        let shown = doc
            .blocks
            .iter()
            .flat_map(|b| b.text.split(['。', '；', ';', '\n', '，', '：', ':']))
            .any(|clause| {
                let Some((label, value)) = clause.rsplit_once("波动率") else {
                    return false;
                };
                if patterns::original_case().is_match(label)
                    || ["上轮", "基准", "原", "资产A", "资产B"]
                        .iter()
                        .any(|s| label.trim_end().ends_with(s))
                {
                    return false;
                }
                let result = value.rsplit(['=', '＝', '≈']).next().unwrap_or("");
                numbers::scan(result)
                    .next()
                    .is_some_and(|n| n.unit == Unit::Percent && numbers::rounded(current, &n))
            });
        for line in doc
            .blocks
            .iter()
            .flat_map(|b| b.text.split(['。', '；', ';', '\n']))
        {
            let Some(origin) = patterns::original_case().find(line) else {
                continue;
            };
            let phrase = &line[origin.end()..];
            if patterns::denial().is_match(&line[..origin.start()])
                || phrase.contains("上轮")
                || phrase.contains("上一轮")
            {
                continue;
            }
            // Only attribute an explicit adjacent label to the original case.
            // A later "compared with the previous round" is a different baseline.
            if let Some(rho) = base_correlation {
                let label =
                    phrase.trim_start_matches(|c: char| c.is_whitespace() || "（(：:".contains(c));
                if let Some(c) = patterns::correlation_level()
                    .captures(label)
                    .filter(|c| c.get(0).unwrap().start() == 0)
                {
                    let after = &label[c.get(0).unwrap().end()..];
                    if !after
                        .trim_start()
                        .starts_with(['%', '％', '→', '至', '~', '–'])
                        && signed(&c[1]).is_some_and(|v| v != rho)
                    {
                        report.block(Code::ArithmeticMismatch, &c[0], format!("用户原始情景的相关系数为{rho}，组合波动率为{base:.2}%。不要把中间情景称为原情景。"));
                    }
                }
            }
            if !shown {
                continue;
            }
            let mut changes = numbers::scan(phrase).filter(|n| n.unit == Unit::PercentagePoints);
            let Some(mut n) = changes.next() else {
                continue;
            };
            if changes.next().is_some() || patterns::denial().is_match(&phrase[..n.start]) {
                continue;
            }
            let prefix = &phrase[..n.start];
            let verb = prefix
                .rsplit(['，', '、', '：', '）', ')'])
                .next()
                .unwrap_or("");
            if ["权重", "收益", "单项", "单个", "资产A", "资产B"]
                .iter()
                .any(|s| verb.contains(s))
            {
                continue;
            }
            if ["下滑", "下降", "减少", "降低", "降", "低", "降幅"]
                .iter()
                .any(|v| verb.contains(v))
            {
                n.value = -n.value.abs();
            } else if !["升", "增", "提高", "高", "差值", "变化", "变动"]
                .iter()
                .any(|v| verb.contains(v))
                && !n.raw.starts_with(['+', '-', '−'])
            {
                continue;
            }
            if !numbers::rounded(delta, &n)
                && !numbers::rounded(
                    numbers::display(current, n.places) - numbers::display(base, n.places),
                    &n,
                )
            {
                report.block(Code::ArithmeticMismatch, line,
                    format!("原情景组合波动率为 {:.2}%，当前为 {:.2}%，差值为 {:+.2} 个百分点。请核对两轮题设与基准。",
                        numbers::display(base,2), numbers::display(current,2), numbers::display(delta,2)));
            }
        }
    }
}
