//! Read-only projection of original cell receipts when no workbook conclusion
//! survived review. Never replay a draft, an audit quote, a what-if or a tool log.
use pe_core::{CellRange, CellRef, Decimal};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;

const MAX_ROWS: usize = 8;

#[derive(Clone, Copy, PartialEq)]
struct Reading<'a> {
    value: Decimal,
    metric: &'a str,
    formula: bool,
}

#[derive(Default)]
struct Book<'a> {
    version: u64,
    digest: &'a str,
    conflict: bool,
    cells: BTreeMap<CellRef, (Reading<'a>, usize)>,
}

// Only short, single-line source labels may appear, inside Markdown code spans.
// The value column is always parsed as a number, never copied from display text.
fn label(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 512
        && s.trim() == s
        && pe_verify::review_packet::public_note(s)
        && !s.contains(['`', '|', '<', '>', '\\', '[', ']', '{', '}'])
        && !s.contains("://")
        && !s.chars().any(|ch| {
            ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

type RangeRead<'a> = (&'a str, u64, &'a str, CellRange, &'a [Value]);
fn range_read(r: &Value) -> Option<RangeRead<'_>> {
    let v = &r["result"];
    let args = &r["args"];
    if r["name"] != "workbook_query"
        || args["mode"] != "range"
        || r["ok"] != true
        || r["partial"] != false
        || v["truncated"] != false
        || v["partial"] == true
        || v["ok"] == false
        || !v["error"].is_null()
        || matches!(v["status"].as_str(), Some("partial" | "failed"))
        || v["file"] != args["file"]
    {
        return None;
    }
    let file = v["file"].as_str()?;
    let version = v["version"].as_u64()?;
    let digest = v["sha256"].as_str()?;
    let range = v["verified_range"].as_str()?.parse::<CellRange>().ok()?;
    let cells = v["cells"].as_array()?;
    if version == 0
        || version > u64::from(u32::MAX)
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
        || !label(file)
        || file.contains('/')
        || !label(&range.sheet)
        || !matches!(
            file.rsplit('.').next()?.to_ascii_lowercase().as_str(),
            "xlsx" | "xlsm"
        )
        || args["address"].as_str()?.parse::<CellRange>().ok()? != range
        || v["matches"].as_u64()? != cells.len() as u64
    {
        return None;
    }
    Some((file, version, digest, range, cells))
}

fn reading<'a>(c: &'a Value, range: &CellRange) -> Option<(CellRef, Reading<'a>)> {
    let addr = c["cell"].as_str()?.parse::<CellRef>().ok()?;
    if addr.sheet != range.sheet
        || !(range.start.row..=range.end.row).contains(&addr.coord.row)
        || !(range.start.col..=range.end.col).contains(&addr.coord.col)
        || c["reliable"] == false
        || (!c["formula"].is_null() && (!c["formula"].is_string() || c["reliable"] != true))
    {
        return None;
    }
    let value = c["value"].as_str()?.parse::<Decimal>().ok()?;
    let metric = c["metric"].as_str().unwrap_or("").trim();
    let metric = if label(metric) && metric.chars().count() <= 72 {
        metric
    } else {
        ""
    };
    Some((
        addr,
        Reading {
            value,
            metric,
            formula: c["formula"].is_string(),
        },
    ))
}

// Review text can only prioritize a coordinate that was actually read. Neither
// a quoted value nor its interpretation is copied into the answer.
fn mentioned(out: &Value) -> Vec<&str> {
    out["audit"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|v| v["issues"].as_array().into_iter().flatten())
        .chain(
            out["withheld_workbook"]["blockers"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|v| &v["claim"]),
        )
        .filter_map(Value::as_str)
        .take(32)
        .collect()
}

