//! Select original material before the first model call. Ranking and prior
//! answers are leads only. Every passage sent here comes from a tool receipt.
use crate::{
    llm::{Call, Function},
    tools::Scope,
};
use pe_verify::{Receipt, VerifyRequest};
use serde_json::{json, Value};
use std::collections::BTreeSet;

mod page_scope;
pub(crate) use page_scope::PageScope;

fn contains_any(q: &str, terms: &[&str]) -> bool {
    terms.iter().any(|t| q.contains(t))
}

pub(crate) fn call(name: &str, args: Value) -> Call {
    Call {
        id: format!("read-{}", crate::turn_id()),
        function: Function {
            name: name.into(),
            arguments: args.to_string(),
        },
    }
}

pub fn original(name: &str, result: &Value) -> bool {
    let nonempty = |s: &Value| s.as_str().is_some_and(|t| !t.trim().is_empty());
    let rows = |key: &str| result[key].as_array().into_iter().flatten();
    match name {
        "workbook_query" | "workbook_trace" => {
            rows("cells").any(|c| c["reliable"] != false && nonempty(&c["value"]))
        }
        "text_read" => rows("lines").any(|l| nonempty(&l["text"])),
        "pdf_read" | "web_fetch" | "deepseek_fetch" => {
            nonempty(&result["text"])
                || rows("tables")
                    .filter_map(Value::as_array)
                    .flatten()
                    .filter_map(Value::as_array)
                    .flatten()
                    .any(nonempty)
        }
        _ => false,
    }
}

pub(crate) fn read(r: &Receipt) -> bool {
    r.ok && !r.partial
        && r.result["partial"] != true
        && r.result["ok"] != false
        && !r.result["error"].is_string()
        && !matches!(r.result["status"].as_str(), Some("failed" | "partial"))
        && original(&r.name, &r.result)
}

pub(crate) fn premise_only(q: &str) -> bool {
    contains_any(
        q,
        &[
            "仅用题设",
            "只用题设",
            "仅依据题设",
            "仅根据题设",
            "只按题设",
            "仅按题设",
            "仅用本题",
            "只用本题",
        ],
    )
}

/// A stand-alone hypothetical does not need a prior issuer's balance sheet.
/// A question asking for an actual comparison or referring to an attachment
/// always keeps the original research context.
pub(crate) fn assumed(q: &str) -> bool {
    let q = q.trim();
    (q.contains("虚构") || q.starts_with("假设") || q.starts_with("假定") || q.starts_with("假如"))
        && !contains_any(
            q,
            &[
                "文件",
                "年报",
                "财报",
                "附件",
                "公告",
                "以上述",
                "用上轮",
                "实际对比",
                "实际数据",
                "原始披露",
                "查阅",
                "引用",
                "原件",
                "基于",
                "按上文",
                "原命题",
                "哪些命题",
                "原有命题",
                "原框架",
                "此前判断",
                "上一轮",
                "前述",
            ],
        )
}

pub(crate) fn independent(q: &str) -> bool {
    q.contains("虚构") && assumed(q)
}

