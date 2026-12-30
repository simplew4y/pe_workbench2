//! Scenario calculations shared by the chat tool and interactive worksheet.
//! Percent fields use percentage points (12 means 12%). No implicit market data.
use rust_decimal::{Decimal as D, MathematicalOps};
use serde::{Deserialize, Serialize};

type Result<T> = std::result::Result<T, &'static str>;
const RANGE: &str = "输入过大或分母过小，无法可靠计算";
const HUNDRED: D = D::ONE_HUNDRED;
const ONE: D = D::ONE;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Scenario {
    Dcf {
        fcff: D,
        growth_pct: D,
        years: u32,
        discount_pct: D,
        terminal_pct: D,
        net_debt: D,
        shares: D,
    },
    Margin {
        price: D,
        unit_cost: D,
        volume_change_pct: D,
        price_change_pct: D,
        cost_change_pct: D,
    },
    Capacity {
        capacity_change_pct: D,
        old_utilization_pct: D,
        utilization_pct: D,
        old_yield_pct: D,
        yield_pct: D,
    },
    Portfolio {
        weight_a_pct: D,
        return_a_pct: D,
        return_b_pct: D,
        volatility_a_pct: D,
        volatility_b_pct: D,
        correlation: D,
    },
}

#[derive(Debug, Serialize)]
pub struct Metric {
    pub key: &'static str,
    pub label: &'static str,
    pub value: Option<D>,
    pub unit: &'static str,
    pub formula: &'static str,
}

#[derive(Debug, Serialize)]
pub struct Calculation {
    pub inputs: Scenario,
    pub metrics: Vec<Metric>,
    pub assumptions: &'static str,
    pub warnings: Vec<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct Sensitivity {
    pub metric: &'static str,
    pub row: &'static str,
    pub column: &'static str,
    pub rows: Vec<D>,
    pub columns: Vec<D>,
    pub values: Vec<Vec<Option<D>>>,
}

impl Calculation {
    fn add(
        &mut self,
        key: &'static str,
        label: &'static str,
        value: impl Into<Option<D>>,
        unit: &'static str,
        formula: &'static str,
    ) {
        self.metrics.push(Metric {
            key,
            label,
            value: value.into(),
            unit,
            formula,
        })
    }
    pub fn value(&self, key: &str) -> Option<D> {
        self.metrics
            .iter()
            .find(|m| m.key == key)
            .and_then(|m| m.value)
    }

