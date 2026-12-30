//! Rank only already-read, version-matched passages. Previous answers are
//! useful for locating pages, never for supplying their content.
use super::{excerpt, page_focus, read};
use pe_verify::{Receipt, VerifyRequest};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn words(s: &str) -> impl Iterator<Item = [char; 2]> + '_ {
    // Fold common financial labels for matching only. The original text,
    // numbers and spelling in every excerpt are taken from the receipt.
    let mut previous = None;
    s.chars()
        .filter(|c| !c.is_whitespace())
        .filter_map(move |c| {
            let ch = match c {
                '營' => '营',
                '務' => '务',
                '銷' => '销',
                '長' => '长',
                '現' => '现',
                '業' => '业',
                '變' => '变',
                '動' => '动',
                '資' => '资',
                '產' => '产',
                '備' => '备',
                '庫' => '库',
                '潤' => '润',
                '廣' => '广',
                '淨' => '净',
                '總' => '总',
                '計' => '计',
                '報' => '报',
                '價' => '价',
                '費' => '费',
                '際' => '际',
                '調' => '调',
                '證' => '证',
                '應' => '应',
                '賬' | '帳' => '账',
                '門' => '门',
                '數' => '数',
                '風' => '风',
                '險' => '险',
                '單' => '单',
                '購' => '购',
                '復' | '複' => '复',
                '較' => '较',
                '會' => '会',
                '轉' => '转',
                '結' => '结',
                '構' => '构',
                '經' => '经',
                '權' => '权',
                '發' => '发',
                c => c.to_ascii_lowercase(),
            };
            if !ch.is_alphabetic() {
                previous = None;
                return None;
            }
            let p = previous.replace(ch)?;
            Some([p, ch])
        })
}

// If the user asks about a new statement line item, ranking only already
// read pages cannot recover it. Re-run the local locator on that file.
pub(super) fn needs_lookup(q: &str, file: &str, previous: &[Receipt]) -> bool {
    if super::contains_any(
        q,
        &[
            "仅按",
            "只用上",
            "上轮内容",
            "不用查",
            "无需查",
            "不查",
            "不用数据",
            "不补造",
        ],
    ) {
        return false;
    }
    let sought = [
        "合同负债",
        "信用减值",
        "商誉",
        "受限资金",
        "应收账款",
        "应收票据",
        "短期借款",
        "长期借款",
        "折旧摊销",
        "少数股东",
        "公允价值",
        "股份支付",
        "资本开支",
        "营业成本",
        "分部收入",
        "采购价",
        "电芯成本",
        "存货跌价",
        "销售费用",
        "研发费用",
        "前五大",
        "现金股利",
        "分红总额",
        "经营现金流",
        "毛利率",
        "递延收入",
        "在手订单",
    ];
    sought.iter().filter(|k| q.contains(**k)).any(|key| {
        !previous.iter().any(|r| {
            r.name == "pdf_read"
                && r.result["file"] == file
                && read(r)
                && r.result["text"].as_str().is_some_and(|text| {
                    text.lines().any(|line| {
                        let parts = words(line).collect::<BTreeSet<_>>();
                        words(key).all(|part| parts.contains(&part))
                    })
                })
        })
    })
}

struct Query {
    weights: BTreeMap<[char; 2], usize>,
    requested: BTreeSet<u64>,
    cited: BTreeSet<u64>,
}
impl Query {
    fn new(req: &VerifyRequest) -> Self {
        let mut weights = BTreeMap::new();
        for q in req.prior_questions.iter().rev().take(6) {
            for key in words(q) {
                weights.insert(key, 1);
            }
        }
        for key in words(&req.question) {
            weights.insert(key, 5);
        }
        let requested = pe_verify::markdown::page_numbers(&req.question).collect();
        // Bare page numbers cannot identify a source in a multi-document comparison.
        let cited = req
            .prior_answers
            .iter()
            .rev()
            .take(6)
            .filter(|_| req.materials.len() == 1 && req.prior_anchors.is_empty())
            .flat_map(|text| pe_verify::markdown::page_numbers(text))
            .collect();
        Self {
            weights,
            requested,
            cited,
        }
    }

