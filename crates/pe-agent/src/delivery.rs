//! A readable, explicitly qualified result is not a released research fact.
mod workbook;
use crate::{
    revision::{Assessment, Failure, State},
    RevisionCheck, Status,
};
use pe_verify::review_packet::{public_note, revision_quote};
use serde::Serialize;
use serde_json::Value;

pub(crate) const WORKBOOK_HOLD: &str = "这份回答的关键数字或引用未能核实，已隐藏有争议的正文。可以指定工作表、指标或年份，分项核对原表和公式。";

#[derive(Debug, Serialize)]
pub struct ReviewNotice {
    pub title: String,
    pub items: Vec<ReviewItem>,
    #[serde(skip)]
    pub checked_edit: Option<(Status, &'static str)>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct ReviewItem {
    pub quotes: Vec<String>,
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explanation: Option<String>,
}

// Read older receipts without exposing the URL and other raw error details.
fn http_status(out: &Value) -> Option<u16> {
    if let Some(code) = out["model_http_status"].as_u64() {
        return u16::try_from(code).ok().filter(|n| (400..600).contains(n));
    }
    out["model_failure"].as_str()?;
    let reason = out["reason"].as_str()?;
    let rest = reason
        .strip_prefix("HTTP status client error (")
        .or_else(|| reason.strip_prefix("HTTP status server error ("))?;
    let code = rest.split_once(' ')?.0.parse::<u16>().ok()?;
    (400..600).contains(&code).then_some(code)
}

pub fn model_failure_message(out: &Value) -> Option<String> {
    let status = http_status(out);
    let kind = out["model_failure"].as_str();
    let message = match (status, kind) {
        (Some(402), _) | (_, Some("insufficient_balance")) => {
            "账户余额不足（Insufficient Balance），请充值后重试。"
        }
        (_, Some("context_length")) => {
            "输入与预留输出超过上下文上限，请缩短问题、减少附件或新建会话。"
        }
        (_, Some("model_not_found")) => "模型不存在或未加载，请检查模型名称或切换模型。",
        (Some(401), _) => "身份验证失败，请检查 API 密钥。",
        (Some(403), _) => "访问被拒绝，请检查模型权限。",
        (Some(404), _) => "未找到模型或接口，请检查服务地址和模型名称。",
        (Some(413), _) => "请求体过大，请减少附件或缩短输入。",
        (Some(422), _) => "模型参数无效，请检查请求格式及参数范围。",
        (Some(429), _) => "请求过于频繁或额度已用尽，请稍后重试或检查限额。",
        _ => failure_detail(out)?,
    };
    let Some(code) = status else {
        return Some(message.to_owned());
    };
    let provider = match out["model"].as_str() {
        Some(crate::LocalQwen4::MODEL) => "Qwen4",
        Some(id) if id.starts_with("deepseek") => "DeepSeek API",
        _ => "模型 API",
    };
    Some(format!("{provider} 请求失败（HTTP {code}），{message}"))
}

fn failure_detail(out: &Value) -> Option<&'static str> {
    let has_body = out["text"].as_str().is_some_and(|s| !s.trim().is_empty());
    if !has_body && out["reason"] == "模型未返回正文" {
        return Some("模型已结束生成，但未返回正文。请重新发送问题或切换模型。");
    }
    if !has_body && out["delivery_guard"]["recovered"] == false {
        if out["delivery_guard"]["triggers"]
            .as_array()
            .is_some_and(|items| items.iter().any(|item| item["code"] == "EmptyDraft"))
        {
            return Some("模型返回了空白或占位内容，未取得完整答文。请重试。");
        }
        return Some("未能从流程说明中分离出可用正文。请重试。");
    }
    let reviewing = out["audit"]
        .as_array()
        .and_then(|a| a.last())
        .is_some_and(|a| a["status"] == "Unavailable");
    if out["timing"]["reconcile_calls"]
        .as_u64()
        .is_some_and(|n| n > 0)
        && out["model_failure"] == "interrupted"
    {
        return Some("逐项复核时连接中断或超时，未能确认原有疑点是否已解决。");
    }
    if let Some(last) = out["timing"]["generations"]
        .as_array()
        .and_then(|calls| calls.last())
    {
        if last["finish_reason"] == "length" && last["received_done"] == true {
            match last["phase"].as_str() {
                Some("audit") if reviewing => {
                    return Some("审校达到长度限制，未取得完整判定。请核对关键数字和依据。")
                }
                Some("repair") if has_body => {
                    return Some("修订达到长度限制，已保留完整原文。请核对标出的疑点。")
                }
                Some("primary") if !has_body => {
                    return Some("回答达到长度限制，未生成完整正文。可分段提问。")
                }
                _ => {}
            }
        }
    }
    Some(match out["model_failure"].as_str() {
        Some("interrupted") if !has_body => "生成时连接中断，自动重试两次后仍未取得完整正文。",
        Some("interrupted") if reviewing && out["timing"]["audit_format_calls"] == 1 => {
            "审校判定格式异常，恢复格式时连接中断。请核对关键数字、引用和结论。"
        }
        Some("interrupted") if reviewing => "审校时连接中断，自动重试两次后仍未收到核对结果。",
        Some("interrupted") if out["timing"]["repair_calls"] == 0 => {
            "收到正文后连接中断，自动重试两次后仍未收到完整响应。请核对数字、引用和结论。"
        }
        Some("interrupted") => "修订时连接中断，自动重试两次后仍未完成，已保留现有正文。",
        Some("access_denied") => "模型服务拒绝访问，请检查 API 密钥和模型权限。",
        Some("rate_limited") => "模型服务限制了请求频率或用量，请稍后再试或检查可用额度。",
        Some("invalid_request") => "模型请求未被接受，请检查接口地址、模型名称和请求格式。",
        Some("invalid_response") => "模型返回的内容格式异常，无法完整读取。",
        // Old receipts predate automatic retries. Do not claim they were retried.
        None if out["reason"].as_str().is_some_and(|s| {
            s.ends_with("error decoding response body") || s.ends_with("SSE 提前断开，缺少 [DONE]")
        }) =>
        {
            if reviewing {
                "审校时连接中断，未收到核对结果。请核对数字、引用和结论。"
            } else if has_body {
                "修订时连接中断，已保留现有正文。"
            } else {
                "生成时连接中断，未取得完整正文。"
            }
        }
        _ => return None,
    })
}