    /// Each point reruns the same model. Never extrapolate an invalid
    /// discount rate or correlations outside the feasible domain.
    pub fn sensitivity(&self) -> Result<Sensitivity> {
        let (metric, row, column, y, x, dy, dx) = match self.inputs {
            Scenario::Dcf {
                discount_pct,
                terminal_pct,
                ..
            } => (
                "per_share",
                "折现率 %",
                "永续增速 %",
                discount_pct,
                terminal_pct,
                ONE,
                D::new(5, 1),
            ),
            Scenario::Margin {
                volume_change_pct,
                price_change_pct,
                ..
            } => (
                "gross_change_pct",
                "销量变化 %",
                "单价变化 %",
                volume_change_pct,
                price_change_pct,
                D::from(10),
                D::from(5),
            ),
            Scenario::Capacity {
                utilization_pct,
                yield_pct,
                ..
            } => (
                "output_change_pct",
                "新利用率 %",
                "新良率 %",
                utilization_pct,
                yield_pct,
                D::from(5),
                D::new(25, 1),
            ),
            Scenario::Portfolio {
                weight_a_pct,
                correlation,
                ..
            } => (
                "volatility_pct",
                "A 权重 %",
                "相关系数",
                weight_a_pct,
                correlation,
                D::from(10),
                D::new(25, 2),
            ),
        };
        let offsets = |middle: D, step: D| {
            (-2..=2)
                .map(|n| middle.checked_add(step * D::from(n)).ok_or(RANGE))
                .collect::<Result<Vec<_>>>()
        };
        let rows = offsets(y, dy)?;
        let columns = offsets(x, dx)?;
        let mut values = vec![];
        for &r in &rows {
            let mut line = vec![];
            for &c in &columns {
                let mut input = self.inputs;
                match &mut input {
                    Scenario::Dcf {
                        discount_pct,
                        terminal_pct,
                        ..
                    } => {
                        *discount_pct = r;
                        *terminal_pct = c;
                    }
                    Scenario::Margin {
                        volume_change_pct,
                        price_change_pct,
                        ..
                    } => {
                        *volume_change_pct = r;
                        *price_change_pct = c;
                    }
                    Scenario::Capacity {
                        utilization_pct,
                        yield_pct,
                        ..
                    } => {
                        *utilization_pct = r;
                        *yield_pct = c;
                    }
                    Scenario::Portfolio {
                        weight_a_pct,
                        correlation,
                        ..
                    } => {
                        *weight_a_pct = r;
                        *correlation = c;
                    }
                }
                line.push(input.calculate().ok().and_then(|v| v.value(metric)));
            }
            values.push(line);
        }
        Ok(Sensitivity {
            metric,
            row,
            column,
            rows,
            columns,
            values,
        })
    }
}

fn ratio_pct(value: D, base: D) -> Result<D> {
    value
        .checked_div(base)
        .and_then(|v| v.checked_mul(HUNDRED))
        .ok_or(RANGE)
}

/// Same single-period weighting for expected and realized returns. Squared
/// weights belong to variance, not to an asset's contribution to return.
pub fn weighted_return_pct(weight_a_pct: D, return_a_pct: D, return_b_pct: D) -> Result<D> {
    if !(D::ZERO..=HUNDRED).contains(&weight_a_pct) {
        return Err("双资产多头组合的 A 权重须在 0% 至 100% 之间");
    }
    let a = weight_a_pct / HUNDRED;
    a.checked_mul(return_a_pct)
        .and_then(|x| x.checked_add((ONE - a).checked_mul(return_b_pct)?))
        .ok_or(RANGE)
}

impl Scenario {
    pub fn calculate(self) -> Result<Calculation> {
        let mut output = Calculation {
            inputs: self,
            metrics: vec![],
            assumptions: "",
            warnings: vec![],
        };
        match self {
            Self::Dcf {
                fcff,
                growth_pct,
                years,
                discount_pct,
                terminal_pct,
                net_debt,
                shares,
            } => {
                if !(1..=30).contains(&years) {
                    return Err("显式预测期须为 1 至 30 个完整年度");
                }
                if fcff <= D::ZERO || shares <= D::ZERO {
                    return Err("恒定增速模型要求基期企业自由现金流和股数均为正数");
                }
                if growth_pct <= -HUNDRED || terminal_pct <= -HUNDRED {
                    return Err("增长率须大于 −100%");
                }
                if discount_pct <= terminal_pct {
                    return Err("折现率须高于永续增速，当前假设下没有有限的永续增长估值");
                }
                let spread = discount_pct.checked_sub(terminal_pct).ok_or(RANGE)? / HUNDRED;
                let mut cf = fcff;
                let mut discount = ONE;
                let mut explicit = D::ZERO;
                for _ in 0..years {
                    cf = cf.checked_mul(ONE + growth_pct / HUNDRED).ok_or(RANGE)?;
                    discount = discount
                        .checked_mul(ONE + discount_pct / HUNDRED)
                        .ok_or(RANGE)?;
                    let pv = cf.checked_div(discount).ok_or(RANGE)?;
                    explicit = explicit.checked_add(pv).ok_or(RANGE)?;
                }
                let next = cf.checked_mul(ONE + terminal_pct / HUNDRED).ok_or(RANGE)?;
                let terminal = next.checked_div(spread).ok_or(RANGE)?;
                let pv = terminal.checked_div(discount).ok_or(RANGE)?;
                let ev = explicit.checked_add(pv).ok_or(RANGE)?;
                let equity = ev.checked_sub(net_debt).ok_or(RANGE)?;
                output.assumptions="现金流在年末发生，显式期按恒定增速增长。现金流、净债务与股数使用同一数量级。仅扣除净债务，其他非经营性项目未另调。";
                output.add(
                    "explicit_pv",
                    "显式期现值",
                    explicit,
                    "",
                    "Σ FCFFₜ ÷ (1+WACC)ᵗ",
                );
                output.add(
                    "terminal_cf",
                    "永续期首年现金流",
                    next,
                    "",
                    "末年 FCFF × (1+g)",
                );
                output.add(
                    "terminal_value",
                    "期末终值",
                    terminal,
                    "",
                    "永续期首年现金流 ÷ (WACC−g)",
                );
                output.add("terminal_pv", "终值现值", pv, "", "期末终值 ÷ (1+WACC)ⁿ");
                output.add("ev", "企业价值", ev, "", "显式期现值 + 终值现值");
                output.add("equity", "股权价值", equity, "", "企业价值 − 净债务");
                output.add(
                    "per_share",
                    "每股价值",
                    equity.checked_div(shares).ok_or(RANGE)?,
                    "",
                    "股权价值 ÷ 股数",
                );
                let share = ratio_pct(pv, ev)?;
                output.add(
                    "terminal_share_pct",
                    "终值现值占比",
                    share,
                    "%",
                    "终值现值 ÷ 企业价值",
                );
                if share >= D::from(75) {
                    output
                        .warnings
                        .push("终值现值占比达到 75% 或以上，请对照折现率和永续增速的敏感性。");
                }
                if equity <= D::ZERO {
                    output.warnings.push(
                        "扣除净债务后结果非正。请核查偿债及重组假设，不能把该结果当作交易价格。",
                    );
                }
            }
            Self::Margin {
                price,
                unit_cost,
                volume_change_pct,
                price_change_pct,
                cost_change_pct,
            } => {
                if price <= D::ZERO || unit_cost < D::ZERO {
                    return Err("原售价须为正数，原单位成本不能为负");
                }
                if price_change_pct <= -HUNDRED
                    || volume_change_pct < -HUNDRED
                    || cost_change_pct < -HUNDRED
                {
                    return Err("新售价须为正数，销量与成本不能降至负值");
                }
                let q = ONE + volume_change_pct / HUNDRED;
                let p = price
                    .checked_mul(ONE + price_change_pct / HUNDRED)
                    .ok_or(RANGE)?;
                let cost = unit_cost
                    .checked_mul(ONE + cost_change_pct / HUNDRED)
                    .ok_or(RANGE)?;
                let before = price - unit_cost;
                let unit = p - cost;
                let rev = q.checked_mul(p).ok_or(RANGE)?;
                let gross = q.checked_mul(unit).ok_or(RANGE)?;
                let margin = ratio_pct(unit, p)?;
                let base = ratio_pct(before, price)?;
                output.assumptions="基期销量归一为 1，按相同产品、币种和成本口径比较。不含期间费用、税项及产品组合变化。";
                output.add("price", "新单价", p, "", "原单价 × (1+单价变化率)");
                output.add(
                    "cost",
                    "新单位成本",
                    cost,
                    "",
                    "原单位成本 × (1+单位成本变化率)",
                );
                output.add(
                    "gross_per_unit",
                    "新单位毛利",
                    unit,
                    "",
                    "新单价 − 新单位成本",
                );
                output.add(
                    "revenue_change_pct",
                    "收入变化",
                    ratio_pct(rev.checked_sub(price).ok_or(RANGE)?, price)?,
                    "%",
                    "销量倍率 × 新单价 ÷ 原单价 − 1",
                );
                let delta = gross.checked_sub(before).ok_or(RANGE)?;
                output.add(
                    "gross_delta",
                    "毛利额差额",
                    delta,
                    "",
                    "销量倍率 × 新单位毛利 − 原单位毛利",
                );
                let change = if before > D::ZERO {
                    Some(ratio_pct(delta, before)?)
                } else {
                    output
                        .warnings
                        .push("基期毛利非正，增速没有可比意义，请看差额。");
                    None
                };
                output.add(
                    "gross_change_pct",
                    "毛利额变化",
                    change,
                    "%",
                    "毛利额差额 ÷ 原毛利额",
                );
                output.add(
                    "base_margin_pct",
                    "原毛利率",
                    base,
                    "%",
                    "原单位毛利 ÷ 原单价",
                );
                if q.is_zero() {
                    output
                        .warnings
                        .push("新销量为零，没有可定义的当期销售毛利率。");
                }
                output.add(
                    "margin_pct",
                    "新毛利率",
                    (!q.is_zero()).then_some(margin),
                    "%",
                    "新毛利额 ÷ 新收入",
                );
                output.add(
                    "margin_delta_pp",
                    "毛利率变化",
                    (!q.is_zero()).then_some(margin.checked_sub(base).ok_or(RANGE)?),
                    "个百分点",
                    "新毛利率 − 原毛利率",
                );
            }
            Self::Capacity {
                capacity_change_pct,
                old_utilization_pct,
                utilization_pct,
                old_yield_pct,
                yield_pct,
            } => {
                if capacity_change_pct < -HUNDRED {
                    return Err("产能降幅不能超过 100%");
                }
                if [
                    old_yield_pct,
                    yield_pct,
                    old_utilization_pct,
                    utilization_pct,
                ]
                .iter()
                .any(|v| !(D::ZERO..=HUNDRED).contains(v))
                {
                    return Err("本模型按理论最大产能计算，利用率和良率须在 0% 至 100% 之间");
                }
                let old = old_utilization_pct * old_yield_pct / HUNDRED;
                let capacity = HUNDRED.checked_add(capacity_change_pct).ok_or(RANGE)?;
                let actual = capacity
                    .checked_mul(utilization_pct / HUNDRED)
                    .ok_or(RANGE)?;
                let new = actual.checked_mul(yield_pct / HUNDRED).ok_or(RANGE)?;
                let growth = if old.is_zero() {
                    output
                        .warnings
                        .push("基期合格产出为零，无法定义增长率。请查看两期绝对产出。");
                    None
                } else {
                    Some(ratio_pct(new.checked_sub(old).ok_or(RANGE)?, old)?)
                };
                let required = if actual.is_zero() {
                    None
                } else {
                    Some(ratio_pct(old, actual)?)
                };
                if required.is_some_and(|v| v > HUNDRED) || actual.is_zero() && !old.is_zero() {
                    output
                        .warnings
                        .push("按当前产能和利用率，即使良率达到 100% 也无法达到原合格产出。");
                }
                output.assumptions="以基期理论产能为 100，利用率与良率按同一生产线、同一产品和同一期间口径计算。合格产出按生产口径计算。";
                output.add(
                    "capacity",
                    "新理论产能",
                    capacity,
                    "",
                    "100 × (1+产能变化率)",
                );
                output.add(
                    "old_output",
                    "原合格产出",
                    old,
                    "",
                    "100 × 原利用率 × 原良率",
                );
                output.add(
                    "new_output",
                    "新合格产出",
                    new,
                    "",
                    "新理论产能 × 新利用率 × 新良率",
                );
                output.add(
                    "output_change_pct",
                    "合格产出变化",
                    growth,
                    "%",
                    "新合格产出 ÷ 原合格产出 − 1",
                );
                output.add(
                    "required_yield_pct",
                    "保持原产出所需良率",
                    required,
                    "%",
                    "原合格产出 ÷ (新理论产能 × 新利用率)",
                );
            }
            Self::Portfolio {
                weight_a_pct,
                return_a_pct,
                return_b_pct,
                volatility_a_pct,
                volatility_b_pct,
                correlation,
            } => {
                let expected = weighted_return_pct(weight_a_pct, return_a_pct, return_b_pct)?;
                if !(-ONE..=ONE).contains(&correlation) {
                    return Err("相关系数须在 −1 至 1 之间");
                }
                if volatility_a_pct < D::ZERO || volatility_b_pct < D::ZERO {
                    return Err("波动率不能为负数");
                }
                let a = weight_a_pct / HUNDRED;
                let b = ONE - a;
                let x = a.checked_mul(volatility_a_pct).ok_or(RANGE)?;
                let y = b.checked_mul(volatility_b_pct).ok_or(RANGE)?;
                // Equivalent to x²+y²+2ρxy, stable even at perfect negative correlation.
                let variance = (x - y)
                    .checked_mul(x - y)
                    .and_then(|v| {
                        v.checked_add(
                            x.checked_mul(y)?
                                .checked_mul(D::TWO * (ONE + correlation))?,
                        )
                    })
                    .ok_or(RANGE)?;
                let sigma = variance.sqrt().ok_or(RANGE)?;
                output.assumptions="两项资产均为多头，权重合计 100%，收益率与波动率采用相同周期。波动率指该周期收益率的标准差。";
                output.add(
                    "weight_b_pct",
                    "B 权重",
                    HUNDRED - weight_a_pct,
                    "%",
                    "100% − A 权重",
                );
                output.add("return_pct", "组合预期收益率", expected, "%", "w₁r₁ + w₂r₂");
                output.add(
                    "variance",
                    "组合方差",
                    variance / D::from(10000),
                    "",
                    "x² + y² + 2ρxy，x 和 y 为权重乘波动率（小数）",
                );
                output.add(
                    "volatility_pct",
                    "组合波动率",
                    sigma,
                    "%",
                    "组合方差的平方根",
                );
                output.add(
                    "perfect_corr_pct",
                    "完全正相关波动率",
                    x.checked_add(y).ok_or(RANGE)?,
                    "%",
                    "ρ = 1 时，w₁σ₁ + w₂σ₂",
                );
            }
        }
        Ok(output)
    }
}
