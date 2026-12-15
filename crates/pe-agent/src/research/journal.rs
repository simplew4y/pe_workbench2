//! A projection of committed deliveries. No independent memory DB or model call.
use crate::{released_answer, tools::Assets};
use pe_verify::views::{Change, Quotes, Thread, Update, View};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

/// A follow-up can use citations from older reads without calling any new
/// tools. Such an answer depends on those versions just as a fresh read does.
pub fn source_versions(row: &Value) -> BTreeMap<&str, u64> {
    let mut versions = BTreeMap::new();
    for (file, v) in row["citation_versions"].as_object().into_iter().flatten() {
        if let Some(version) = v.as_u64() {
            versions.insert(file.as_str(), version);
        }
    }
    let used = row["context_sources"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(
            row["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|s| s["ok"] == true && s["partial"] != true)
                .map(|s| &s["result"]),
        );
    for s in used {
        if let (Some(file), Some(version)) = (s["file"].as_str(), s["version"].as_u64()) {
            versions.insert(file, version);
        }
    }
    versions
}

pub(crate) fn outdated(row: &Value, assets: &Assets) -> bool {
    source_versions(row).iter().any(|(name, &v)| {
        assets
            .get(*name)
            .is_none_or(|a| a.material.version as u64 != v)
    })
}

/// Only return exact sentences that still exist in the released answer.
/// This validation is shared by the next turn and the HTTP projection.
pub fn released_views(row: &Value) -> Vec<View> {
    let (Some(items), Some(body)) = (row["views"].as_array(), released_answer(row)) else {
        return vec![];
    };
    let quotes = Quotes::new(body);
    items
        .iter()
        .filter_map(|v| serde_json::from_value::<View>(v.clone()).ok())
        .filter(|v| v.id != 0 && quotes.contains(&v.quote))
        .collect()
}

pub(crate) fn index(
    history: &[Value],
    offset: usize,
    question: &str,
) -> (Vec<Thread>, BTreeSet<String>) {
    let mut tracks = BTreeMap::<usize, Thread>::new();
    let mut anchors = BTreeSet::new();
    for (n, h) in history.iter().enumerate() {
        let trusted = released_answer(h).is_some();
        if !trusted {
            // A superseded update must not make an earlier view current again.
            for id in h["views"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v["id"].as_u64())
            {
                if h["superseded"] == true {
                    tracks.remove(&(id as usize));
                }
            }
            if !h["conversation_only"].is_object() {
                continue;
            }
        }
        for key in h["verification"]["content_anchors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if key.starts_with("page:") || key.starts_with("cell:") {
                anchors.insert(key.to_owned());
            } else if let Some((file, span)) =
                key.strip_prefix("line:").and_then(|s| s.rsplit_once("#L"))
            {
                // Index individual lines so a later, differently sized read
                // of the same location can still supply the original text.
                let (a, b) = span.split_once('–').unwrap_or((span, span));
                if let (Ok(start), Ok(end)) = (a.parse::<u64>(), b.parse::<u64>()) {
                    if start <= end && end - start < 160 {
                        anchors.extend((start..=end).map(|i| format!("line:{file}#L{i}")));
                    }
                }
            }
        }
        if !trusted {
            continue;
        }
        for v in released_views(h) {
            let point = Update {
                turn: offset + n + 1,
                change: v.change,
                quote: v.quote,
            };
            if let Some(t) = tracks.get_mut(&v.id) {
                if t.current().change != Change::Withdraw && point.change != Change::Open {
                    t.latest = Some(point);
                }
            } else if matches!(point.change, Change::Open | Change::Unresolved) {
                tracks.insert(
                    v.id,
                    Thread {
                        id: v.id,
                        first: point,
                        latest: None,
                    },
                );
            }
        }
    }
    let mut threads = tracks.into_values().collect::<Vec<_>>();
    // Keep context bounded. Rank with the user’s words rather than the name
    // of a company, an industry taxonomy or a predefined investment thesis.
    if threads.len() > 12 {
        let keys = super::passages::words(question).collect::<BTreeSet<_>>();
        threads.sort_by_cached_key(|t| {
            let words = super::passages::words(&t.first.quote)
                .chain(super::passages::words(&t.current().quote))
                .collect::<BTreeSet<_>>();
            std::cmp::Reverse((keys.intersection(&words).count(), t.current().turn))
        });
        threads.truncate(12);
        threads.sort_by_key(|t| t.id);
    }
    (threads, anchors)
}

/// Retain a small number of visible, labelled answers. The rank uses the
/// user's vocabulary, never a specific company or a benchmark task name.
pub(crate) fn select_dialogue(
    mut rows: Vec<(usize, pe_verify::UnverifiedAnswer)>,
    question: &str,
) -> Vec<pe_verify::UnverifiedAnswer> {
    if rows.len() > 3 {
        let latest = rows.last().unwrap().0;
        let terms = super::passages::words(question).collect::<BTreeSet<_>>();
        rows.sort_by_cached_key(|(pos, row)| {
            let overlap = super::passages::words(&row.question)
                .chain(super::passages::words(&row.answer))
                .collect::<BTreeSet<_>>();
            std::cmp::Reverse((
                *pos == 0 || *pos == latest,
                terms.intersection(&overlap).count(),
                *pos,
            ))
        });
        rows.truncate(3);
        rows.sort_by_key(|(n, _)| *n);
    }
    rows.into_iter().map(|(_, row)| row).collect()
}

/// Keep at most eight exchanges in the automatic prompt. Search still has
/// access to earlier visible turns within the same project/session/version.
pub(crate) fn window(
    history: &[Value],
    question: &str,
    labelled: &[pe_verify::UnverifiedAnswer],
    offset: usize,
) -> Vec<usize> {
    let mut positions: Vec<_> = history
        .iter()
        .enumerate()
        .filter_map(|(i, h)| (h["superseded"] != true).then_some(i))
        .collect();
    if positions.len() <= 8 {
        return positions;
    }
    let first = positions[0];
    let recent = positions[positions.len() - 4];
    let terms = super::passages::words(question).collect::<BTreeSet<_>>();
    positions.sort_by_cached_key(|&i| {
        let row = &history[i];
        let required =
            i == first || i >= recent || labelled.iter().any(|v| v.turn == offset + i + 1);
        let overlap = super::passages::words(row["question"].as_str().unwrap_or(""))
            .chain(super::passages::words(row["text"].as_str().unwrap_or("")))
            .filter(|w| terms.contains(w))
            .collect::<BTreeSet<_>>()
            .len();
        std::cmp::Reverse((required, overlap, i))
    });
    positions.truncate(8);
    positions.sort_unstable();
    positions
}

/// A keyword can point past the automatic excerpt. Always slice the text
/// that the user actually saw, never a prior draft or a review object.
pub(crate) fn excerpt<'a>(text: &'a str, keyword: &str, limit: usize) -> &'a str {
    let at = text.find(keyword).unwrap_or(0);
    let start = text[..at]
        .char_indices()
        .rev()
        .nth(limit / 3)
        .map_or(0, |(i, _)| i);
    let suffix = &text[start..];
    suffix
        .char_indices()
        .nth(limit)
        .map_or(suffix, |(end, _)| &suffix[..end])
}