    fn focus(&self, text: &str, page: Option<u64>, focus: &mut Vec<usize>) -> usize {
        let mut lines = vec![];
        for (index, line) in text.lines().enumerate() {
            let mut seen = BTreeSet::new();
            let score: usize = words(line)
                .filter_map(|kw| self.weights.get(&kw).filter(|_| seen.insert(kw)))
                .copied()
                .sum();
            if score > 0 {
                let numeric = line.chars().any(|c| c.is_ascii_digit());
                lines.push((score * (1 + usize::from(numeric)), std::cmp::Reverse(index)));
            }
        }
        lines.sort_unstable_by(|a, b| b.cmp(a));
        let mut score = lines.iter().take(4).map(|x| x.0).sum::<usize>().min(145);
        if let Some(p) = page {
            if self.requested.contains(&p) {
                score += 500;
            }
            if self.cited.contains(&p) {
                score += 40;
            }
        }
        // Keep table headings, monetary units and comparative restatements
        // next to a selected data row even on a long physical page.
        if let Some(header) = pe_verify::evidence::quarterly_heading(text) {
            focus.insert(0, header);
        }
        for (i, _) in text
            .lines()
            .enumerate()
            .filter(|(_, s)| {
                let t = s.trim();
                t.starts_with("单位：")
                    || t.starts_with("单位:")
                    || t.starts_with("單位：")
                    || t.contains("止年度")
                    || t.contains("止三個月")
                    || t.contains("止三个月")
                    || ["第一季", "第二季", "第三季", "第四季"]
                        .iter()
                        .any(|cue| t.contains(cue))
                    || t.contains("追溯调整")
                    || t.contains("毛利率比上")
                    || t.contains("本年比上年")
            })
            .take(3)
        {
            focus.push(i);
        }
        for (_, std::cmp::Reverse(i)) in lines.iter().take(7) {
            if !focus.contains(i) {
                focus.push(*i);
            }
        }
        score
    }
}

struct Passage<'a> {
    receipt: &'a Receipt,
    score: usize,
    text: String,
    focus: Vec<usize>,
    current: bool,
}

fn material_text(v: &Value) -> Option<String> {
    if let Some(text) = v["text"].as_str().filter(|s| !s.trim().is_empty()) {
        return Some(pe_verify::aligned_page(text, v).into_owned());
    }
    if v["tables"].is_array() {
        return Some(v["tables"].to_string());
    }
    if let Some(lines) = v["lines"].as_array() {
        return Some(
            lines
                .iter()
                .map(|l| format!("L{} {}", l["line"], l["text"].as_str().unwrap_or("")))
                .collect::<Vec<_>>()
                .join("\n"),
        );
    }
    let cells = v["cells"].as_array()?;
    Some(
        cells
            .iter()
            .filter(|c| c["reliable"] != false)
            .map(|c| {
                let mut line = [
                    "cell",
                    "entity",
                    "metric",
                    "period",
                    "basis_type",
                    "currency",
                    "unit",
                    "display",
                ]
                .iter()
                .map(|k| &c[*k])
                .filter(|v| !v.is_null() && *v != "")
                .map(|v| v.as_str().map_or_else(|| v.to_string(), str::to_owned))
                .collect::<Vec<_>>()
                .join(" | ");
                if let (Some(formula), Some(status)) =
                    (c["formula"].as_str(), c["cache_status"].as_str())
                {
                    let cached = match status {
                        "missing" => "未保存",
                        "matches_recalculation" => "与重算值一致",
                        _ => c["cachedValue"].as_str().unwrap_or("未知"),
                    };
                    line.push_str(&format!(
                        " | 公式={formula} | 重算值={} | 原表缓存={cached}",
                        c["value"].as_str().unwrap_or("未知")
                    ));
                }
                line
            })
            .collect::<Vec<_>>()
            .join("\n"),
    )
}

