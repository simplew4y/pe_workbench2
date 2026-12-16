//! Exact string bindings for positional lookups in user-supplied records.
//! A number occurring somewhere in the source does not prove who it belongs to.
use crate::{patterns, Code, VerifyReport, VerifyRequest};
use std::collections::BTreeMap;

pub(crate) fn index(r: &VerifyRequest) -> BTreeMap<&str, &str> {
    let q = &r.question;
    let mut before = false;
    let mut after = false;
    for clause in q.split(['。', '；', '！', '？', '\n']) {
        if patterns::id_request().is_match(clause) {
            before |= patterns::preceding_id().is_match(clause);
            after |= patterns::following_id().is_match(clause);
        }
    }
    if before == after {
        return BTreeMap::new();
    }

    // Require a named target and a unique adjacent token. Never infer an ID
    // from a prior answer, skip over intervening text, or parse it as an amount.
    // Do not treat names in the supplied data itself as requested subjects.
    let instructions = q
        .lines()
        .filter(|line| {
            patterns::id_request().is_match(line) || !patterns::record_header().is_match(line)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut candidates = BTreeMap::new();
    for source in r.prior_questions.iter().chain([q]) {
        for row in patterns::record_header().captures_iter(source) {
            let header = row.get(0).unwrap();
            let name = row.get(1).unwrap().as_str();
            if !instructions.contains(name) {
                continue;
            }
            let token = if before {
                source[..header.start()].split_whitespace().next_back()
            } else {
                source[header.start()..]
                    .split_once('\n')
                    .and_then(|(_, tail)| tail.split_whitespace().next())
            };
            let id = token.filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_digit()));
            candidates
                .entry(name)
                .and_modify(|old| {
                    if *old != id {
                        *old = None;
                    }
                })
                .or_insert(id);
        }
    }
    candidates
        .into_iter()
        .filter_map(|(k, v)| Some((k, v?)))
        .collect()
}

pub(crate) fn check(draft: &str, ids: &BTreeMap<&str, &str>, report: &mut VerifyReport) {
    for (&name, &expected) in ids {
        let mut found = false;
        let mut mismatch = false;
        // Match delimited IDs only. The same entity may also be followed by
        // amounts with units in an explanation or calculation.
        for tail in draft.split(name).skip(1) {
            // A label can contain a width (e.g. “前一个 8 位编号”). It
            // belongs to this field only up to the next subject or sentence.
            let clause = tail
                .split(['。', '；', ';', '\r', '\n'])
                .next()
                .unwrap_or_default();
            let end = ids
                .keys()
                .filter_map(|other| clause.find(other))
                .min()
                .unwrap_or(clause.len());
            let field = &clause[..end];
            // Bare numbers must directly follow the subject. Do not search
            // across intervening prose or operators for a later operand.
            let pair = patterns::id_value().captures(field).or_else(|| {
                let label = patterns::id_request().find(field)?;
                patterns::id_value().captures(&field[label.end()..])
            });
            if let Some(pair) = pair {
                found = true;
                mismatch |= &pair[1] != expected;
            }
        }
        if mismatch || !found {
            report.block(
                Code::AdjacentIdMismatch,
                name,
                format!("按题设原文核对相邻编号，逐项列出「{name}：{expected}」，保留前导零。"),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::verify_draft;

    #[test]
    fn use_only_user_source_and_keep_binding_through_markdown() {
        let mut req = VerifyRequest {
            prior_questions: vec!["017 036\r\n【开户】户名：临江，分部：西。\r\n 092 111".into()],
            prior_answers: vec!["999\n【开户】户名：临江。\n888".into()],
            question: "临江右侧的下一个编号是什么？".into(),
            draft: "|户名|编号|\n|---|---|\n| **临江** | `092` |".into(),
            ..Default::default()
        };
        assert_eq!(index(&req)["临江"], "092");
        assert!(verify_draft(&req).blocking_issues.is_empty());
        req.draft = "临江：092。\n最高为临江587万元，临江 **148** 万元。".into();
        assert!(!verify_draft(&req)
            .blocking_issues
            .iter()
            .any(|f| f.code == Code::AdjacentIdMismatch));
        for text in [
            "临江，紧邻后一流水号：092。",
            "临江项目右侧的 3 位编号为 092。",
            "临江 **092**。",
            "临江，紧邻右侧三位流水号：092。\n差额：370（临江，最高）－120（另一户，最低）＝250万元。",
            "临江：092。\n差额为临江 370 - 120 = 250 万元。",
        ] {
            req.draft = text.into();
            assert!(
                !verify_draft(&req)
                    .blocking_issues
                    .iter()
                    .any(|f| f.code == Code::AdjacentIdMismatch),
                "{text}"
            );
        }
        for bad in [
            "临江：092万元。",
            "临江：036。",
            "临江：92。",
            "临江：0921。",
            "临江：092。临江：111。",
            "其他：092。",
        ] {
            req.draft = bad.into();
            assert!(
                verify_draft(&req)
                    .blocking_issues
                    .iter()
                    .any(|f| f.code == Code::AdjacentIdMismatch),
                "{bad}"
            );
        }
        req.question = "临江前一个编号是什么？".into();
        assert_eq!(index(&req)["临江"], "036");
        req.prior_questions.push("457\n【开户】户名：临江。".into());
        assert!(index(&req).is_empty());
    }

    #[test]
    fn skip_unrelated_or_ambiguous_requests() {
        for q in [
            "请给出临江的编号。",
            "列出临江左侧和右侧的编号。",
            "临江上一行的金额是多少？",
            "星海左侧的单号是多少？",
        ] {
            let req = VerifyRequest {
                prior_questions: vec!["102\n【开户】户名：临江。\n111".into()],
                question: q.into(),
                ..Default::default()
            };
            assert!(index(&req).is_empty(), "{q}");
        }
    }
}