// A fictional A/B case may follow a comparison of two actual issuers in the
// same thread. Keep its user premises, never assign A/B in attachment order.
// Only hide previously read files. A newly attached worksheet still belongs
// to this turn, and an explicit return to filings retains the full context.
pub(crate) fn anonymous_case(q: &str, history: &mut Vec<Value>, files: &mut Vec<String>) -> bool {
    let pair = |s: &str| {
        let labels: Vec<_> = s.split(|c: char| !c.is_ascii_alphanumeric()).collect();
        labels.contains(&"A") && labels.contains(&"B")
            || s.contains("甲公司") && s.contains("乙公司")
            || s.contains("甲方") && s.contains("乙方")
    };
    let documents = |s: &str| {
        contains_any(
            s,
            &[
                "真实公司",
                "实际公司",
                "现实中",
                "映射",
                "对应到",
                "年报",
                "财报",
                "公告",
                "公开资料",
                "前述公司",
                "上市公司",
                "原件",
                "披露",
                "附件",
                "文件",
                "查阅",
                "联网搜索",
                "请联网",
                "引用",
                "对标",
                "原命题",
                "第一轮",
                "首轮",
                "还原",
                "原公司",
                "回到",
            ],
        )
    };
    if history.is_empty() || documents(q) || !pair(q) {
        return false;
    }
    let starts = |s: &str| s.contains("虚构") && pair(s) && !documents(s);
    let pivot = if starts(q) {
        history.len()
    } else {
        let Some(at) = history
            .iter()
            .rposition(|h| h["question"].as_str().is_some_and(starts))
        else {
            return false;
        };
        if history[at + 1..].iter().any(|h| {
            h["question"]
                .as_str()
                .is_none_or(|s| !pair(s) || documents(s))
        }) {
            return false;
        }
        at
    };
    let old_files = history[..pivot]
        .iter()
        .flat_map(|h| h["sources"].as_array().into_iter().flatten())
        .filter_map(|v| v["result"]["file"].as_str())
        .collect::<BTreeSet<_>>();
    if old_files.iter().any(|f| {
        let stem = f.split(['_', '.']).next().unwrap_or_default();
        stem.chars().count() >= 2 && q.contains(stem)
    }) {
        return false;
    }
    files.retain(|f| !old_files.contains(f.as_str()));
    history.drain(..pivot);
    true
}

pub(crate) fn exclude_files(q: &str) -> bool {
    premise_only(q)
        || contains_any(
            q,
            &[
                "不读附件",
                "不要读附件",
                "不要读取附件",
                "忽略附件",
                "不使用附件",
                "不参考附件",
                "不用附件",
                "无需读取附件",
                "不要看附件",
                "不要用附件",
            ],
        )
}