/// A few high-relevance table rows accompany, never replace, the source
/// excerpt. The same parser feeds local verification and the project index.
fn table_context(receipt: &Receipt, query: &Query, limit: usize) -> Vec<Value> {
    if receipt.name != "pdf_read" || limit < 100 {
        return vec![];
    }
    let mut cells = pe_verify::evidence::source_cells(receipt)
        .into_iter()
        .filter_map(|cell| {
            let score: usize = words(&cell.metric)
                .filter_map(|w| query.weights.get(&w))
                .sum();
            let origin = cell.origin?;
            (score > 0).then(|| {
                (
                    score,
                    json!([
                        cell.locator,
                        cell.entity,
                        origin.row_label,
                        origin.headers,
                        cell.period,
                        origin.measure,
                        origin.raw_text,
                        cell.unit,
                        cell.currency
                    ]),
                )
            })
        })
        .collect::<Vec<_>>();
    cells.sort_by_key(|c| std::cmp::Reverse(c.0));
    let mut spent = 0;
    cells
        .into_iter()
        .take(9)
        .map(|(_, v)| v)
        .take_while(|v| {
            spent += v.to_string().chars().count();
            spent <= limit
        })
        .collect()
}
/// A small reserved share prevents the last long page from pushing out
/// earlier, relevant evidence. Spend unused space on the top passages first.
pub(crate) fn context(req: &VerifyRequest) -> Vec<Value> {
    let query = Query::new(req);
    let mut seen = BTreeSet::new();
    let mut sources = vec![];
    for (current, r) in req
        .evidence
        .iter()
        .map(|r| (true, r))
        .chain(req.previous_evidence.iter().rev().map(|r| (false, r)))
    {
        if !read(r) {
            continue;
        }
        let v = &r.result;
        let Some(file) = v["file"].as_str() else {
            continue;
        };
        if !req
            .materials
            .get(file)
            .is_some_and(|m| v["sha256"] == m.sha256 && v["version"] == m.version)
        {
            continue;
        }
        let page = v["page"].as_u64();
        if !seen.insert((
            file,
            page,
            r.args["address"].as_str(),
            r.args["keyword"].as_str(),
            r.args["start"].as_u64(),
            r.args["count"].as_u64(),
            r.args["offset"].as_u64().unwrap_or(0),
        )) {
            continue;
        }
        let Some(text) = material_text(v) else {
            continue;
        };
        let mut focus = page_focus(req, v);
        let mut cited_lines = Vec::new();
        if let Some(lines) = v["lines"].as_array() {
            for (i, line) in lines.iter().enumerate() {
                if let Some(n) = line["line"].as_u64() {
                    if req.prior_anchors.contains(&format!("line:{file}#L{n}")) {
                        cited_lines.push(i);
                    }
                }
            }
        }
        let linked = !cited_lines.is_empty()
            || page.is_some_and(|p| req.prior_anchors.contains(&format!("page:{file}#{p}")))
            || v["cells"].as_array().into_iter().flatten().any(|cell| {
                cell["cell"].as_str().is_some_and(|address| {
                    req.prior_anchors
                        .contains(&format!("cell:{file}#{address}"))
                })
            });
        let score = query.focus(&text, page, &mut focus)
            + if current { 80 } else { 0 }
            + if linked { 40 } else { 0 };
        focus.splice(0..0, cited_lines);
        sources.push(Passage {
            receipt: r,
            score,
            text,
            focus,
            current,
        });
    }
    let mut budget = if sources.iter().any(|s| s.current) {
        17500usize
    } else {
        8600usize
    };
    sources.sort_by_key(|s| std::cmp::Reverse(s.score));
    sources.truncate(20);
    let mut parts = Vec::new();
    let count = sources.len();
    for (i, s) in sources.into_iter().enumerate() {
        let v = &s.receipt.result;
        let slots = count - i;
        let share = budget / slots;
        let cap = if s.current { 2300 } else { 1400 };
        let allowance = (share + share / 3)
            .min(cap)
            .min(budget.saturating_sub((slots - 1) * 300));
        let rows = table_context(s.receipt, &query, allowance / 3);
        let used = if rows.is_empty() {
            0
        } else {
            json!(rows).to_string().chars().count()
        };
        let snippet = excerpt(&s.text, allowance.saturating_sub(used), &s.focus);
        if snippet.is_empty() {
            continue;
        }
        budget = budget.saturating_sub(used + snippet.chars().count());
        let mut part =
            json!({"文件":v["file"],"版本":v["version"],"PDF物理页":v["page"],"原文节选":snippet});
        if !rows.is_empty() {
            part["原表单元格（位置、主体、行、表头、期间、类型、原值、单位、币种）"] = json!(rows);
        }
        if v["period_cues"].as_array().is_some_and(|a| !a.is_empty()) {
            part["本页期间词（按各行核对）"] = v["period_cues"].clone();
        }
        parts.push(part);
    }
    parts
}