fn excerpt(text: &str, max: usize) -> String {
    let text = text.trim();
    let Some((end, _)) = text.char_indices().nth(max) else {
        return text.into();
    };
    let head = &text[..end];
    if let Some((i, ch)) = head.rmatch_indices(['。', '！', '？']).next() {
        return head[..i + ch.len()].into();
    }
    if let Some((label, _)) = head.split_once('：') {
        if label.chars().count() >= 12 {
            return format!("{label}。");
        }
    }
    format!("{head}…")
}

fn local_item(finding: &Value) -> Option<ReviewItem> {
    let detail = match finding["code"].as_str()? {
        "UnreadPage" => "引用的页码未能与已读原件逐页对应。请核对文件和页码范围。",
        "UnreadLine" => "引用的行号未能与已读文本对应。请核对原文件中的行号。",
        "UnverifiedUrl" => "未核实这个链接的原文，请先确认出处。",
        "MissingPrimarySource" => "没有读到可支持结论的原文。请补充原始文件或可直接打开的链接。",
        _ => finding["correction"].as_str()?,
    };
    Some(ReviewItem {
        quotes: vec![excerpt(finding["claim"].as_str()?, 100)],
        detail: detail.into(),
        explanation: None,
    })
}

// Check the rendered text too. Markdown may separate a sign or unit from the
// rest of an amount in the raw answer.
fn can_highlight(prose: &str, quote: &str) -> bool {
    quote.chars().count() >= 2 && revision_quote(prose, quote)
}

fn review_item(problem: &Value, body: &str) -> Option<ReviewItem> {
    let problem = problem.as_str()?.trim();
    if !public_note(problem) {
        return None;
    }
    // Only mark verbatim text. A proposed replacement is not in the answer.
    let quotes: Vec<String> = problem
        .split(['“', '”', '"', '「', '」', '`'])
        .skip(1)
        .step_by(2)
        .filter(|s| can_highlight(body, s))
        .map(str::to_owned)
        .collect();
    let description = problem.strip_prefix("原句：").unwrap_or(problem);
    let detail = if let Some(quote) = quotes.first() {
        description
            .strip_prefix(&format!("“{quote}”。"))
            .unwrap_or(description)
    } else {
        description
    };
    let brief = excerpt(detail, 130);
    Some(ReviewItem {
        quotes,
        explanation: (brief != detail).then(|| detail.to_owned()),
        detail: brief,
    })
}