pub(crate) fn search(history: &[Value], keyword: &str) -> Value {
    use serde_json::json;
    let found = |s: &str| keyword.is_empty() || s.contains(keyword);
    let rows = history
        .iter()
        .rev()
        .filter(|row| row["superseded"] != true)
        .filter_map(|row| {
            let hit = ["question", "text", "visible_only"]
                .iter()
                .any(|key| row[key].as_str().is_some_and(found))
                || row["conversation_only"]["answer"]
                    .as_str()
                    .is_some_and(found);
            let sources = row["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| hit || found(&r.to_string()))
                .take(12)
                .map(|r| {
                    let value = &r["result"];
                    json!({
                        "tool":r["name"],"args":r["args"],"file":value["file"],
                        "version":value["version"],"page":value["page"],"url":value["url"]
                    })
                })
                .collect::<Vec<_>>();
            if !hit && sources.is_empty() {
                return None;
            }
            let mut labelled = row["conversation_only"].clone();
            if let Some(text) = row["visible_only"]
                .as_str()
                .filter(|_| labelled.is_object())
            {
                labelled["answer"] = json!(excerpt(text, keyword, 1800));
            }
            let original = row["text"].as_str();
            let body = original.map(|s| excerpt(s, keyword, 3000));
            Some(json!({
                "id":row["id"],"turn":row["turn_number"],"question":row["question"],
                "text":body,"truncated":body!=original,"status":row["status"],
                "prior_unverified":labelled,"sources":sources
            }))
        })
        .take(8)
        .collect::<Vec<_>>();
    json!(rows)
}

/// The independent reviewer needs the same conversation excerpt for a
/// follow-up. Retain only exchanges not already included in its prompt.
pub(crate) fn record_search(req: &mut pe_verify::VerifyRequest, results: &Value) {
    for row in results.as_array().into_iter().flatten() {
        let Some(id) = row["turn"].as_u64().map(|t| t as usize) else {
            continue;
        };
        let already_sent = if row["prior_unverified"].is_object() {
            req.prior_unverified
                .iter()
                .any(|v| v.turn == id && !v.truncated)
        } else {
            row["truncated"] != true
                && (1..=req.prior_questions.len()).any(|n| req.turn_number(n) == id)
        };
        if already_sent || req.recalled_dialogue.iter().any(|c| c["turn"] == id) {
            continue;
        }
        if req.recalled_dialogue.len() == 3 {
            break;
        }
        req.recalled_dialogue.push(serde_json::json!({
            "turn":id,"question":row["question"],"text":row["text"],
            "truncated":row["truncated"],"prior_unverified":row["prior_unverified"]
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn entry(id: usize, change: &str, quote: &str) -> Value {
        json!({"text":quote,"status":"completed","audit":[{"status":"Approved"}],
            "verification":{"draft_sha256":pe_verify::publish::hash(quote.as_bytes()),"blocking_issues":[]},
            "views":[{"id":id,"change":change,"quote":quote}]})
    }

    #[test]
    fn explicit_search_can_recover_the_end_of_a_long_visible_partial_answer() {
        let tail = "应核实港口装卸合同。";
        let long = format!("{}{}", "前段文字。".repeat(500), tail);
        let row = json!({"id":"one","turn_number":1,"question":"你之前的判断？","visible_only":long,
           "status":"partial","text":null,"conversation_only":{"turn":1,"answer":"前段文字。","truncated":true,"doubts":["仍缺确认"]}});
        let results = search(&[row], "装卸合同");
        assert!(results[0]["text"].is_null());
        let answer = results[0]["prior_unverified"]["answer"].as_str().unwrap();
        assert!(answer.ends_with(tail) && answer.chars().count() <= 1800);
        let mut req = pe_verify::VerifyRequest::default();
        record_search(&mut req, &results);
        record_search(&mut req, &results);
        assert_eq!(req.recalled_dialogue.len(), 1);
        assert!(req.recalled_dialogue[0]["text"].is_null());
        assert_eq!(
            req.recalled_dialogue[0]["prior_unverified"]["doubts"][0],
            "仍缺确认"
        );
        assert!(req.previous_evidence.is_empty() && req.prior_answers.is_empty());
    }

    #[test]
    fn long_threads_keep_relevant_origins_and_latest_even_after_scope_changes() {
        let mut history = vec![entry(16, "提出", "续签折扣可能削弱次年的回款能力。")];
        for n in 1..25 {
            history.push(entry(
                16 + 5 * n,
                "提出",
                &format!("第{n}座车站需核对晚班排班。"),
            ));
        }
        history.push(entry(16, "修订", "合同改为季度预付，压力暂缓。"));
        for n in 26..41 {
            history.push(entry(
                16 + 5 * n,
                "待核",
                &format!("第{n}座车站需核对票价。"),
            ));
        }
        let (active, _) = index(&history, 3, "续签折扣的影响呢？");
        assert_eq!(active.len(), 12);
        assert_eq!(active[0].id, 16);
        assert_eq!(active[0].first.turn, 4);
        assert_eq!(active[0].current().turn, 29);
        assert_eq!(active.last().unwrap().current().turn, 44);
        history[25]["text"] = Value::Null;
        history[25]["superseded"] = json!(true);
        assert!(index(&history, 3, "续签折扣的影响呢？")
            .0
            .iter()
            .all(|v| v.id != 16));
    }
}