pub(crate) fn plan(scope: &Scope, q: &str, previous: &[Receipt]) -> Vec<Call> {
    if let Some(pages) = scope.pdf_pages {
        // Keep the ordinary initial page budget. Further in-range pages
        // remain available on demand, without a document-wide search.
        let file = scope.assets.keys().next().expect("single PDF");
        return (pages.first..=pages.last)
            .take(7)
            .map(|page| call("pdf_read", json!({"file":file,"mode":"page","page":page})))
            .collect();
    }
    if scope.assets.is_empty()
        || contains_any(q, &["仅基于上轮", "仅根据前文", "只用上轮", "仅整理前文"])
    {
        return vec![];
    }
    let filing = contains_any(
        q,
        &[
            "年报",
            "年報",
            "年度报告",
            "半年度报告",
            "财报",
            "季报",
            "招股",
            "公告",
            "原始披露",
            "披露数据",
            "公司披露",
            "原文",
            "报表",
            "原件",
            "原页",
            "页码",
            "物理页",
            "PDF",
            "pdf",
            "研报",
            "财务报告",
            "公开核验",
        ],
    );
    let analysis = contains_any(
        q,
        &[
            "投资框架",
            "研究框架",
            "核实",
            "尽调",
            "估值",
            "调研",
            "对比",
            "比较",
            "分析",
            "梳理",
            "总结",
            "看一下",
            "材料",
            "业绩",
            "风险",
            "收入",
            "合同",
            "原始数据",
            "查一下",
            "那份",
            "附件",
        ],
    );
    let explicit = contains_any(
        q,
        &[
            "原始披露",
            "重新查",
            "再查",
            "再读",
            "调查",
            "回查",
            "核实",
            "原文",
            "原件",
            "原页",
            "物理页",
            "页码",
            "重查",
        ],
    );
    let relative = contains_any(
        q,
        &[
            "虚构", "假设", "假如", "如果", "仅按", "情景", "不看", "假定",
        ],
    );
    if relative && !filing && !explicit && !contains_any(q, &["根据附件", "查阅", "核对原件"])
    {
        return vec![];
    }
    let count = match scope.assets.len() {
        1 => 7,
        2 => 5,
        3..=4 => 3,
        _ => 2,
    };
    let mut calls = Vec::new();
    for a in scope.assets.values().take(12) {
        let seen = previous
            .iter()
            .any(|r| read(r) && r.result["file"] == a.name);
        let revisit = seen
            && a.kind == "pdf"
            && !relative
            && !filing
            && !explicit
            && passages::needs_lookup(q, &a.name, previous);
        if seen
            && !revisit
            && !explicit
            && (!filing || contains_any(q, &["缺乏", "仅改", "如果", "假如", "无法取得"]))
        {
            continue;
        }
        match a.kind.as_str() {
            "pdf" if filing || analysis || revisit || !seen => calls.push(call(
                "pdf_read",
                json!({"file":a.name,"mode":"locate","question":q,"count":if revisit {count.min(3)}else{count}}),
            )),
            // Read the user's selected text once even when the question
            // names the business event rather than a document or task.
            "txt" | "md" | "tsv" | "csv" | "json" if !seen || filing || explicit =>
            {
                calls.push(call("text_read", json!({"file":a.name,"count":60})))
            }
            "xlsm" | "xlsx"
                if filing
                    || q.to_ascii_lowercase().contains("dcf")
                    || contains_any(
                        q,
                        &[
                            "分析",
                            "投资框架",
                            "核实",
                            "研究框架",
                            "尽调",
                            "对比",
                            "估值",
                            "看一下",
                            "总结",
                        ],
                    ) =>
            {
                if let Some(kw) = [
                    "毛利率",
                    "净利",
                    "现金流",
                    "收入",
                    "销量",
                    "成本",
                    "资本开支",
                    "估值",
                ]
                .iter()
                .find(|x| q.contains(**x))
                {
                    calls.push(call(
                        "workbook_query",
                        json!({"file":a.name,"mode":"search","keyword":kw}),
                    ))
                } else {
                    calls.push(call(
                        "workbook_query",
                        json!({"file":a.name,"mode":"overview"}),
                    ))
                }
            }
            _ => {}
        }
    }
    calls
}

pub(crate) fn missing_table_headers(
    req: &VerifyRequest,
    first: usize,
    limit: Option<PageScope>,
) -> Vec<Call> {
    let mut pages = BTreeSet::new();
    let mut needed = BTreeSet::new();
    for (i, r) in req
        .evidence
        .iter()
        .chain(&req.previous_evidence)
        .enumerate()
    {
        if r.name != "pdf_read" || r.args["mode"] != "page" || !read(r) {
            continue;
        }
        let v = &r.result;
        let (Some(file), Some(page), Some(text)) =
            (v["file"].as_str(), v["page"].as_u64(), v["text"].as_str())
        else {
            continue;
        };
        if r.args["file"] != file
            || r.args["page"] != page
            || r.args["offset"].as_u64().unwrap_or(0) != 0
            || !req
                .materials
                .get(file)
                .is_some_and(|m| v["version"] == m.version && v["sha256"] == m.sha256)
        {
            continue;
        }
        pages.insert((file, page));
        if !(first..req.evidence.len()).contains(&i) {
            continue;
        }
        if page > 1
            && (pe_verify::evidence::quarterly_continuation(text)
                || pe_verify::segment_continuation(text))
        {
            needed.insert((file, page - 1));
        }
        if page > 0
            && v["pages"].as_u64().is_some_and(|n| page < n)
            && v["nextOffset"].is_null()
            && pe_verify::segment_header_at_end(text)
        {
            needed.insert((file, page + 1));
        }
    }
    needed
        .difference(&pages)
        .filter(|(_, page)| limit.is_none_or(|scope| scope.contains(*page)))
        .map(|(file, page)| call("pdf_read", json!({"file":file,"mode":"page","page":page})))
        .collect()
}