#[cfg(test)]
mod tests {
    use super::*;
    use pe_verify::Material;
    fn doc(p: usize, text: String) -> Receipt {
        Receipt {
            name: "pdf_read".into(),
            ok: true,
            args: json!({"file":"a.pdf","page":p,"mode":"page"}),
            result: json!({"file":"a.pdf","page":p,"version":1,"sha256":"original","text":text}),
            ..Default::default()
        }
    }
    #[test]
    fn fresh_question_about_missing_line_item_requests_a_local_reread() {
        let old = doc(5, "营业收入 12345".into());
        let new = doc(14, "合同负债 30000".into());
        let q = "合同负债增加意味着什么？";
        assert!(needs_lookup(q, "a.pdf", std::slice::from_ref(&old)));
        assert!(!needs_lookup(q, "a.pdf", &[old, new]));
        assert!(!needs_lookup("不用查合同负债，解释定义", "a.pdf", &[]));
    }

    #[test]
    fn same_page_and_cell_in_other_documents_do_not_get_a_citation_boost() {
        for sheet in [false, true] {
            let mut r = VerifyRequest {
                question: "再核对一下。".into(),
                ..Default::default()
            };
            let ext = if sheet { "xlsx" } else { "pdf" };
            for i in 0..25 {
                let file = format!("file{i}.{ext}");
                r.materials.insert(
                    file.clone(),
                    Material {
                        version: 1,
                        sha256: "original".into(),
                    },
                );
                let mut row = doc(7, "整机售后服务".into());
                row.result["file"] = json!(file);
                if sheet {
                    row.name = "workbook_query".into();
                    row.args = json!({"file":file,"address":"账龄!A7"});
                    row.result = json!({"file":file,"version":1,"sha256":"original",
                         "cells":[{"cell":"账龄!A7","value":"121","display":"121"}]});
                }
                r.previous_evidence.push(row);
            }
            r.prior_answers.push("原始数据见 p.7。".into());
            r.prior_anchors.insert(
                if sheet {
                    "cell:file0.xlsx#账龄!A7"
                } else {
                    "page:file0.pdf#7"
                }
                .into(),
            );
            let selected = context(&r);
            assert_eq!(selected.len(), 20);
            assert_eq!(selected[0]["文件"], format!("file0.{ext}"));
            assert_eq!(selected[1]["文件"], format!("file24.{ext}"));
        }
    }

    #[test]
    fn oldest_cited_row_beats_recent_noise_and_a_stale_duplicate() {
        let mut r = VerifyRequest {
            question: "核对储能的单位成本与毛利率，比较上年。".into(),
            ..Default::default()
        };
        r.materials.insert(
            "a.pdf".into(),
            Material {
                version: 1,
                sha256: "original".into(),
            },
        );
        r.prior_answers.push("a.pdf p.3：旧说法99.9%".into());
        let filler = "报告其他项目及披露。\n".repeat(180);
        r.previous_evidence.push(doc(
            3,
            format!("{filler}单位：万元\n毛利率比上年\n储能设备 1,750 1,400 20% 3.14%\n{filler}"),
        ));
        for p in 4..31 {
            r.previous_evidence.push(doc(p, filler.clone()));
        }
        let mut bad = doc(3, "储能毛利率 99.9%".into());
        bad.result["sha256"] = json!("old");
        r.previous_evidence.push(bad);
        let parts = context(&r);
        assert_eq!(parts[0]["PDF物理页"], 3);
        let first = parts[0]["原文节选"].as_str().unwrap();
        assert!(
            first.contains("单位：万元") && first.contains("3.14%") && !first.contains("99.9%")
        );
        assert!(
            parts
                .iter()
                .map(|p| p["原文节选"].as_str().unwrap().chars().count())
                .sum::<usize>()
                <= 8600
        );
    }
}