fn visible_prose(text: &str) -> String {
    pe_verify::markdown::parse(text)
        .blocks
        .into_iter()
        .map(|b| b.text)
        .collect::<Vec<_>>()
        .join("\n")
}

fn revision_notice(out: &Value, body: &str, prose: &str) -> ReviewNotice {
    let incomplete = |detail: &str| ReviewNotice {
        title: "逐项复核未完成，已保留正文".into(),
        items: vec![ReviewItem {
            quotes: vec![],
            detail: detail.into(),
            explanation: None,
        }],
        checked_edit: None,
    };
    let Some(check) = RevisionCheck::bound(out, body) else {
        return incomplete("复核记录与当前回答无法对应，原有疑点尚未确认。");
    };
    let checks = match &check.result {
        Assessment::Unavailable { cause } => {
            let message = model_failure_message(out);
            let reason = match cause {
                Failure::Request => message.as_deref().unwrap_or("未收到逐项复核结果。"),
                Failure::Truncated => "逐项复核达到长度上限，未取得完整结果。",
                Failure::Invalid => "未收到完整、可逐项对应的判定，不能确认原有疑点是否已解决。",
            };
            return incomplete(reason);
        }
        Assessment::Checked { checks } => checks,
    };
    if check.resolved() {
        if out["status"] != "revision_checked" {
            return incomplete("复核记录与交付状态不一致，请结合原件核对。");
        }
        return ReviewNotice {
            title: format!("AI 已逐项复核原有 {} 项疑点", checks.len()),
            items: vec![ReviewItem {
                quotes: vec![],
                detail: "只核对了原审校意见，未对整篇终稿重新审校。".into(),
                explanation: None,
            }],
            checked_edit: Some((Status::RevisionChecked, "targeted")),
        };
    }
    let items: Vec<_> = checks
        .iter()
        .filter(|p| !p.resolved())
        .map(|p| {
            let quote = &p.quote;
            let quotes = can_highlight(prose, quote)
                .then(|| quote.clone())
                .into_iter()
                .collect();
            let label = if p.state == State::Uncertain {
                "尚不能确认，"
            } else {
                ""
            };
            let brief = excerpt(&p.reason, 130);
            ReviewItem {
                quotes,
                detail: format!("{label}{brief}"),
                explanation: (brief != p.reason).then(|| p.reason.clone()),
            }
        })
        .collect();
    ReviewNotice {
        title: format!(
            "AI 复核了 {} 项，仍有 {} 项需核对",
            checks.len(),
            items.len()
        ),
        items,
        checked_edit: None,
    }
}

/// Return only one terminal answer bound to its local verification. Diagnostics,
/// discarded revisions, alternative answers and raw review objects stay private.
pub fn qualified_answer(out: &Value) -> Option<(&str, ReviewNotice)> {
    qualified(out, false)
}

/// Apply the same visibility policy on delivery, reload and later follow-ups,
/// including to receipts that predate the workbook correction flow.
pub fn workbench_answer(out: &Value) -> Option<(String, ReviewNotice)> {
    let (body, mut notice) = qualified(out, true)?;
    if body == WORKBOOK_HOLD {
        if let Some(excerpt) = workbook::excerpt(out) {
            notice.title = "原表读数可查，分析结论待核实".into();
            return Some((excerpt, notice));
        }
    }
    Some((body.to_owned(), notice))
}