pub(crate) fn pages(receipts: &[Receipt]) -> Vec<Call> {
    let mut calls = vec![];
    for receipt in receipts
        .iter()
        .filter(|r| r.name == "pdf_read" && r.ok && r.args["mode"] == "locate")
    {
        for page in receipt.result["selection"].as_array().into_iter().flatten() {
            calls.push(call(
                "pdf_read",
                json!({"file":receipt.args["file"],"mode":"page","page":page["page"]}),
            ));
        }
    }
    // Workbook metadata cannot support a conclusion. Read actual cells,
    // including their headings, from up to two non-empty sheets.
    for receipt in receipts
        .iter()
        .filter(|r| r.name == "workbook_query" && r.ok)
    {
        let sheets = receipt.result["sheets"].as_array().into_iter().flatten();
        for dim in sheets
            .filter(|d| {
                d["rows"].as_u64().unwrap_or_default() > 0
                    && d["columns"].as_u64().unwrap_or_default() > 0
            })
            .take(2)
        {
            let Some(sheet) = dim["sheet"].as_str() else {
                continue;
            };
            let end = pe_core::CellCoord {
                row: dim["rows"].as_u64().unwrap().min(12) as u32,
                col: dim["columns"].as_u64().unwrap().min(6) as u32,
            };
            calls.push(call("workbook_query",json!({"file":receipt.args["file"],"mode":"range","address":format!("{}!A1:{end}",pe_core::format_sheet(sheet))})));
        }
    }
    calls
}

// Give headings, matching rows and their neighbours priority on long pages.
// Emit in document order and mark every omission. All lines are re-read
// from the actual page, never reconstructed from the search index.
fn excerpt(text: &str, limit: usize, focus: &[usize]) -> String {
    let lines = text
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>();
    let whole = lines.join("\n");
    if whole.chars().count() <= limit {
        return whole;
    }
    let mut chosen = BTreeSet::new();
    let mut remaining = limit.saturating_sub("…（原页有省略）".chars().count());
    let neighbours = (0..=4).flat_map(|d| {
        focus
            .iter()
            .flat_map(move |&i| [i.saturating_sub(d), i.saturating_add(d)])
    });
    for index in (0..1).chain(neighbours).chain(1..4).chain(0..lines.len()) {
        let Some(line) = lines.get(index) else {
            continue;
        };
        if chosen.contains(&index) || line.is_empty() {
            continue;
        }
        // Allow for a newline plus a possible omitted passage before this line.
        let cost = line.chars().count() + 3;
        if cost <= remaining {
            chosen.insert(index);
            remaining -= cost;
        }
        if remaining == 0 {
            break;
        }
    }
    if chosen.is_empty() {
        return text.trim().chars().take(limit).collect();
    }
    let mut out = String::new();
    let mut next = 0;
    for index in chosen {
        if lines[next..index].iter().any(|l| !l.is_empty()) {
            out.push_str("…\n");
        }
        out.push_str(&lines[index]);
        out.push('\n');
        next = index + 1;
    }
    if lines[next..].iter().any(|l| !l.is_empty()) {
        out.push_str("…（原页有省略）");
    }
    out
}

fn page_focus(req: &VerifyRequest, v: &Value) -> Vec<usize> {
    req.evidence
        .iter()
        .filter(|r| {
            r.name == "pdf_read"
                && r.ok
                && r.args["mode"] == "locate"
                && r.result["file"] == v["file"]
        })
        .flat_map(|r| r.result["selection"].as_array().into_iter().flatten())
        .find(|item| item["page"] == v["page"])
        .and_then(|item| item["focus"].as_array())
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_u64().map(|i| i as usize))
        .collect()
}