pub(super) fn excerpt(out: &Value) -> Option<String> {
    if out["report_requested"] != false
        || !out["withheld_workbook"].is_object()
        || out["text"] != super::WORKBOOK_HOLD
        || out["status"] != "partial"
    {
        return None;
    }
    let notes = mentioned(out);
    let hints: BTreeSet<_> = notes
        .iter()
        .flat_map(|s| s.split(|c: char| !c.is_ascii_alphanumeric()))
        .filter(|s| s.parse::<pe_core::CellCoord>().is_ok())
        .collect();
    let anchors: BTreeSet<_> = out["withheld_workbook"]["cell_anchors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let question = out["question"].as_str()?;
    let mut books = BTreeMap::<&str, Book>::new();
    let sources = out["sources"].as_array()?;
    for r in sources {
        let Some((file, version, digest, range, cells)) = range_read(r) else {
            continue;
        };
        let book = books.entry(file).or_insert_with(|| Book {
            version,
            digest,
            ..Default::default()
        });
        if book.version != version || book.digest != digest {
            book.conflict = true;
            continue;
        }
        for c in cells {
            let Some((addr, data)) = reading(c, &range) else {
                continue;
            };
            let item = book.cells.entry(addr).or_insert((data, 0));
            if item.0 != data {
                book.conflict = true;
            }
            item.1 += 1;
        }
    }
    // Reject conflicting file identities, including a mismatch with an overview
    // or a trace that was not eligible to supply values itself.
    for r in sources {
        let v = &r["result"];
        let Some(book) = v["file"].as_str().and_then(|name| books.get_mut(name)) else {
            continue;
        };
        if r["ok"] == true && (v["version"] != book.version || v["sha256"] != book.digest) {
            book.conflict = true;
        }
    }
    books.retain(|file, b| {
        !b.conflict
            && !b.cells.is_empty()
            && out["citation_versions"][*file]
                .as_u64()
                .is_none_or(|v| v == b.version)
    });
    if books.is_empty() {
        return None;
    }
    let mut text = String::from("**目前能核对的是原表数据，分析结论仍待确认。** 以下是本轮读取的工作簿快照，数值按原表单位列示，近似值用 ≈ 标注。\n");
    let per_book = (MAX_ROWS / books.len()).max(1);
    for (file, book) in books.into_iter().take(MAX_ROWS) {
        let mut rows = book.cells.into_iter().collect::<Vec<_>>();
        rows.sort_by_cached_key(|(addr, (v, times))| {
            let loc = addr.to_string();
            let explicit = question.contains(&loc)
                || (v.metric.chars().count() > 1 && question.contains(v.metric));
            let cited = anchors.contains(format!("cell:{file}#{loc}").as_str());
            let coord = addr.coord.to_string();
            let mut relevance = 0;
            if hints.contains(coord.as_str()) {
                let full = format!("{}!{}", addr.sheet, addr.coord);
                relevance = if notes.iter().any(|s| s.contains(&full) || s.contains(&loc)) {
                    3
                } else if notes
                    .iter()
                    .any(|s| s.contains(&addr.sheet) && s.contains(&coord))
                {
                    2
                } else {
                    1
                };
            }
            std::cmp::Reverse((
                explicit,
                cited,
                relevance,
                *times,
                !v.metric.is_empty(),
                v.formula,
            ))
        });
        writeln!(text, "\n`{file}`　版本 {}\n", book.version).ok()?;
        text.push_str("| 单元格 | 表内行名 | 原始数值 | 取值方式 |\n|---|---|---:|---|\n");
        let mut repeated = BTreeMap::<_, usize>::new();
        let mut shown = 0;
        for (addr, (v, _)) in rows {
            let count = repeated.entry((addr.sheet.clone(), v.metric)).or_default();
            if *count >= 2 && !v.metric.is_empty() {
                continue;
            }
            *count += 1;
            let name = if v.metric.is_empty() {
                "未标注"
            } else {
                v.metric
            };
            let kind = if v.formula {
                "公式重算"
            } else {
                "原表数值"
            };
            let compact = v.value.round_dp(8).normalize();
            let display = if compact == v.value || compact.is_zero() {
                v.value.normalize().to_string()
            } else {
                format!("≈{compact}")
            };
            writeln!(text, "| `{addr}` | `{name}` | {display} | {kind} |").ok()?;
            shown += 1;
            if shown == per_book {
                break;
            }
        }
    }
    text.push_str("\n这些读数仅用于回查原表，不能据此确认推算结果或文件变更。");
    Some(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::delivery::{workbench_answer, WORKBOOK_HOLD};
    use serde_json::json;

    fn archive() -> Value {
        let hash = pe_verify::publish::hash(WORKBOOK_HOLD.as_bytes());
        let stamp = "b".repeat(64);
        json!({
          "status":"partial","question":"核对经营现金流。","text":WORKBOOK_HOLD,"report_requested":false,
          "verification":{"draft_sha256":hash,"blocking_issues":[]},
          "withheld_workbook":{"draft_sha256":"a".repeat(64),"blockers":[]},
          "audit":[{"status":"Rejected","issues":["主张 9999 未核实。"]}],
          "sources":[{"name":"workbook_query","ok":true,"partial":false,
              "args":{"mode":"range","address":"Data!A1:B2","file":"原件.xlsx"},
              "result":{"file":"原件.xlsx","version":2,"sha256":stamp,"matches":3,"truncated":false,
                         "verified_range":"Data!A1:B2","cells":[
                   {"cell":"Data!B2","value":"51","display":"不可见原始备注","metric":"经营现金流"},
                   {"cell":"Data!A1","value":"41","formula":"不能公开","reliable":false},
                   {"cell":"Data!A2","value":"34","formula":"私密公式","reliable":true,"metric":"<script>恶意标签</script>"}
               ]}}]
        })
    }

    #[test]
    fn workbook_archives_rebuild_only_their_own_source_readings() {
        let out = archive();
        let body = workbench_answer(&out).unwrap().0;
        for s in [
            "原件.xlsx",
            "版本 2",
            "Data!B2",
            "51",
            "经营现金流",
            "公式重算",
            "34",
        ] {
            assert!(body.contains(s), "{s}");
        }
        for s in [
            "9999",
            "Data!A1",
            "不能公开",
            "私密公式",
            "恶意标签",
            "原始备注",
        ] {
            assert!(!body.contains(s), "{s}");
        }
        assert_eq!(out["text"], WORKBOOK_HOLD);
        assert!(crate::released_answer(&out).is_none());
        assert_eq!(
            crate::delivery::conversation(&out, 1, true).unwrap().answer,
            body
        );
    }

    #[test]
    fn workbook_excerpts_refuse_truncated_mismatched_or_unreliable_sources() {
        for (path, v) in [
            ("/sources/0/partial", json!(true)),
            ("/sources/0/ok", json!(false)),
            ("/sources/0/result/truncated", json!(true)),
            ("/sources/0/result/sha256", json!("")),
            ("/sources/0/result/verified_range", json!("Other!A1:B2")),
            ("/sources/0/args/file", json!("其他.xlsx")),
            ("/sources/0/result/version", json!(0)),
            ("/sources/0/name", json!("model_whatif")),
            ("/report_requested", json!(true)),
            ("/sources/0/result/matches", json!(90)),
            ("/sources/0/result/cells/0/value", json!("=HYPERLINK")),
        ] {
            let mut out = archive();
            *out.pointer_mut(path).unwrap() = v;
            if path.ends_with("/value") {
                out["sources"][0]["result"]["cells"][2]["reliable"] = json!(false);
            }
            assert!(excerpt(&out).is_none(), "{path}");
        }
        let mut out = archive();
        out["citation_versions"] = json!({"原件.xlsx":1});
        assert!(excerpt(&out).is_none());
        out["citation_versions"] = Value::Null;
        let mut other = out["sources"][0].clone();
        other["result"]["sha256"] = json!("d".repeat(64));
        out["sources"].as_array_mut().unwrap().push(other);
        assert!(excerpt(&out).is_none());
        out["text"] = json!("被改写的内容");
        assert!(workbench_answer(&out).is_none());
    }
}