fn qualified(out: &Value, hide_rejected_workbooks: bool) -> Option<(&str, ReviewNotice)> {
    let status = out["status"].as_str()?;
    if !matches!(
        status,
        "partial" | "reviewed_with_issues" | "locally_rechecked" | "revision_checked"
    ) {
        return None;
    }
    let body = out["text"].as_str()?;
    let checked = &out["verification"];
    let blockers = checked["blocking_issues"].as_array()?;
    if !pe_verify::readable_body(body)
        || checked["draft_sha256"].as_str()? != pe_verify::publish::hash(body.as_bytes())
        || blockers.iter().any(|f| {
            matches!(
                f["code"].as_str(),
                None | Some("InternalMetaLeak" | "EmptyDraft")
            )
        })
    {
        return None;
    }
    let last = out["audit"].as_array()?.last();
    let current = out["reviewed_sha256"] == checked["draft_sha256"]
        || (out["reviewed_sha256"].is_null() && out["pending_delivery_ms"].is_null());
    // Also protect older failed workbook deliveries, without rewriting their
    // receipts. Never put disputed quotes back into the UI or dialogue history.
    let legacy_rejection = hide_rejected_workbooks
        && out["retained_workbook_sha256"] != checked["draft_sha256"]
        && matches!(status, "partial" | "reviewed_with_issues")
        && out["report_requested"] != true
        && (!blockers.is_empty() || current && last.is_some_and(|v| v["status"] == "Rejected"))
        && out["sources"].as_array().is_some_and(|sources| {
            sources.iter().any(|r| {
                matches!(
                    r["name"].as_str(),
                    Some("workbook_query" | "workbook_trace")
                )
            })
        });
    if out["withheld_workbook"].is_object() || legacy_rejection {
        let withheld = &out["withheld_workbook"];
        if status == "partial"
            && out["report_requested"] == false
            && withheld["confirmed_sha256"] == checked["draft_sha256"]
            && withheld["draft_sha256"].is_string()
            && withheld["draft_sha256"] == out["reviewed_sha256"]
            && !current
            && last.is_some_and(|v| v["status"] == "Rejected")
            && blockers.is_empty()
            && checked["warnings"].as_array().is_some_and(Vec::is_empty)
            && checked["content_anchors"]
                .as_array()
                .is_some_and(|anchors| {
                    anchors
                        .iter()
                        .any(|a| a.as_str().is_some_and(|s| s.starts_with("cell:")))
                })
        {
            return Some((
                body,
                ReviewNotice {
                    title: "仅展示已核对的部分正文".into(),
                    items: vec![ReviewItem {
                        quotes: vec![],
                        detail:
                            "这一段的原表依据已单独核对。其余内容仍有疑点，不能据此推断完整结论。"
                                .into(),
                        explanation: None,
                    }],
                    checked_edit: None,
                },
            ));
        }
        let blocked = |codes: &[&str]| {
            withheld["blockers"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|issue| issue["code"].as_str().is_some_and(|s| codes.contains(&s)))
        };
        let detail = if out["model_failure"] == "interrupted" {
            "模型连接中断，修订或复审未完成。"
        } else if last.is_some_and(|v| v["status"] == "Unavailable") {
            "独立审校未完成，暂时无法确认修订后的结论。"
        } else if blocked(&["StaleVersion"]) {
            "引用版本存在疑点。请先核对原文件版本，再使用对应期间的数值。"
        } else if blocked(&[
            "ArithmeticMismatch",
            "MagnitudeMismatch",
            "ColumnMismatch",
            "EvidenceMismatch",
        ]) {
            "部分数字、列或推算与原表未能核对一致。请先核对期间、单位和公式引用。"
        } else if blocked(&["UnknownCell", "UnreadPage", "UnreadLine"]) {
            "部分引用超出已核实的读取范围，尚不足以支持完整结论。"
        } else if !blockers.is_empty()
            || out["withheld_workbook"]["blockers"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            "本地核验仍有疑点，请核对引用范围、原值和计算口径。"
        } else {
            "未能确认审校提出的问题已经解决，请核对原表中的行列、单位和公式。"
        };
        return Some((
            WORKBOOK_HOLD,
            ReviewNotice {
                title: "工作簿分析待核实".into(),
                items: vec![ReviewItem {
                    quotes: vec![],
                    detail: if http_status(out).is_some()
                        || out["model_failure"].is_string() && out["model_failure"] != "interrupted"
                    {
                        model_failure_message(out).unwrap_or_else(|| detail.into())
                    } else {
                        detail.into()
                    },
                    explanation: None,
                }],
                checked_edit: None,
            },
        ));
    }
    // The check discussed the discarded edit. Never surface its quotations as
    // if they belonged to the restored text or mark that text verified.
    if current
        && status == "partial"
        && blockers.is_empty()
        && last.is_some_and(|v| v["status"] == "Rejected")
        && out["revision_check"]["checks"]
            .as_array()
            .is_some_and(|points| {
                !points.is_empty() && points.iter().all(|p| p["state"] == "regressed")
            })
    {
        return Some((
            body,
            ReviewNotice {
                title: "修订与原始条件冲突，已保留原稿待核对".into(),
                items: vec![ReviewItem {
                    quotes: vec![],
                    detail: "请对照原始条件核实相关判断。原稿未获审校通过。".into(),
                    explanation: None,
                }],
                checked_edit: None,
            },
        ));
    }
    let mut items = Vec::new();
    let prose = visible_prose(body);
    if let Some(v) = last.filter(|v| current && v["status"] == "Rejected") {
        items.extend(
            v["issues"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|p| review_item(p, &prose)),
        );
    }
    let unavailable = last.is_some_and(|v| v["status"] == "Unavailable");
    let scans = checked["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["code"] == "UnreadPage")
        .collect::<Vec<_>>();
    // An edit is not evidence of a mistake in any particular sentence.
    // Earlier M6.1 records have the same hash and round history but no
    // dedicated terminal status. Never infer a local check from "partial" alone.
    let targeted = status == "revision_checked"
        || !out["revision_check"].is_null()
        || out["timing"]["reconcile_calls"]
            .as_u64()
            .is_some_and(|n| n > 0);
    if targeted
        || status == "locally_rechecked"
        || status == "partial" && out["timing"]["generations"].is_null() && !current
    {
        let timing = &out["timing"];
        let valid = !current
            && out["reviewed_sha256"]
                .as_str()
                .is_some_and(|sha| sha.len() == 64 && sha.bytes().all(|b| b.is_ascii_hexdigit()))
            && out["delivery_guard"].is_null()
            && out["report_requested"] == false
            && out["audit"].as_array()?.len() == 1
            && matches!(last?["status"].as_str(), Some("Approved" | "Rejected"))
            && timing["audit_rounds"] == 1
            && timing["revision_rounds"] == 1
            && blockers.is_empty()
            && scans.is_empty();
        if valid
            && targeted
            && timing["repair_calls"].as_u64()? > 0
            && timing["reconcile_calls"].as_u64().is_some_and(|n| n > 0)
            && last?["status"] == "Rejected"
        {
            return Some((body, revision_notice(out, body, &prose)));
        }
        if valid && !targeted && out["model_failure"].is_null() {
            let (method, title) = match (
                timing["repair_calls"].as_u64()?,
                timing["compression_calls"].as_u64()?,
            ) {
                (1.., _) if last?["status"] == "Approved" => ("revised", "已修正并通过本地复核"),
                (1.., _) => ("revised", "已按审校意见修订并经本地复核"),
                // Older receipts shortened an already reviewed chat answer.
                (0, 1..) if last?["status"] == "Approved" => ("compressed", "精简后已本地复核"),
                _ => return None,
            };
            // The history channel must keep this limitation with the text.
            items.push(ReviewItem {
                quotes: vec![],
                detail: "改后正文未再次独立审校，关键判断需结合原件确认。".into(),
                explanation: None,
            });
            return Some((
                body,
                ReviewNotice {
                    title: title.into(),
                    items,
                    checked_edit: Some((Status::LocallyRechecked, method)),
                },
            ));
        }
        if status == "locally_rechecked" {
            return None;
        }
    }
    let draft = out["report_requested"] == true && out["report"]["draft"] == true;
    let title = if !blockers.is_empty() {
        items.extend(blockers.iter().filter_map(local_item));
        if unavailable {
            "审校未完成，并发现以下核验问题"
        } else {
            "以下内容仍需核对"
        }
    } else if !scans.is_empty() {
        for finding in scans {
            items.push(ReviewItem {
                quotes: vec![],
                detail: format!(
                    "{}。{}",
                    finding["claim"].as_str()?,
                    finding["correction"].as_str()?
                ),
                explanation: None,
            });
        }
        "原件文字无法提取，相关结论仍需核实"
    } else if unavailable {
        "审校未完成，全文仍需核实"
    } else if out["delivery_guard"]["recovered"] == true {
        "已保留可读正文，修订未完成"
    } else if !current {
        "这份回答尚未完成核对"
    } else {
        match last.and_then(|a| a["status"].as_str()) {
            Some("Rejected") => "审校发现疑点，请先核对以下内容",
            Some("Unavailable") => "审校未完成，全文仍需核实",
            Some("Approved") if draft => "报告已保存为待核验草稿",
            Some("Approved")
                if !draft
                    && out["report_requested"] == false
                    && checked["over_limit_by"].as_u64().is_some_and(|n| n > 0) =>
            {
                items.push(ReviewItem {
                    quotes: vec![],
                    detail: format!(
                        "当前正文共 {} 字，超出指定上限 {} 字。请精简后再使用。",
                        checked["visible_chars"], checked["over_limit_by"]
                    ),
                    explanation: None,
                });
                "正文已审阅，字数超出要求"
            }
            Some("Approved") if out["status"] == "partial" => "正文已核对，报告未保存",
            Some(_) => return None,
            None => "这份回答尚未完成核对",
        }
    };
    let model_message = model_failure_message(out);
    let message = model_message.as_deref().or_else(|| {
        if !items.is_empty() {
            return None;
        }
        Some(match last.and_then(|a| a["status"].as_str()) {
            Some("Unavailable") => "未收到有效的审校结果。请核对关键数字、引用和结论后再使用。",
            Some("Approved") if current && !draft && out["report_requested"] == true => {
                "请检查资料版本、同名文件和保存位置。"
            }
            _ => "请核对关键数字、引用和结论后再使用。",
        })
    });
    if let Some(detail) = message {
        items.push(ReviewItem {
            quotes: vec![],
            explanation: None,
            detail: detail.into(),
        });
    }
    if draft {
        items.push(ReviewItem {
            quotes: vec![],
            explanation: None,
            detail: "已保存待核验草稿，请核对后再引用或转发。".into(),
        });
    } else if out["report_requested"] == true
        && out["report"].is_null()
        && (!current || !last.is_some_and(|v| v["status"] == "Approved"))
    {
        items.push(ReviewItem {
            quotes: vec![],
            explanation: None,
            detail: "正文仅供核对，未保存为正式报告。".into(),
        });
    }
    Some((
        body,
        ReviewNotice {
            title: title.into(),
            items,
            checked_edit: None,
        },
    ))
}

/// Project only the exact body and notices the client is allowed to render.
/// Never read diagnostic reasons, old drafts or arbitrary reviewer metadata.
pub(crate) fn conversation(
    row: &Value,
    turn: usize,
    recheck_workbooks: bool,
) -> Option<pe_verify::UnverifiedAnswer> {
    if row["report_requested"] == true {
        return None;
    }
    let (text, notice) = if recheck_workbooks {
        workbench_answer(row)?
    } else {
        qualified_answer(row).map(|(s, n)| (s.to_owned(), n))?
    };
    let question = row["question"].as_str()?;
    let doubts = notice
        .items
        .into_iter()
        .take(6)
        .map(|item| {
            if item.quotes.is_empty() {
                item.detail
            } else {
                format!("「{}」 {}", item.quotes.join("」「"), item.detail)
            }
        })
        .collect();
    let truncated = text.chars().count() > 1800 || question.chars().count() > 800;
    Some(pe_verify::UnverifiedAnswer {
        turn,
        question: excerpt(question, 800),
        answer: excerpt(&text, 1800),
        status: notice.title,
        doubts,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn highlights_require_the_whole_amount_in_visible_text() {
        for (body, quote) in [
            ("合计115万元。", "15万元"),
            ("合计−15万元。", "15万元"),
            ("合计−**15万元**。", "15万元"),
            ("比例15.42%。", "42%"),
            ("比例15%。", "比例15"),
        ] {
            let problem = json!(format!("请核对“{quote}”的口径。"));
            let item = review_item(&problem, &visible_prose(body)).unwrap();
            assert!(item.quotes.is_empty(), "{body} / {quote}");
            assert_eq!(item.detail, problem.as_str().unwrap());
        }
        let item = review_item(&json!("原句：“15万元”。请核对口径。"), "合计15万元。").unwrap();
        assert_eq!(item.quotes, ["15万元"]);
        assert_eq!(item.detail, "请核对口径。");
    }

    #[test]
    fn old_reviews_keep_public_doubts_but_hide_diagnostics_on_reload_and_followup() {
        let body = "合计**115万元**。";
        let row = json!({
            "status":"partial", "question":"核对金额", "text":body,
            "verification":{"draft_sha256":pe_verify::publish::hash(body.as_bytes()),"blocking_issues":[]},
            "audit":[{"status":"Rejected","issues":[
                "请运行 pdf_read 查证。", "local_findings 中有提示。", "UnsupportedValue",
                "原句：“115万元”。请核对口径。"
            ]}]
        });
        let (_, notice) = workbench_answer(&row).unwrap();
        assert_eq!(notice.items.len(), 1);
        assert_eq!(notice.items[0].quotes, ["115万元"]);
        let history = conversation(&row, 1, true).unwrap();
        assert_eq!(history.doubts, ["「115万元」 请核对口径。"]);
    }
}