pub(crate) mod journal;
mod passages;
pub(crate) use passages::context;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fetch_a_missing_quarter_header_only_for_new_matching_receipts() {
        let file = "示例.pdf";
        let page = |p: u32, text: &str| Receipt {
            name: "pdf_read".into(),
            ok: true,
            args: json!({"file":file,"mode":"page","page":p}),
            result: json!({"file":file,"version":1,"sha256":"v1","page":p,"text":text}),
            ..Default::default()
        };
        let last = page(
            8,
            "净利润 100 200 300 400\n上述财务指标或其加总数是否与公司已披露季度报告",
        );
        let head = page(7, "单位：元\n第一季度 第二季度 第三季度 第四季度");
        let mut req = VerifyRequest::default();
        req.materials.insert(
            file.into(),
            pe_verify::Material {
                version: 1,
                sha256: "v1".into(),
            },
        );
        req.evidence
            .extend([last.clone(), last, page(20, "其他数据 1 2 3 4")]);
        assert!(missing_table_headers(&req, 0, Some(PageScope { first: 8, last: 8 })).is_empty());
        assert_eq!(
            missing_table_headers(&req, 0, Some(PageScope { first: 7, last: 8 })).len(),
            1
        );
        let calls = missing_table_headers(&req, 0, None);
        assert_eq!(calls.len(), 1);
        assert_eq!(
            serde_json::from_str::<Value>(&calls[0].function.arguments).unwrap(),
            head.args
        );
        assert!(missing_table_headers(&req, 2, None).is_empty());
        req.previous_evidence.push(head);
        assert!(missing_table_headers(&req, 0, None).is_empty());
        req.previous_evidence[0].result["sha256"] = json!("old");
        assert_eq!(missing_table_headers(&req, 0, None).len(), 1);
        req.materials.clear();
        assert!(missing_table_headers(&req, 0, None).is_empty());
    }

    #[test]
    fn annual_segment_table_reads_exactly_one_missing_neighbour() {
        let file = "示例.pdf";
        let mut req = VerifyRequest::default();
        req.materials.insert(
            file.into(),
            pe_verify::Material {
                version: 1,
                sha256: "v1".into(),
            },
        );
        let page = |p: u32, text: &str| Receipt {
            name: "pdf_read".into(),
            ok: true,
            args: json!({"file":file,"mode":"page","page":p}),
            result: json!({"file":file,"version":1,"sha256":"v1","page":p,"pages":10,"text":text}),
            ..Default::default()
        };
        let head = page(
            9,
            "某公司2025年年度报告\n毛利率比上年\n营业收入 营业成本 毛利率\n同期增减\n分业务\n9",
        );
        let data = page(10, "某公司2025年年度报告\n电器 100 50 50% 3% 4% -1%");
        for (one, other) in [(&head, &data), (&data, &head)] {
            req.evidence = vec![one.clone()];
            req.previous_evidence.clear();
            let calls = missing_table_headers(&req, 0, None);
            assert_eq!(calls.len(), 1);
            assert_eq!(
                serde_json::from_str::<Value>(&calls[0].function.arguments).unwrap(),
                other.args
            );
            req.previous_evidence.push(other.clone());
            assert!(missing_table_headers(&req, 0, None).is_empty());
            assert_eq!(pe_verify::segment_margins(&req).len(), 1);
        }
        req.previous_evidence.clear();
        req.evidence = vec![head];
        req.evidence[0].result["pages"] = json!(9);
        assert!(missing_table_headers(&req, 0, None).is_empty());
        req.evidence[0].result["pages"] = json!(10);
        req.evidence[0].result["nextOffset"] = json!(10000);
        assert!(missing_table_headers(&req, 0, None).is_empty());
    }

    #[test]
    fn snippets_include_the_matched_row_while_marking_missing_lines() {
        let lines = format!(
            "原始单位\n{}\n关键业务行\n注释含口径",
            "其他披露\n".repeat(120)
        );
        let text = excerpt(&lines, 80, &[122]);
        assert!(
            text.starts_with("原始单位")
                && text.contains("…\n")
                && text.contains("关键业务行\n注释含口径"),
            "{text}"
        );
        assert!(text.contains("其他披露\n关键业务行") && text.chars().count() <= 85);
    }
}
