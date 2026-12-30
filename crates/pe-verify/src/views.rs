//! A view is an index into an answer, never an input to the fact ledger.
//! The reviewer may point at prose, but cannot write new prose into history.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const PER_TURN: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Change {
    #[serde(rename = "提出")]
    Open,
    #[serde(rename = "保留")]
    Maintain,
    #[serde(rename = "增强")]
    Strengthen,
    #[serde(rename = "削弱")]
    Weaken,
    #[serde(rename = "修订")]
    Revise,
    #[serde(rename = "撤回")]
    Withdraw,
    #[serde(rename = "待核")]
    Unresolved,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct View {
    pub id: usize,
    pub change: Change,
    pub quote: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Update {
    pub turn: usize,
    pub change: Change,
    pub quote: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct Thread {
    pub id: usize,
    pub first: Update,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest: Option<Update>,
}

impl Thread {
    pub fn current(&self) -> &Update {
        self.latest.as_ref().unwrap_or(&self.first)
    }
}

/// Keep qualifiers such as "cannot conclude" even if a model selected only
/// the positive half of a statement. Never select table cells out of context.
pub struct Quotes(Vec<String>);
impl Quotes {
    pub fn new(body: &str) -> Self {
        let doc = crate::markdown::parse(body);
        let prose = doc
            .blocks
            .into_iter()
            .filter(|b| b.column.is_empty() && b.row.is_empty())
            .filter(|b| !doc.tables.iter().any(|t| t.headers.contains(&b.text)))
            .map(|b| b.text)
            .collect();
        Self(prose)
    }

    fn resolve(&self, quote: &str) -> Option<&str> {
        fn norm(s: &str) -> String {
            s.chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, '*' | '\u{0060}'))
                .collect()
        }
        let needle = norm(quote);
        if !(6..=240).contains(&needle.chars().count()) {
            return None;
        }
        let mut found = None;
        for block in &self.0 {
            let text = norm(block);
            let Some(at) = text.find(&needle) else {
                continue;
            };
            if found.is_some() || text.rfind(&needle) != Some(at) {
                return None;
            }
            // Map normalized offsets back to whole, contiguous sentences
            // in the same paragraph. Return only the rendered source text.
            let (mut start, mut end, mut pos) = (0, 0, 0);
            for sentence in block.split_inclusive(['。', '！', '？', '\n']) {
                pos += norm(sentence).len();
                end += sentence.len();
                if pos <= at {
                    start = end;
                }
                if pos >= at + needle.len() {
                    break;
                }
            }
            let span = block[start..end].trim();
            if span.chars().count() > 240 {
                return None;
            }
            found = Some(span);
        }
        found
    }

    pub fn contains(&self, quote: &str) -> bool {
        self.resolve(quote) == Some(quote)
    }
}

/// IDs are assigned locally from the position in the *unfiltered* session.
/// New IDs cannot collide with another turn, even after a change of scope.
pub fn bind(
    value: &serde_json::Value,
    body: &str,
    completed_turns: usize,
    visible: &[Thread],
) -> (Vec<View>, usize) {
    let Some(items) = value.as_array() else {
        return (vec![], 1);
    };
    if items.len() > PER_TURN {
        return (vec![], items.len());
    }
    let quotes = Quotes::new(body);
    let mut ids = BTreeSet::new();
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let Ok(mut proposed) = serde_json::from_value::<View>(item.clone()) else {
            continue;
        };
        let Some(quote) = quotes.resolve(&proposed.quote) else {
            continue;
        };
        if proposed.id == 0 {
            if !matches!(proposed.change, Change::Open | Change::Unresolved) {
                continue;
            }
            proposed.id = PER_TURN * completed_turns + i + 1;
        } else if proposed.change == Change::Open
            || !visible
                .iter()
                .any(|v| v.id == proposed.id && v.current().change != Change::Withdraw)
        {
            continue;
        }
        if ids.contains(&proposed.id) || !seen.insert(quote) {
            continue;
        }
        ids.insert(proposed.id);
        proposed.quote = quote.to_owned();
        result.push(proposed);
    }
    let skipped = items.len() - result.len();
    (result, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn cannot_invent_a_quote_omit_a_negation_or_merge_a_foreign_view() {
        let text = "资料不支持**客流恢复可持续**，要排除节日效应。\n\n运力仍在调整。";
        let (kept, ignored) = bind(
            &json!([
                {"id":0,"quote":"客流恢复可持续","change":"提出"},
                {"id":0,"quote":"运力已经增加两成","change":"提出"},
                {"id":9,"quote":"运力仍在调整。","change":"修订"},
                {"id":0,"quote":"运力仍在调整。","change":"增强"},
                {"id":0,"quote":"运力仍在调整。","change":"待核","guess":"假数据"}
            ]),
            text,
            2,
            &[],
        );
        assert_eq!(ignored, 4);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].quote, "资料不支持客流恢复可持续，要排除节日效应。");
        assert_eq!(kept[0].id, 11);
    }
    #[test]
    fn only_contiguous_sentences_in_one_paragraph_can_be_grouped() {
        let text =
            "这个说法尚待检验。暂不支持全面提价。需区分产品结构改变和同品提价。\n\n等待原始流水。";
        let q = Quotes::new(text);
        assert_eq!(
            q.resolve("支持全面提价。需区分产品结构"),
            Some("暂不支持全面提价。需区分产品结构改变和同品提价。")
        );
        assert!(q.resolve("同品提价。等待原始流水。").is_none());
        assert!(!q.contains("支持全面提价。"));
    }
    #[test]
    fn ambiguous_substrings_and_table_cells_are_not_claims() {
        let body="运力恢复慢于预期。运力恢复慢于预期的说法已失效。\n\n|渠道|判断|\n|--|--|\n|商店|客单价可能恢复|";
        let q = Quotes::new(body);
        assert!(q.resolve("运力恢复慢于预期").is_none());
        assert!(q.resolve("客单价可能恢复").is_none());
    }
}
