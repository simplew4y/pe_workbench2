use crate::{
    eval::{evaluate, Failure},
    CellRef, Decimal, Formula, Value, Workbook,
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};

#[derive(Debug, Serialize, Deserialize)]
pub struct TraceNode {
    pub cell: CellRef,
    pub formula: Option<String>,
    pub cached_value: Option<Value>,
    pub depth: usize,
    pub cycle: bool,
    pub children: Vec<TraceNode>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Trace {
    pub root: Option<TraceNode>,
    pub visited: usize,
    pub truncated: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    pub cell: CellRef,
    pub before_value: Option<Value>,
    pub after_value: Option<Value>,
    pub before: Option<Decimal>,
    pub after: Option<Decimal>,
    pub delta: Option<Decimal>,
    pub delta_pct: Option<Decimal>,
    pub reliable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Diagnostic {
    pub cell: CellRef,
    pub reason: String,
}
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct WhatIfResult {
    pub targets: Vec<Change>,
    pub recalculated_cells: usize,
    pub unsupported_formulas: Vec<Diagnostic>,
    pub cycle_cells: Vec<CellRef>,
    pub unreliable_cells: Vec<CellRef>,
    pub calculation_errors: Vec<Diagnostic>,
}
type Edges = HashMap<CellRef, Vec<CellRef>>;
// Two iterative DFS passes distinguish an actual cycle from its blocked descendants.
fn cycles(nodes: &HashSet<CellRef>, forward: &Edges, reverse: &Edges) -> HashSet<CellRef> {
    circular_components(nodes, forward, reverse)
        .into_iter()
        .flatten()
        .collect()
}

fn circular_components(
    nodes: &HashSet<CellRef>,
    forward: &Edges,
    reverse: &Edges,
) -> Vec<Vec<CellRef>> {
    let mut visited = HashSet::new();
    let mut finish = Vec::new();
    for start in nodes {
        if !visited.insert(start.clone()) {
            continue;
        }
        let mut stack = vec![(start, 0)];
        while let Some((v, i)) = stack.last_mut() {
            let ns = forward.get(*v).map(Vec::as_slice).unwrap_or(&[]);
            if let Some(next) = ns.get(*i) {
                *i += 1;
                if nodes.contains(next) && visited.insert(next.clone()) {
                    stack.push((next, 0))
                }
            } else {
                finish.push((*v).clone());
                stack.pop();
            }
        }
    }
    let mut found = Vec::new();
    visited.clear();
    for start in finish.iter().rev() {
        if !visited.insert(start.clone()) {
            continue;
        }
        let mut component = vec![];
        let mut stack = vec![start];
        while let Some(v) = stack.pop() {
            component.push(v.clone());
            for p in reverse.get(v).into_iter().flatten() {
                if nodes.contains(p) && visited.insert(p.clone()) {
                    stack.push(p)
                }
            }
        }
        if component.len() > 1 || forward.get(start).is_some_and(|v| v.contains(start)) {
            found.push(component)
        }
    }
    found
}
fn reachable(seeds: impl IntoIterator<Item = CellRef>, edges: &Edges) -> HashSet<CellRef> {
    let mut found = HashSet::new();
    let mut stack: Vec<_> = seeds.into_iter().collect();
    while let Some(r) = stack.pop() {
        if found.insert(r.clone()) {
            stack.extend(edges.get(&r).into_iter().flatten().cloned())
        }
    }
    found
}
impl Workbook {
    pub(crate) fn register(&mut self, r: CellRef, f: &Formula) {
        let mut deps = vec![];
        let problem = match &f.ast {
            Err(e) => Some(e.clone()),
            Ok(x) => {
                let geometry = x.references(&r.sheet, &mut deps).err();
                geometry.or_else(|| x.unsupported())
            }
        };
        for dep in &mut deps {
            if let Some(canonical) = self.sheet_name(&dep.sheet) {
                if canonical != dep.sheet {
                    dep.sheet = canonical.to_owned();
                }
            }
        }
        deps.sort_unstable();
        deps.dedup();
        for dep in &deps {
            self.downstream
                .entry(dep.clone())
                .or_default()
                .push(r.clone())
        }
        if let Some(e) = problem {
            self.invalid.insert(r.clone(), e);
        }
        self.upstream.insert(r, deps);
    }
    pub(crate) fn seal(&mut self) {
        for deps in self.downstream.values_mut() {
            deps.sort_unstable();
            deps.dedup()
        }
        // Only nodes left by Kahn can form cycles. Normal financial models need no SCC pass.
        let mut counts: HashMap<_, _> = self
            .upstream
            .iter()
            .map(|(c, inputs)| {
                (
                    c.clone(),
                    inputs
                        .iter()
                        .filter(|i| self.upstream.contains_key(*i))
                        .count(),
                )
            })
            .collect();
        let mut ready: Vec<_> = counts
            .iter()
            .filter(|(_, n)| **n == 0)
            .map(|(c, _)| c.clone())
            .collect();
        while let Some(c) = ready.pop() {
            counts.remove(&c);
            for n in self.downstream.get(&c).into_iter().flatten() {
                if let Some(k) = counts.get_mut(n) {
                    *k -= 1;
                    if *k == 0 {
                        ready.push(n.clone())
                    }
                }
            }
        }
        self.cycles = cycles(
            &counts.into_keys().collect(),
            &self.downstream,
            &self.upstream,
        );
        self.untrusted = reachable(
            self.invalid.keys().chain(&self.cycles).cloned(),
            &self.downstream,
        );
    }
    pub fn trace(&self, cell: &CellRef) -> Trace {
        self.trace_upstream(cell, 5, 256)
    }
    pub fn trace_upstream(&self, cell: &CellRef, max_depth: usize, max_cells: usize) -> Trace {
        struct Walk<'a> {
            wb: &'a Workbook,
            max: usize,
            cap: usize,
            used: usize,
            truncated: bool,
            path: HashSet<CellRef>,
        }
        impl Walk<'_> {
            fn node(&mut self, r: &CellRef, depth: usize) -> Option<TraceNode> {
                if self.used >= self.cap {
                    self.truncated = true;
                    return None;
                }
                self.used += 1;
                let cycle = !self.path.insert(r.clone());
                let mut children = vec![];
                if !cycle {
                    if let Some(deps) = self.wb.upstream.get(r) {
                        if depth < self.max {
                            for dep in deps {
                                if let Some(c) = self.node(dep, depth + 1) {
                                    children.push(c)
                                } else {
                                    break;
                                }
                            }
                        } else if !deps.is_empty() {
                            self.truncated = true
                        }
                    }
                    self.path.remove(r);
                }
                Some(TraceNode {
                    cell: r.clone(),
                    formula: self
                        .wb
                        .cell(r)
                        .and_then(|c| c.formula.as_ref())
                        .map(|f| f.text.clone()),
                    cached_value: self.wb.cell(r).map(|c| c.value.clone()),
                    depth,
                    cycle,
                    children,
                })
            }
        }
        let mut w = Walk {
            wb: self,
            max: max_depth.min(15),
            cap: max_cells,
            used: 0,
            truncated: false,
            path: HashSet::new(),
        };
        let resolved = self.resolved(cell);
        let cell = resolved.as_ref();
        let root = if self.cell(cell).is_some() {
            w.node(cell, 0)
        } else {
            None
        };
        Trace {
            root,
            visited: w.used,
            truncated: w.truncated,
        }
    }
    pub fn whatif(&self, overrides: &[(CellRef, Decimal)], targets: &[CellRef]) -> WhatIfResult {
        let values = overrides
            .iter()
            .map(|(r, n)| (r.clone(), Value::Number(*n)))
            .collect::<Vec<_>>();
        self.whatif_values(&values, targets)
    }
    /// Simulate a typed scenario without changing the book or its caches.
    /// The tool validates the requested cells and types against this workbook.
    pub fn whatif_values(
        &self,
        overrides: &[(CellRef, Value)],
        targets: &[CellRef],
    ) -> WhatIfResult {
        // An XLSX can contain values cached before its last input edits. Establish
        // the baseline for the whole affected branch, including its side inputs,
        // then recalculate only downstream cells for the scenario.
        let dirty = reachable(
            overrides.iter().map(|(r, _)| self.resolved(r).into_owned()),
            &self.downstream,
        );
        let roots = dirty
            .iter()
            .cloned()
            .chain(targets.iter().cloned())
            .collect::<Vec<_>>();
        let (_, baseline) = self.calculate_values(&[], &roots, None);
        self.calculate_values(overrides, targets, Some((dirty, &baseline)))
            .0
    }
    /// Recalculate requested formulas and their precedents from the original
    /// input cells, even when an uploaded workbook has old or empty caches.
    pub fn calculate(&self, targets: &[CellRef]) -> WhatIfResult {
        self.calculate_values(&[], targets, None).0
    }
    // Iteration is opt-in. Only accept an exact fixed point reached from two
    // independent starts. Never seed a circular formula from its cached value.
    // A transient division error at the zero start can resolve on the next
    // sweep, but no error, non-numeric value or partial sweep is publishable.
    fn fixed_point(
        &self,
        group: &[CellRef],
        external: impl Fn(&CellRef) -> Result<Value, Failure>,
        budget: &mut usize,
    ) -> Option<HashMap<CellRef, Value>> {
        let cost = group
            .iter()
            .map(|r| self.upstream.get(r).map_or(1, |v| v.len() + 1))
            .sum::<usize>();
        let mut solve = |seed, perturb_singular: bool| {
            let mut local: HashMap<_, _> = group
                .iter()
                .cloned()
                .map(|r| (r, Value::Number(seed)))
                .collect();
            for step in 0..self.iteration_limit {
                *budget = budget.checked_sub(cost)?;
                let mut changed = false;
                let mut incomplete = false;
                for r in group {
                    let ast = self.cell(r)?.formula.as_ref()?.ast.as_ref().ok()?;
                    let next = evaluate(ast, &r.sheet, &|d| {
                        let key = self.resolved(d);
                        local
                            .get(key.as_ref())
                            .cloned()
                            .map(Ok)
                            .unwrap_or_else(|| external(&key))
                    });
                    match next {
                        Ok(x @ Value::Number(_)) => {
                            if local[r] != x {
                                local.insert(r.clone(), x);
                                changed = true;
                            }
                        }
                        // A ratio may be undefined only at the origin.
                        // Perturb its starting value, never its actual formula.
                        Err(Failure::Excel(reason))
                            if step == 0 && perturb_singular && reason == "#DIV/0!" =>
                        {
                            local.insert(r.clone(), Value::Number(Decimal::new(1, 2)));
                            changed = true;
                            incomplete = true;
                        }
                        Err(Failure::Excel(_)) => incomplete = true,
                        _ => return None,
                    }
                }
                if !changed {
                    return (!incomplete).then_some(local);
                }
            }
            None
        };
        let a = solve(Decimal::ZERO, true)?;
        let b = solve(Decimal::ONE, false)?;
        // Each sweep must stabilize exactly. Independent decimal divisions
        // can settle one last digit apart. Require agreement to 20 places,
        // relative for values below one so a near-zero sign never flips.
        let agrees = a.iter().all(|(r, x)| {
            let (Value::Number(x), Value::Number(y)) = (x, &b[r]) else {
                return false;
            };
            x.checked_sub(*y)
                .is_some_and(|diff| diff.abs() <= Decimal::new(1, 20) * x.abs().min(Decimal::ONE))
        });
        agrees.then_some(a)
    }
    fn calculate_values(
        &self,
        overrides: &[(CellRef, Value)],
        targets: &[CellRef],
        scenario: Option<(HashSet<CellRef>, &HashMap<CellRef, Value>)>,
    ) -> (WhatIfResult, HashMap<CellRef, Value>) {
        let targets: Vec<_> = targets.iter().map(|r| self.resolved(r)).collect();
        let mut result = WhatIfResult::default();
        let mut values: HashMap<CellRef, Value> = HashMap::new();
        let mut blocked = HashSet::new();
        for (r, n) in overrides {
            let resolved = self.resolved(r);
            let r = resolved.as_ref();
            if self.sheets.contains_key(&r.sheet) {
                values.insert(r.clone(), n.clone());
            } else {
                blocked.insert(r.clone());
                result.calculation_errors.push(Diagnostic {
                    cell: r.clone(),
                    reason: "unknown worksheet".into(),
                });
            }
        }
        let (dirty, baseline) = match scenario {
            Some((dirty, values)) => (dirty, Some(values)),
            None => (
                reachable(targets.iter().map(|t| t.as_ref().clone()), &self.upstream),
                None,
            ),
        };
        let mut pending = HashMap::new();
        let mut ready = VecDeque::new();
        for cell in &dirty {
            if values.contains_key(cell) {
                continue;
            }
            let n = self
                .upstream
                .get(cell)
                .into_iter()
                .flatten()
                .filter(|d| dirty.contains(*d) && !values.contains_key(*d))
                .count();
            pending.insert(cell.clone(), n);
            if n == 0 {
                ready.push_back(cell.clone())
            }
        }
        let mut bad_roots = HashSet::new();
        // The static graph includes both arms of IF. Try unresolved nodes
        // with lazy reads after the ordinary topological queue drains.
        // Bound retries independently of workbook size and never use a dirty
        // formula's old cache to resolve a genuine cycle.
        // Bound work across all circular components, including large ranges.
        let mut iteration_budget = 2_000_000;
        for pass in 0..=8 {
            if pass > 0 {
                if pending.is_empty() {
                    break;
                }
                ready.extend(pending.keys().cloned());
            }
            let remaining = pending.len();
            while let Some(r) = ready.pop_front() {
                let Some(n) = pending.get(&r) else {
                    continue;
                };
                let speculative = *n > 0;
                if speculative && self.invalid.contains_key(&r) {
                    continue;
                }
                let deps = self.upstream.get(&r).map(Vec::as_slice).unwrap_or(&[]);
                let inaccessible = deps.iter().any(|d| {
                    blocked.contains(d)
                        || (!dirty.contains(d)
                            && self.untrusted.contains(d)
                            && !baseline.is_some_and(|m| m.contains_key(d)))
                });
                if inaccessible {
                    blocked.insert(r.clone());
                    for d in deps {
                        if !dirty.contains(d) && self.untrusted.contains(d) {
                            bad_roots.insert(d.clone());
                        }
                    }
                } else if self.invalid.contains_key(&r) {
                    bad_roots.insert(r.clone());
                    blocked.insert(r.clone());
                } else if let Some(f) = self.cell(&r).and_then(|c| c.formula.as_ref()) {
                    result.recalculated_cells += 1;
                    let get = |d: &CellRef| {
                        let resolved = self.resolved(d);
                        let d = resolved.as_ref();
                        if let Some(x) = values.get(d) {
                            return Ok(x.clone());
                        }
                        if !self.sheets.contains_key(&d.sheet) {
                            return Err(Failure::Excel("#REF!".into()));
                        }
                        match self.cell(d) {
                            Some(c) if c.formula.is_some() => baseline
                                .filter(|_| !dirty.contains(d))
                                .and_then(|b| b.get(d))
                                .cloned()
                                .ok_or_else(|| {
                                    Failure::Unreliable(format!("无法重算上游公式 {d}"))
                                }),
                            Some(c) => Ok(c.value.clone()),
                            None => Ok(Value::Blank),
                        }
                    };
                    match evaluate(f.ast.as_ref().unwrap(), &r.sheet, &get) {
                        Ok(v) => {
                            values.insert(r.clone(), v);
                        }
                        Err(Failure::Excel(reason)) => {
                            result.calculation_errors.push(Diagnostic {
                                cell: r.clone(),
                                reason: reason.clone(),
                            });
                            values.insert(r.clone(), Value::Error(reason));
                        }
                        Err(Failure::Unreliable(_)) if speculative => {
                            result.recalculated_cells -= 1;
                            continue;
                        }
                        Err(Failure::Unreliable(reason)) => {
                            result.calculation_errors.push(Diagnostic {
                                cell: r.clone(),
                                reason,
                            });
                            blocked.insert(r.clone());
                        }
                    }
                }
                pending.remove(&r);
                for d in self.downstream.get(&r).into_iter().flatten() {
                    if let Some(n) = pending.get_mut(d) {
                        *n -= 1;
                        if *n == 0 {
                            ready.push_back(d.clone())
                        }
                    }
                }
            }
            if pass > 0 && pending.len() == remaining {
                if self.iteration_limit == 0 || pass == 8 || iteration_budget == 0 {
                    break;
                }
                let nodes = pending.keys().cloned().collect();
                let mut groups = circular_components(&nodes, &self.downstream, &self.upstream);
                for g in &mut groups {
                    g.sort();
                }
                groups.sort();
                for group in groups {
                    if group.iter().any(|r| self.invalid.contains_key(r)) {
                        continue;
                    }
                    let external = |d: &CellRef| {
                        if let Some(v) = values.get(d) {
                            return Ok(v.clone());
                        }
                        if !self.sheets.contains_key(&d.sheet) || blocked.contains(d) {
                            return Err(Failure::Unreliable(d.to_string()));
                        }
                        match self.cell(d) {
                            Some(c) if c.formula.is_some() => baseline
                                .filter(|_| !dirty.contains(d))
                                .and_then(|b| b.get(d))
                                .cloned()
                                .ok_or_else(|| Failure::Unreliable(d.to_string())),
                            Some(c) => Ok(c.value.clone()),
                            None => Ok(Value::Blank),
                        }
                    };
                    let Some(solved) = self.fixed_point(&group, external, &mut iteration_budget)
                    else {
                        continue;
                    };
                    result.recalculated_cells += solved.len();
                    values.extend(solved);
                    for r in &group {
                        pending.remove(r);
                    }
                    for r in group {
                        for d in self.downstream.get(&r).into_iter().flatten() {
                            if let Some(n) = pending.get_mut(d) {
                                *n -= 1;
                            }
                        }
                    }
                }
                if pending.len() == remaining {
                    break;
                }
            }
        }
        let leftovers: HashSet<_> = pending.into_keys().collect();
        let mut loop_nodes = cycles(&leftovers, &self.downstream, &self.upstream);
        blocked.extend(leftovers);
        for target in &targets {
            let r = target.as_ref();
            if !dirty.contains(r)
                && self.untrusted.contains(r)
                && !baseline.is_some_and(|m| m.contains_key(r))
            {
                bad_roots.insert(r.clone());
                blocked.insert(r.clone());
            }
        }
        let mut bad_formulas = HashSet::new();
        while let Some(r) = bad_roots.iter().next().cloned() {
            bad_roots.remove(&r);
            let mut stack = vec![r];
            let mut seen = HashSet::new();
            while let Some(c) = stack.pop() {
                if !seen.insert(c.clone()) || values.contains_key(&c) {
                    continue;
                }
                if self.invalid.contains_key(&c) {
                    bad_formulas.insert(c.clone());
                }
                if self.cycles.contains(&c) {
                    loop_nodes.insert(c.clone());
                }
                stack.extend(
                    self.upstream
                        .get(&c)
                        .into_iter()
                        .flatten()
                        .filter(|p| self.untrusted.contains(*p))
                        .cloned(),
                );
            }
        }
        for r in &blocked {
            if self.invalid.contains_key(r) {
                bad_formulas.insert(r.clone());
            }
        }
        for target in &targets {
            let r = target.as_ref();
            let c = self.cell(r);
            let before_value = match (c, baseline) {
                (Some(c), Some(b)) if c.formula.is_some() => b.get(r).cloned(),
                _ => c.map(|x| x.value.clone()),
            };
            let after_value = if blocked.contains(r) {
                None
            } else {
                values
                    .get(r)
                    .cloned()
                    .or_else(|| before_value.clone())
                    .filter(|v| !matches!(v, Value::Error(_) | Value::Blank))
            };
            let before = before_value.as_ref().and_then(Value::decimal);
            let after = after_value.as_ref().and_then(Value::decimal);
            let reliable = after_value.is_some()
                && (baseline.is_none()
                    || !matches!(before_value, None | Some(Value::Error(_) | Value::Blank)));
            let delta = after.zip(before).and_then(|(a, b)| a.checked_sub(b));
            let delta_pct = delta
                .zip(before)
                .and_then(|(d, b)| d.checked_div(b)?.checked_mul(Decimal::ONE_HUNDRED));
            result.targets.push(Change {
                cell: r.clone(),
                before_value,
                after_value,
                before,
                after,
                delta,
                delta_pct,
                reliable,
            });
            if !reliable {
                blocked.insert(r.clone());
            }
        }
        result.unsupported_formulas = bad_formulas
            .into_iter()
            .map(|cell| Diagnostic {
                reason: self.invalid[&cell].clone(),
                cell,
            })
            .collect();
        result
            .unsupported_formulas
            .sort_by(|a, b| a.cell.cmp(&b.cell));
        result.cycle_cells = loop_nodes.into_iter().collect();
        result.cycle_cells.sort();
        result.unreliable_cells = blocked.into_iter().collect();
        result.unreliable_cells.sort();
        result
            .calculation_errors
            .sort_by(|a, b| a.cell.cmp(&b.cell));
        (result, values)
    }
}
