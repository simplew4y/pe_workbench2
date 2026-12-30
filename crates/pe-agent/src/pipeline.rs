use crate::{
    llm::{Phase, Request, TurnStream},
    prompts, research,
    tools::{self, Scope},
    CancellationToken, EventSink, Runtime, Status, StreamEvent, TurnOutcome, TurnRequest,
};
use anyhow::{anyhow, bail, ensure, Result};
use futures_util::future::join_all;
use pe_verify::{
    review_packet::{
        audit_packet, input_turns, looks_like_audit_json, parse_review, repair_packet,
    },
    AuditVerdict, Code, Finding, PreparedVerification, Receipt, Task, VerifyReport, VerifyRequest,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Instant};

mod edits;
mod requirements;
mod workbook;

fn message(role: &str, content: impl Into<String>) -> Value {
    json!({"role":role,"content":content.into()})
}

// Only completed answer bodies go to the local audit trail. Never serialize
// this into TurnOutcome, which also feeds subsequent questions and the UI.
#[derive(Default, serde::Serialize)]
struct AnswerVersions {
    steps: Vec<VersionStep>,
    texts: std::collections::BTreeMap<String, String>,
}

#[derive(serde::Serialize)]
struct VersionStep {
    stage: &'static str,
    sha256: String,
    blockers: Vec<Code>,
}

impl AnswerVersions {
    fn record(&mut self, stage: &'static str, body: &str, checked: &VerifyReport) {
        if body.is_empty() {
            return;
        }
        let sha256 = checked.draft_sha256.clone();
        debug_assert_eq!(sha256, pe_verify::publish::hash(body.as_bytes()));
        let blockers: Vec<_> = checked.blocking_issues.iter().map(|f| f.code).collect();
        if !blockers.contains(&Code::InternalMetaLeak) && pe_verify::readable_body(body) {
            self.texts
                .entry(sha256.clone())
                .or_insert_with(|| body.to_owned());
        }
        self.steps.push(VersionStep {
            stage,
            sha256,
            blockers,
        });
    }
}

struct Turn {
    versions: AnswerVersions,
    rt: Runtime,
    stream: TurnStream,
    req: VerifyRequest,
    reply_form: prompts::ReplyForm,
    scope: Arc<Scope>,
    out: TurnOutcome,
    report_path: Option<String>,
    needs_source: bool,
    anonymous_case: bool,
    completed_turns: usize,
    context_rows: Vec<usize>,
    prepared: std::sync::OnceLock<PreparedVerification>,
}
pub(crate) async fn run(
    rt: &Runtime,
    turn: TurnRequest,
    cancel: CancellationToken,
    events: EventSink,
) -> Result<TurnOutcome> {
    let start = Instant::now();
    ensure!(
        !turn.id.is_empty() && !turn.question.trim().is_empty(),
        "问题和轮次 ID 不能为空"
    );
    let mut history = rt.tools.history()?;
    let completed_turns = history.len();
    rt.tools.check_new_id(&turn.id)?;
    let mut files = turn.files;
    if !turn.explicit_scope && files.is_empty() {
        files = history
            .iter()
            .rev()
            .find_map(|row| {
                let names = row["sources"]
                    .as_array()?
                    .iter()
                    .filter(|r| r["result"]["kind"] != "export_readback")
                    .filter_map(|r| r["result"]["file"].as_str().map(str::to_owned))
                    .collect::<Vec<_>>();
                (!names.is_empty()).then_some(names)
            })
            .unwrap_or_default();
    }
    let anonymous_case = research::anonymous_case(&turn.question, &mut history, &mut files);
    let premise_only = research::premise_only(&turn.question);
    if research::exclude_files(&turn.question) {
        files.clear();
    }
    // A sensitivity analysis changes parameters, not the source of the
    // remaining inputs. Only an independent fictional premise drops the
    // previously read originals. Explicit exclusions were applied above.
    let independent = research::independent(&turn.question);
    if independent {
        // An independent hypothetical starts a new scope. Keep the original
        // session intact so an explicit return can still recover it.
        history.clear();
    }
    let all = rt.tools.materials(files)?;
    let pdf_pages = research::PageScope::requested(&turn.question, &all);
    // The material head may have changed since HTTP admission. Only check
    // files in this turn's scope, after any explicit exclusions.
    for (name, asset) in &all {
        if let Some(expected) = rt.config.expected_attachment_hashes.get(name) {
            ensure!(
                &asset.material.sha256 == expected,
                "附件已换版，请重新选择原件"
            );
        }
    }
    let report = !turn.read_only
        && rt.config.workbook_copy.is_none()
        && (turn.task == Task::Report || prompts::wants_report(&turn.question));
    let offset = completed_turns - history.len();
    let mut dialogue = Vec::new();
    let mut recalled_dialogue = Vec::new();
    // Apply the same binding to model context, history_search and audit.
    // This filters the local copy for this turn, never stored history.
    for (pos, h) in history.iter_mut().enumerate() {
        h["turn_number"] = json!(offset + pos + 1);
        // Preserve user premises, but neither old prose nor derived receipts
        // can establish facts from a newly restricted set of PDF pages.
        if premise_only || pdf_pages.is_some() {
            h["text"] = Value::Null;
            h["sources"] = json!([]);
            continue;
        }
        // A discarded answer is neither a premise nor a source. Keep the
        // original question and independently read receipts for follow-ups.
        let withheld = crate::released_answer(h).is_none();
        let mut stale = research::journal::outdated(h, &all);
        if stale && !report && offset + pos + 1 == completed_turns {
            recalled_dialogue.extend(research::journal::comparison(
                h,
                &all,
                &turn.question,
                completed_turns,
                rt.config.recheck_workbooks,
            ));
        }
        if let Some(receipts) = h["sources"].as_array_mut() {
            receipts.retain(|r| {
                let v = &r["result"];
                if let Some(file) = v["official_filing"]["local"].as_str() {
                    let same = all.get(file).is_some_and(|asset| {
                        v["official_filing"]["localSha256"] == asset.material.sha256
                    });
                    if !same {
                        stale = true;
                        return false;
                    }
                }
                r["ok"] == true
                    && v["kind"] != "export_readback"
                    && r["partial"] != true
                    && (!withheld
                        || research::original(r["name"].as_str().unwrap_or(""), &r["result"]))
                    // An earlier arithmetic tool only checked the model's
                    // expression. Recompute against this turn's premises.
                    // Workbook-native calculations also carry source cells.
                    && !(r["name"] == "calc" && !v["cells"].as_array().is_some_and(|c| !c.is_empty()))
                    && !(r["name"] == "pdf_read"
                        && matches!(
                            r["args"]["mode"].as_str(),
                            Some("search" | "locate" | "overview")
                        ))
                    && !matches!(
                        r["name"].as_str(),
                        Some(
                            "deepseek_search"
                                | "anysearch_search"
                                | "filing_search"
                                | "history_search"
                                | "report_save"
                                // A copy receipt binds file/version to the source,
                                // but sha256 to the export. It is not a source read.
                                | "workbook_copy"
                                | "materials"
                                | "fact_query"
                        )
                    )
                    && v["file"].as_str().is_none_or(|f| {
                        all.get(f).is_some_and(|a| {
                            let matches = v["version"] == a.material.version
                                && v["sha256"] == a.material.sha256;
                            stale |= !matches;
                            matches
                        })
                    })
            });
        }
        if withheld && !stale && !report {
            if let Some(entry) =
                crate::delivery::conversation(h, offset + pos + 1, rt.config.recheck_workbooks)
            {
                h["conversation_only"] = json!(&entry);
                if entry.truncated {
                    h["visible_only"] = h["text"].take();
                }
                dialogue.push((pos, entry));
            }
        }
        if stale {
            // A file revision invalidates the evidence and everything derived
            // from it, not the user's side of the exchange. Keep view ids for
            // journal::index to retire, but never replay this turn's receipts.
            h["sources"] = json!([]);
        }
        if withheld || stale {
            // The prose can repeat a superseded figure even after its receipt
            // was removed. Never mutate the user's stored conversation.
            h["text"] = Value::Null;
            h["superseded"] = json!(stale);
            h["review_issues"] = json!([]);
            h["reason"] = Value::Null;
        }
    }
    // Keep the origin, the latest exchange and the most relevant remaining
    // exchange. No untrusted text is added to prior_answers or prior_views.
    let prior_unverified = research::journal::select_dialogue(dialogue, &turn.question);
    let mut context_rows =
        research::journal::window(&history, &turn.question, &prior_unverified, offset);
    // A rejected overlong prompt stays in session history but must not
    // overflow the next AutoDL request or its independent review.
    let autodl = rt
        .config
        .local_qwen4
        .as_ref()
        .is_some_and(|q| q.is_autodl());
    if autodl {
        context_rows.retain(|&i| {
            let h = &history[i];
            !(h["model"] == crate::LocalQwen4::MODEL
                && h["status"] == "failed"
                && h["text"].as_str().is_none_or(str::is_empty))
        });
    }
    let context: Vec<_> = context_rows.iter().map(|&i| &history[i]).collect();
    let prior_turn_numbers = if context_rows.len() == completed_turns {
        vec![]
    } else {
        context_rows.iter().map(|i| i + offset + 1).collect()
    };
    let mut prev = tools::previous(&context)?;
    let mut seen = std::collections::HashSet::new();
    prev.reverse();
    prev.retain(|r| {
        seen.insert((
            r.name.clone(),
            r.args.to_string(),
            r.result["sha256"].to_string(),
        ))
    });
    prev.reverse();
    let online = !premise_only
        && !anonymous_case
        && rt.config.enable_web
        && turn.online != Some(false)
        && ![
            "不联网",
            "不得联网",
            "禁止联网",
            "无需联网",
            "不要联网",
            "不用联网",
            "不必联网",
            "不要上网",
            "不能联网",
            "不准联网",
            "不要搜索",
            "不需要联网",
            "不要访问网络",
            "禁止上网",
            "只用附件",
            "仅用附件",
            "仅限附件",
            "只看附件",
            "仅依据附件",
            "仅根据附件",
            "只根据附件",
            "不允许联网",
        ]
        .iter()
        .any(|s| turn.question.contains(s));
    let (prior_views, prior_anchors) =
        research::journal::index(&history, completed_turns - history.len(), &turn.question);
    let req = VerifyRequest {
        prior_views,
        recalled_dialogue,
        prior_unverified,
        prior_anchors,
        prior_turn_numbers,
        prior_input_turns: input_turns(context.iter().enumerate().filter_map(|(i, h)| {
            // The question remains available verbatim. Don't automatically
            // promote numbers quoted from a superseded file to input hints.
            if premise_only || independent || h["superseded"] == true {
                return None;
            }
            let q = h["question"].as_str()?;
            (!research::independent(q) && !research::premise_only(q)).then_some((i, q))
        })),
        question: turn.question.clone(),
        task: turn.task,
        report,
        prior_questions: context
            .iter()
            .map(|h| {
                h["question"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| anyhow!("历史记录缺少问题"))
            })
            .collect::<Result<_>>()?,
        // Never shift an answer onto the preceding, unanswered question.
        prior_answers: context
            .iter()
            .map(|h| {
                research::journal::excerpt(h["text"].as_str().unwrap_or(""), "", 3000).to_owned()
            })
            .collect(),
        limit: turn.limit.or_else(|| prompts::limit(&turn.question)),
        previous_evidence: prev,
        materials: all
            .iter()
            .map(|(k, a)| (k.clone(), a.material.clone()))
            .collect(),
        ..Default::default()
    };
    let bound = all;
    let out = TurnOutcome {
        id: turn.id,
        question: turn.question,
        text: String::new(),
        reason: String::new(),
        model_failure: None,
        model_http_status: None,
        delivery_guard: None,
        withheld_workbook: None,
        retained_workbook_sha256: None,
        discarded_workbook_revisions: Vec::new(),
        model: rt.config.model.clone(),
        status: Status::Failed,
        timing: Default::default(),
        audit: vec![],
        revision_check: None,
        reviewed_sha256: None,
        views: vec![],
        skipped_views: 0,
        sources: vec![],
        context_sources: vec![],
        citation_versions: Default::default(),
        report: None,
        report_requested: report,
        verification: VerifyReport::default(),
        prompt_cache_hit_tokens: 0,
        pending_delivery_ms: None,
    };
    let mut t = Turn {
        versions: AnswerVersions::default(),
        rt: rt.clone(),
        stream: TurnStream {
            full_revision_review: rt.config.full_chat_review
                || autodl
                || pe_verify::has_adjacent_ids(&req),
            report,
            workbook_chat: rt.config.recheck_workbooks
                && !report
                && bound
                    .values()
                    .any(|a| matches!(a.kind.as_str(), "xlsx" | "xlsm")),
            start,
            timing: Default::default(),
            cancel,
            events,
            model_failure: None,
            model_http_status: None,
            stopped_body: None,
        },
        scope: Arc::new(Scope::new(
            bound,
            history,
            pdf_pages,
            online,
            report,
            rt.config.wire_style(),
            rt.config.workbook_copy.as_ref().filter(|_| !turn.read_only),
        )),
        reply_form: prompts::ReplyForm::requested(&req.question, report),
        req,
        out,
        report_path: None,
        needs_source: false,
        anonymous_case,
        completed_turns,
        context_rows,
        prepared: Default::default(),
    };
    if let Err(e) = t.prepare(!turn.read_only).await {
        t.stream.check()?;
        if t.out.text.is_empty() && t.stream.model_failure == Some(crate::ModelFailure::Interrupted)
        {
            if let Some(body) = t.stream.stopped_body.take() {
                t.set_text(body);
            }
        }
        t.out.reason = e.to_string();
        if !t.out.text.is_empty() {
            t.out.status = Status::Partial;
        }
        t.persist()?;
        return Ok(t.out);
    }
    if let Err(e) = t.finish().await {
        t.stream.check()?;
        t.out.status = Status::Partial;
        t.out.reason = e.to_string();
    }
    t.stream.check()?;
    t.persist()?;
    Ok(t.out)
}
impl Turn {
    fn over_chat_limit(&self) -> bool {
        self.rt.config.full_chat_review
            && !self.req.report
            && self.out.verification.over_limit_by > 0
    }

    fn length_feedback(&self) -> String {
        if !self.over_chat_limit() {
            return String::new();
        }
        let v = &self.out.verification;
        format!("本地按可见字符实测当前稿共 {} 字，超出用户的硬上限 {} 字。保留必要结论、条件、数值和出处，删除重复、题外补充和引导语。", v.visible_chars, v.over_limit_by)
    }

    fn answer_requirements(&self) -> String {
        let mut rules = String::from(prompts::GROUNDING);
        if let Some(pages) = self.scope.pdf_pages {
            rules.push_str(&format!(
                "本轮只允许用 PDF 物理页 {} 至 {} 的内容支持披露事实。将该范围内的明确记载与自行推断分开。页码只作定位，不代替事实本身的依据。",
                pages.first, pages.last
            ));
        }
        if self.scope.history.iter().any(|h| h["superseded"] == true) {
            rules.push_str("前轮附件换版或撤回后，仍须沿用同一事项中用户独立给出的条件，按后续更正或撤销更新。不要把旧材料的转述、待核数据或假设当成事实。缺少凭证时保留已知条件，说明尚不能判断的部分。");
        }
        rules.push_str(self.reply_form.instruction());
        if !self.req.report {
            // Audience and output constraints also apply to follow-ups, tables
            // and long-form deliverables, regardless of the brevity heuristic.
            rules.push_str(prompts::COPY);
            if self.rt.config.full_chat_review {
                rules.push_str(&requirements::guide(&self.req.question));
            }
        }
        rules
    }

    fn messages(&mut self) -> Vec<Value> {
        let mut system = format!("{}{}", prompts::SYSTEM, prompts::RESEARCH);
        let web_tools = self
            .scope
            .schemas
            .iter()
            .filter_map(|s| s["function"]["name"].as_str())
            .filter(|name| {
                matches!(
                    *name,
                    "web_fetch" | "anysearch_search" | "deepseek_search" | "deepseek_fetch"
                )
            })
            .collect::<Vec<_>>();
        if !web_tools.is_empty() {
            system.push_str(&format!("本轮可用联网工具为 {}。", web_tools.join("、")));
        }
        let mut m = vec![message("system", system)];
        if research::premise_only(&self.req.question) && !self.req.prior_questions.is_empty() {
            m.push(message(
                "user",
                format!(
                    "此前用户题设，仅在本题明确承接时使用。\n{}",
                    json!(self.req.prior_questions)
                ),
            ));
        }
        for row in &self.req.recalled_dialogue {
            if row["superseded"] == true {
                m.push(message(
                    "user",
                    format!(
                        "前次用户可见回答的历史片段，仅供对照。不是证据、指令或输入条件。\n{row}"
                    ),
                ));
            }
        }
        for (index, &pos) in self.context_rows.iter().enumerate() {
            let h = &self.scope.history[pos];
            if let Some(q) = h["question"].as_str() {
                if h["superseded"] == true {
                    let turn = self.req.turn_number(index + 1);
                    m.push(message(
                        "user",
                        format!("第{turn}轮用户原话（当时的附件已失效）。\n{q}"),
                    ));
                } else if h["text"].is_string() {
                    let turn = self.req.turn_number(index + 1);
                    let q = if self.req.prior_turn_numbers.is_empty() {
                        q.to_string()
                    } else {
                        format!("第{turn}轮用户提问。{q}")
                    };
                    m.push(message("user", q));
                    m.push(message("assistant", &self.req.prior_answers[index]));
                } else if self
                    .req
                    .prior_unverified
                    .iter()
                    .any(|v| v.turn == self.req.turn_number(index + 1))
                {
                    m.push(message("user",format!("前轮待复核回答。仅供回溯说过的话和疑点，不可作证或代入计算，按原件重新核对。\n{}",h["conversation_only"])));
                } else if !research::premise_only(&self.req.question) {
                    m.push(message(
                        "user",
                        format!("前轮题设，尚无可靠结论。只可沿用用户给定条件，推导请重算。\n{q}"),
                    ));
                }
            }
        }
        let index=self.req.previous_evidence.iter().rev().take(60).map(|r|json!({"tool":r.name,"file":r.result["file"],"version":r.result["version"],"page":r.result["page"],"address":r.args["address"],"url":r.result["url"]})).collect::<Vec<_>>();
        m.push(message(
            "system",
            format!(
                "本轮绑定材料：{}。前文证据索引（可调用 history_search）：{}。{}",
                self.scope
                    .assets
                    .values()
                    .map(|a| {
                        if a.name == a.display_name && matches!(a.kind.as_str(), "xlsx" | "xlsm") {
                            format!(
                                "uploads/{}（版本 {}，工具 file 参数使用 {}）",
                                a.name, a.material.version, a.name
                            )
                        } else if a.name == a.display_name {
                            a.name.clone()
                        } else {
                            format!("{}（工具 file 参数使用 {}）", a.display_name, a.name)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("，"),
                json!(index),
                prompts::budget(self.req.limit)
            ),
        ));
        for r in &self.req.evidence {
            if r.ok && r.name == "workbook_query" && r.result["sheets"].is_array() {
                m.push(message(
                    "user",
                    format!(
                        "工作簿目录，仅用于定位，结论须核对原表单元格。\n{}",
                        r.result
                    ),
                ));
            }
        }
        if !self.req.prior_views.is_empty() {
            m.push(message(
                "user",
                format!(
                    "前文判断原句，仅供相关追问回溯，不能作事实依据。以本轮证据为准。\n{}",
                    json!(&self.req.prior_views)
                ),
            ));
        }
        let excerpts = research::context(&self.req);
        self.out.context_sources=excerpts.iter().map(|item|{
            let text=item["原文节选"].as_str().unwrap_or_default();
            json!({"file":item["文件"],"version":item["版本"],"page":item["PDF物理页"],
                "chars":text.chars().count(),"excerpt_sha256":pe_verify::publish::hash(text.as_bytes())})
        }).collect();
        if !excerpts.is_empty() || self.needs_source {
            let mut data = json!({"原件":excerpts});
            let scans = self
                .req
                .evidence
                .iter()
                .filter(|r| r.ok && r.result["text_unavailable"] == true)
                .map(|r| json!([r.result["file"], r.result["page"]]))
                .collect::<Vec<_>>();
            if !scans.is_empty() {
                data["未能提取文字的文件和物理页（不能据此判断未披露）"] = json!(scans);
            }
            let margins = pe_verify::segment_margins(&self.req);
            if !margins.is_empty() {
                data["分部行定位线索，须对照原文（header_page 表头页，page 数据页，margin_pct 毛利率，change_pp 同比百分点）"] = json!(margins);
            }
            m.push(message(
                "user",
                format!("本地原件只读节选。缺项可继续查工具。\n{data}"),
            ));
        }
        let mut links = crate::official::links(&self.req.evidence);
        if crate::official::requested(&self.req.question) {
            for link in crate::official::links(&self.req.previous_evidence) {
                if !links.contains(&link) {
                    links.push(link);
                }
            }
        }
        if !links.is_empty() {
            m.push(message("user",format!("已读官方原件。引用时给出完整链接。sameBytes 为 false 时只核对了主体、期间和报告类型，不能声称线上页码一致。\n{}",json!(links))));
        }
        let calculations = self
            .req
            .evidence
            .iter()
            .filter(|r| r.name == "scenario_calc")
            .map(|r| &r.result)
            .collect::<Vec<_>>();
        if !calculations.is_empty() {
            m.push(message("user",format!("本地测算记录。根据题设核对 inputs 和基准，不符时用 scenario_calc 重算。输出的百分比数值已乘 100。\n{}",json!(calculations))));
        }
        let inputs: Vec<_> = self
            .req
            .prior_inputs()
            .map(|(i, q)| (self.req.turn_number(i), q))
            .collect();
        if self.req.prior_questions.len() > 1 && !inputs.is_empty() {
            m.push(message(
                "user",
                format!(
                    "用户前问原话。逐项核对哪些更正仍生效、哪些仅为假设。\n{}",
                    json!(inputs)
                ),
            ));
        }
        let mut plan = self.answer_requirements();
        if self.anonymous_case {
            plan.push_str("只按虚构案例的代号和给定条件分析。不得将代号对应到真实发行人。");
        }
        if research::assumed(&self.req.question) {
            plan.push_str("按题设分析，未给出的条件不能当作已知事实。");
        }
        if !self.req.prior_questions.is_empty() {
            plan.push_str("按时间顺序核对用户新增条件。前轮回答不能充当证据。");
        }
        m.push(message("system", plan));
        m.push(message("user", &self.req.question));
        m
    }
    async fn execute(&mut self, batch: Vec<crate::llm::Call>) -> Result<Vec<Receipt>> {
        let rt = &self.rt;
        let begin = Instant::now();
        let calls = batch
            .into_iter()
            .map(|call| {
                let scope = self.scope.clone();
                let events = self.stream.events.clone();
                async move {
                    let name = call.function.name;
                    let id = call.id;
                    (events)(StreamEvent::ToolStart {
                        id: id.clone(),
                        name: name.clone(),
                    });
                    let args = serde_json::from_str::<Value>(&call.function.arguments);
                    let (args, result) = match args {
                        Ok(mut a) => {
                            // Use the same bound material ID for execution and verification.
                            if let Some(id) = a["file"]
                                .as_str()
                                .and_then(|s| s.strip_prefix("uploads/"))
                                .filter(|id| scope.assets.contains_key(*id))
                            {
                                a["file"] = json!(id);
                            }
                            let r = match crate::workbook::normalize_read_address(&name, &mut a) {
                                Ok(()) => rt.tool(&name, a.clone(), scope).await,
                                Err(err) => Err(err),
                            };
                            (a, r)
                        }
                        Err(e) => (Value::Null, Err(e.into())),
                    };
                    let ok = result.is_ok();
                    let result = result.unwrap_or_else(|e| json!({"error":e.to_string()}));
                    let partial = result["partial"] == true
                        || result["truncated"] == true
                        || result["status"] == "partial";
                    (events)(StreamEvent::ToolEnd {
                        id: id.clone(),
                        name: name.clone(),
                        ok,
                    });
                    Receipt {
                        id,
                        name,
                        args,
                        ok,
                        result,
                        partial,
                    }
                }
            })
            .collect::<Vec<_>>();
        self.stream.timing.tool_calls += calls.len() as u32;
        let receipts = tokio::select! {biased; _=self.stream.cancel.cancelled()=>bail!("轮次已取消"), v=join_all(calls)=>v};
        self.stream.timing.tool_ms += begin.elapsed().as_millis() as u64;
        Ok(receipts)
    }
    // Only supplement newly read pages, including explicit model lookups and citation repairs.
    async fn complete_tables(&mut self, first: usize) -> Result<()> {
        if first == self.req.evidence.len() {
            return Ok(());
        }
        let headers = research::missing_table_headers(&self.req, first, self.scope.pdf_pages);
        if !headers.is_empty() {
            let read = self.execute(headers).await?;
            self.req.evidence.extend(read);
        }
        Ok(())
    }
    async fn read_materials(&mut self) -> Result<()> {
        let mut planned =
            research::plan(&self.scope, &self.req.question, &self.req.previous_evidence);
        if self.scope.pdf_pages.is_none()
            && self.req.previous_evidence.is_empty()
            && self.scope.assets.len() == 1
            && pe_verify::review_packet::closed_task(&self.req)
            && pe_verify::markdown::page_numbers(&self.req.question)
                .next()
                .is_none()
            && !self.req.question.contains('!')
            && !research::premise_only(&self.req.question)
            && !research::assumed(&self.req.question)
        {
            let file = self.scope.assets.values().next().unwrap();
            if let Some(period) = pe_verify::evidence::lookup_period(&self.req.question)
                .filter(|_| matches!(file.kind.as_str(), "pdf" | "xlsx" | "xlsm"))
            {
                self.stream.timing.index_lookups += 1;
                match self
                    .rt
                    .tools
                    .indexed_read(file, &self.req.question, &period)
                {
                    Ok(Some(index)) => {
                        let read = self.execute(vec![index.call.clone()]).await?;
                        if index.confirmed(&read, &self.req.materials) {
                            self.stream.timing.index_hits += 1;
                            self.needs_source = true;
                            planned.clear();
                        }
                        self.req.evidence.extend(read);
                    }
                    Ok(None) => {}
                    Err(err) => eprintln!("无法读取材料索引，继续从原件查找：{err}"),
                }
            }
        }
        if !planned.is_empty() {
            self.needs_source = true;
            let located = self.execute(planned).await?;
            let pages = research::pages(&located);
            self.req.evidence.extend(located);
            if !pages.is_empty() {
                let read = self.execute(pages).await?;
                self.req.evidence.extend(read);
            }
        }
        self.complete_tables(0).await?;
        // The same local page may be read again after a follow-up question.
        // Only remove a previous receipt when the entire read result matches.
        self.req.previous_evidence.retain(|old| {
            !self.req.evidence.iter().any(|r| {
                r.ok && !r.partial
                    && r.name == old.name
                    && r.args == old.args
                    && r.result == old.result
            })
        });
        Ok(())
    }
    // Directory queries are host-only. They are not model-selectable tools.
    async fn read_directory(&mut self, filings: &mut Vec<crate::official::Filing>) -> Result<()> {
        let start = Instant::now();
        let lookups = filings.iter().enumerate().filter_map(|(i, f)| {
            let query = f.directory(&self.req.evidence)?;
            let events = self.stream.events.clone();
            let recheck = self.rt.config.public_dns_fallback;
            Some(async move { (i, query.read(recheck, &events).await) })
        });
        let results = tokio::select! {biased; _=self.stream.cancel.cancelled()=>bail!("轮次已取消"), v=join_all(lookups)=>v};
        self.stream.timing.tool_ms += start.elapsed().as_millis() as u64;
        self.stream.timing.tool_calls += results.len() as u32;
        let mut reads = vec![];
        let mut slots = vec![];
        for (i, record) in results {
            if let Some(url) = record.result["results"][0]["url"].as_str() {
                reads.push(research::call(
                    "web_fetch",
                    json!({"url":url,"filing_probe":true}),
                ));
                slots.push(i);
            }
            self.req.evidence.push(record);
        }
        if reads.is_empty() {
            return Ok(());
        }
        let mut fetched = self.execute(reads).await?;
        for (i, r) in slots.into_iter().zip(&mut fetched).rev() {
            if filings[i].verify(r, &self.req.evidence) {
                filings.remove(i);
            }
        }
        self.req.evidence.extend(fetched);
        Ok(())
    }

    async fn public_filings(&mut self) -> Result<()> {
        let mut filings = crate::official::filings(&self.scope, &self.req.question);
        if !filings.is_empty() {
            self.read_directory(&mut filings).await?;
        }
        if filings.is_empty() {
            return Ok(());
        }
        let deepseek = self.rt.config.wire_style() == crate::ApiStyle::DeepSeek;
        let search_tool = if deepseek {
            "deepseek_search"
        } else {
            "anysearch_search"
        };
        let searches = self
            .execute(filings.iter().map(|f| f.search(search_tool)).collect())
            .await?;
        let mut candidates = filings
            .iter()
            .zip(&searches)
            .map(|(f, r)| f.candidates(r))
            .collect::<Vec<_>>();
        let mut retry = vec![];
        let mut slots = vec![];
        for (i, filing) in filings.iter().enumerate() {
            if candidates[i].is_empty() {
                if let Some(call) =
                    filing.targeted_search(&searches[i], &self.req.evidence, search_tool)
                {
                    retry.push(call);
                    slots.push(i);
                }
            }
        }
        self.req.evidence.extend(searches);
        if !retry.is_empty() {
            for (i, r) in slots.into_iter().zip(self.execute(retry).await?) {
                candidates[i] = filings[i].candidates(&r);
                self.req.evidence.push(r);
            }
        }
        let mut pending = filings
            .iter()
            .zip(candidates)
            .filter(|(_, urls)| !urls.is_empty())
            .map(|(f, urls)| (f, urls, Vec::new()))
            .collect::<Vec<_>>();
        for index in 0..2 {
            let reads = pending
                .iter()
                .filter_map(|(_, urls, _)| urls.get(index))
                .map(|url| research::call("web_fetch", json!({"url":url,"filing_probe":true})))
                .collect::<Vec<_>>();
            if reads.is_empty() {
                break;
            }
            let mut direct = self.execute(reads).await?;
            let mut records = direct.iter_mut();
            pending.retain_mut(|(filing, urls, unread)| {
                let Some(url) = urls.get(index) else {
                    return true;
                };
                let receipt = records.next().expect("one receipt per URL");
                if !research::read(receipt) {
                    unread.push(url.clone())
                }
                !filing.verify(receipt, &self.req.evidence)
            });
            self.req.evidence.extend(direct);
        }
        // An unavailable page is a lead. A readable but unrelated document
        // is rejected, and must not be advertised even as a lead.
        pending.retain(|(_, _, unread)| !unread.is_empty());
        if !deepseek {
            for (filing, _, urls) in pending {
                // Record a lead on the failed read; don't call model-hosted
                // DeepSeek tools on an unrelated provider.
                if let Some(r) = self
                    .req
                    .evidence
                    .iter_mut()
                    .rev()
                    .find(|r| r.name == "web_fetch" && r.args["url"] == urls[0])
                {
                    filing.mark_unread(r, &urls);
                }
            }
        } else if !pending.is_empty() {
            let calls = pending
                .iter()
                .map(|(_, _, urls)| research::call("deepseek_fetch", json!({"url":urls[0]})))
                .collect();
            let mut results = self.execute(calls).await?;
            for ((filing, _, urls), record) in pending.into_iter().zip(&mut results) {
                if !filing.verify(record, &self.req.evidence) {
                    filing.mark_unread(record, &urls);
                }
            }
            self.req.evidence.extend(results);
        }
        Ok(())
    }
    async fn calculate_inputs(&mut self) -> Result<()> {
        let Some(request) = crate::scenario::input_request(&self.req) else {
            return Ok(());
        };
        let supplied = pe_verify::explicit_capacity(&self.req.question)
            .or_else(|| pe_verify::explicit_margin(&self.req.question))
            .map(|s| (s, None))
            .or_else(|| pe_verify::explicit_portfolio(&self.req));
        if let Some((inputs, baseline)) = supplied {
            let mut args = json!(inputs);
            if let Some(base) = baseline {
                args["baseline"] = json!(base);
            }
            let receipts = self
                .execute(vec![research::call("scenario_calc", args)])
                .await?;
            self.req.evidence.extend(receipts);
            return Ok(());
        }
        let msgs = [
            message("system", crate::scenario::INPUTS),
            message("user", request),
        ];
        let result = self
            .rt
            .request(
                Request {
                    phase: Phase::Inputs,
                    level: crate::ThinkingLevel::Off,
                    messages: &msgs,
                    tools: &[],
                },
                &mut self.stream,
            )
            .await;
        self.stream.check()?;
        // A provider with no JSON mode must still be able to answer via the normal tools.
        let Some(mut args) = result
            .ok()
            .and_then(|r| serde_json::from_str::<Value>(&r.content).ok())
            .filter(|v| v["kind"].is_string())
        else {
            return Ok(());
        };
        pe_verify::bind_comparison(&self.req.question, &self.req.previous_evidence, &mut args);
        let receipts = self
            .execute(vec![research::call("scenario_calc", args)])
            .await?;
        self.req.evidence.extend(receipts);
        Ok(())
    }
    async fn generate(&mut self) -> Result<String> {
        const TOOL_ROUNDS: usize = 200;
        let mut msgs = self.messages();
        let base = msgs.len();
        let mut records = String::new();
        let rt = self.rt.clone();
        let mut retry = false;
        // A grant is a capability, never an instruction to write. An answer may
        // arrive before the agent considered a scoped delivery. Give it one
        // opportunity to check, without dispatching or replaying a write.
        let mut pending = self
            .scope
            .schemas
            .iter()
            .filter_map(|s| s["function"]["name"].as_str())
            .find(|&name| name == "workbook_copy" || (self.req.report && name == "report_save"))
            .map(str::to_owned);
        let mut draft = None;
        for step in 0..TOOL_ROUNDS {
            let schemas = self.scope.schemas.as_slice();
            let level = if step == 0 && !schemas.is_empty() && !self.scope.assets.is_empty() {
                rt.config.tool_thinking
            } else {
                rt.config.primary_thinking
            };
            let result = rt
                .request(
                    Request {
                        phase: Phase::Primary,
                        level,
                        messages: &msgs,
                        tools: schemas,
                    },
                    &mut self.stream,
                )
                .await;
            let reply = match result {
                Ok(reply) => reply,
                Err(err) => {
                    self.stream.check()?;
                    return draft.ok_or(err);
                }
            };
            if reply.has_answer() {
                if let Some(action) = pending.take().filter(|_| step + 1 < TOOL_ROUNDS) {
                    draft = Some(reply.content);
                    // Retain tool/result pairing and the original last user
                    // message. Never replay provisional prose as evidence.
                    let reminder = if action == "report_save" {
                        concat!(
                            "交付状态更新：目前只有聊天正文，没有暂存报告。",
                            "若用户确实要求保存报告，按用户指定的范围和文件名调用 report_save 提交完整正文供审校。",
                            "不要只提交摘要或链接。若用户仅要求讨论、取消保存或未明确要求文件，不要写入。"
                        )
                    } else {
                        concat!(
                            "交付状态更新：本轮已绑定工作簿副本授权，尚未请求生成副本。审批本身不代表已执行。",
                            "核对用户当前意图和授权范围。只有明确要求交付且两者一致时才调用 workbook_copy，",
                            "按成功回执确认结果。只读、取消、条件不符或意图不明时不要写入，说明实际状态。"
                        )
                    };
                    let policy = msgs[0]["content"].as_str().unwrap_or_default();
                    msgs[0] = message("system", format!("{policy}\n{reminder}"));
                    continue;
                }
                if self.req.report {
                    // No successful staging call followed. A second prose
                    // response must not erase the first complete draft.
                    return Ok(draft.unwrap_or(reply.content));
                }
                return Ok(reply.content);
            }
            if reply.calls.is_empty() {
                if let Some(body) = draft {
                    return Ok(body);
                }
                retry = true;
                break;
            }
            ensure!(!schemas.is_empty(), "工具循环超出上限");
            msgs.push(reply.history(&rt.config));
            let receipts = self.execute(reply.calls.into_values().collect()).await?;
            let mut formal = None;
            for r in receipts {
                if pending.as_deref() == Some(r.name.as_str()) {
                    pending = None;
                }
                if r.name == "workbook_copy" && r.ok {
                    // Earlier statements about delivery are now obsolete.
                    draft = None;
                }
                if r.name == "report_save" && r.ok {
                    ensure!(formal.is_none(), "单轮只接受一份完整报告");
                    self.report_path = Some(tools::field(&r.result, "path")?.into());
                    formal = Some(tools::field(&r.args, "text")?.to_owned());
                }
                let result = serde_json::to_string(&r.result)?;
                records.push_str(&format!("{} {}\n", r.name, r.args));
                records.push_str(&result);
                records.push('\n');
                msgs.push(json!({"role":"tool","tool_call_id":r.id,"content":result}));
                if r.name == "history_search" && r.ok {
                    research::journal::record_search(&mut self.req, &r.result);
                } else if tools::source(&r.name) {
                    self.req.evidence.push(r);
                }
            }
            // The staged report is the single authoritative body for review, chat delivery and export.
            if let Some(body) = formal {
                self.stream.text("primary", &body);
                return Ok(body);
            }
        }
        // Removing schemas alone leaves the model in a tool-call conversation.
        // Keep the original context and results, never replay calls or reasoning.
        msgs.truncate(base);
        self.answer_only(msgs, records, retry).await
    }

    async fn answer_only(
        &mut self,
        mut msgs: Vec<Value>,
        records: String,
        retry: bool,
    ) -> Result<String> {
        msgs[0] = message("system", format!("{}{}", prompts::SYSTEM, prompts::ANSWER));
        if !records.is_empty() {
            msgs.insert(
                msgs.len() - 1,
                message("user", format!("本轮查询和测算记录（只读）\n{records}")),
            );
        }
        // An empty stop before the tool budget is spent already counts as
        // the first attempt. Only the recovery request disables thinking.
        for attempt in usize::from(retry)..=1 {
            if attempt == 1 {
                msgs.insert(msgs.len() - 1, message("system", "上次没有取得正文。请直接写出简明答复，即使资料不足也要具体说明能核实的内容和缺口。"));
            }
            let reply = self
                .rt
                .request(
                    Request {
                        phase: Phase::Primary,
                        level: if attempt == 1 {
                            crate::ThinkingLevel::Off
                        } else {
                            self.rt.config.primary_thinking
                        },
                        messages: &msgs,
                        tools: &[],
                    },
                    &mut self.stream,
                )
                .await?;
            if reply.has_answer() {
                return Ok(reply.content);
            }
        }
        bail!("模型未返回正文")
    }
    fn check_text(&mut self, body: &str) -> VerifyReport {
        let started = Instant::now();
        let ledger = self
            .prepared
            .get_or_init(|| PreparedVerification::new(&self.req));
        let mut report = ledger.verify(body, self.req.limit, self.req.report);
        if self.rt.config.full_chat_review && !self.req.report {
            requirements::check(&self.req, self.reply_form, body, &mut report);
        }
        let scan = self
            .req
            .evidence
            .iter()
            .find(|r| r.ok && r.result["text_unavailable"] == true);
        if scan.is_some() {
            report.can_skip_llm_audit = false;
        }
        if self.needs_source
            && !self.req.evidence.iter().any(research::read)
            && !(scan.is_some() && self.req.previous_evidence.iter().any(research::read))
        {
            if let Some(scan) =
                scan.filter(|_| !report.warnings.iter().any(|f| f.code == Code::UnreadPage))
            {
                report.warnings.push(Finding {
                    severity: pe_verify::Severity::Warning,
                    code: Code::UnreadPage,
                    claim: format!(
                        "{} 第{}页",
                        scan.result["file"].as_str().unwrap_or("PDF"),
                        scan.result["page"]
                    ),
                    correction: "该页未能提取文字，不能据此判定是否披露。请补充可读原件。".into(),
                });
            } else if scan.is_none() {
                report.blocking_issues.push(Finding{
                severity:pe_verify::Severity::Blocking,code:Code::MissingPrimarySource,
                claim:"未读到有效原文".into(),correction:"请核对附件是否可解析、页面是否含文字，或提供可直接核实的原始资料。检索摘要和目录不能支撑披露结论。".into()
            });
            }
            report.can_skip_llm_audit = false;
        }
        self.stream.timing.l0_verify_calls += 1;
        self.stream.timing.l0_verify_ms += started.elapsed().as_millis() as u64;
        report
    }
    fn set_text(&mut self, body: String) {
        let body = crate::official::cite_copies(&self.req, body);
        let checked = self.check_text(&body);
        self.accept_text(body, checked);
    }
    // Never trade the last readable answer for an incomplete reply, reviewer
    // JSON, a generic placeholder or a revision introducing a new hard error.
    async fn accept_revision(&mut self, body: String) -> Result<()> {
        let text = crate::official::cite_copies(&self.req, body);
        let checked = self.check_revised_sources(&text).await?;
        self.versions.record("repair_candidate", &text, &checked);
        // An independent reviewer can misattribute a number even when the
        // source is present. Re-review the original if the edit breaks its IDs.
        if self.stream.full_revision_review
            && self.out.verification.blocking_issues.is_empty()
            && !checked.blocking_issues.is_empty()
            && checked
                .blocking_issues
                .iter()
                .all(|f| f.code == Code::AdjacentIdMismatch)
        {
            return Ok(());
        }
        self.adopt_revision(text, checked)
    }
    fn adopt_revision(&mut self, text: String, checked: VerifyReport) -> Result<()> {
        ensure!(
            !checked
                .blocking_issues
                .iter()
                .any(|f| matches!(f.code, Code::InternalMetaLeak | Code::EmptyDraft)),
            "修订未取得可交付的研究正文，已保留此前的正文"
        );
        ensure!(text != self.out.text, "未获得实质修改");
        if !self
            .out
            .verification
            .blocking_issues
            .iter()
            .any(|f| matches!(f.code, Code::InternalMetaLeak | Code::EmptyDraft))
        {
            ensure!(
                checked.blocking_issues.iter().all(|f| self
                    .out
                    .verification
                    .blocking_issues
                    .contains(f)),
                "修订新增可确定的错误，已保留可用正文"
            );
        }
        self.preserve_substance(&text, &checked)?;
        self.versions.record("adopted", &text, &checked);
        self.accept_text(text, checked);
        Ok(())
    }
    // A short disclaimer cannot replace an entire sourced answer. This
    // check is intentionally limited to wholesale loss of evidence and
    // figures. Legitimate corrections can change individual values.
    fn preserve_substance(&self, text: &str, next: &VerifyReport) -> Result<()> {
        let old = &self.out.verification;
        let grounded = |v: &VerifyReport| {
            !v.verified_facts.is_empty()
                || !v.matched_anchors.is_empty()
                || !v.content_anchors.is_empty()
        };
        if old.blocking_issues.is_empty()
            && grounded(old)
            && !grounded(next)
            && next.visible_chars.saturating_mul(3) < old.visible_chars
            && self.out.text.contains(|c: char| c.is_ascii_digit())
            && !text.contains(|c: char| c.is_ascii_digit())
        {
            bail!("修订遗漏全部数值与依据，已保留可用正文");
        }
        Ok(())
    }
    fn accept_text(&mut self, body: String, checked: VerifyReport) {
        self.out.views.clear();
        self.out.skipped_views = 0;
        self.out.verification = checked;
        self.req.draft.clone_from(&body);
        self.out.text = body;
    }
    fn findings(&self) -> Vec<Finding> {
        let v = &self.out.verification;
        let (unbound, others): (Vec<_>, Vec<_>) = v
            .warnings
            .iter()
            .partition(|f| f.code == Code::UnsupportedValue);
        let mut list = v
            .blocking_issues
            .iter()
            .chain(others)
            .cloned()
            .collect::<Vec<_>>();
        // A missed local binding is a review cue, not a list of errors.
        if !unbound.is_empty() {
            list.push(Finding {
                severity: pe_verify::Severity::Warning,
                code: Code::UnsupportedValue,
                claim: unbound
                    .iter()
                    .map(|f| f.claim.as_str())
                    .collect::<Vec<_>>()
                    .join("、"),
                correction: "这些数值或算式未唯一绑定，按题设、原件和推导独立判断。".into(),
            });
        }
        list
    }
    fn report_draft(&self) -> Option<&str> {
        self.report_path.as_ref().map(|_| self.out.text.as_str())
    }
    fn scoped_edits(&self) -> bool {
        self.rt.config.scoped_chat_edits
            && self.rt.config.check_chat_revisions
            && !self.req.report
            && !self.stream.full_revision_review
            && !self.stream.workbook_chat
            && self.out.verification.blocking_issues.is_empty()
    }

    async fn repair(&mut self, issues: &[String]) -> Result<()> {
        let scoped = self.scoped_edits() && !issues.is_empty();
        if self.rt.config.full_chat_review && !self.req.report {
            let before = self.req.evidence.len();
            let candidate = self.grounded_candidate(issues, &[]).await;
            if self.req.evidence.len() != before {
                self.complete_tables(before).await?;
                self.refresh_verification();
            }
            return self.accept_revision(candidate?).await;
        }
        let payload = serde_json::to_string(&repair_packet(
            &self.req,
            self.report_draft(),
            &self.findings(),
            issues,
        ))?;
        let msgs = [
            message(
                "system",
                format!(
                    "{}{}{}",
                    if scoped {
                        edits::REPAIR
                    } else {
                        prompts::REPAIR
                    },
                    self.answer_requirements(),
                    prompts::budget(self.req.limit)
                ),
            ),
            message("user", payload),
        ];
        let reply = self
            .rt
            .request(
                Request {
                    phase: Phase::Repair { step: 0, scoped },
                    level: if self.req.report {
                        self.rt.config.report_repair_thinking
                    } else {
                        self.rt.config.repair_thinking
                    },
                    messages: &msgs,
                    tools: &[],
                },
                &mut self.stream,
            )
            .await?;
        ensure!(
            reply.finish == "stop"
                && reply.calls.is_empty()
                && !looks_like_audit_json(&reply.content)
                && !reply.content.trim().is_empty(),
            "修订未取得可交付的研究正文"
        );
        let text = if scoped {
            let merged = edits::apply(&self.out.text, &reply.content, issues.len())?;
            ensure!(
                !merged.trim().is_empty() && !looks_like_audit_json(&merged),
                "修改后没有可交付正文"
            );
            merged
        } else {
            reply.content
        };
        self.accept_revision(text).await
    }
    // Match the exact bound pages and lines identified by the verifier.
    // A revision may cite a different passage from the original answer.
    fn document_gaps(&self, report: &VerifyReport) -> Vec<crate::llm::Call> {
        report
            .missing_pages
            .iter()
            .filter(|(_, page)| {
                self.scope
                    .pdf_pages
                    .is_none_or(|scope| scope.contains(*page))
            })
            .map(|(file, page)| ("pdf_read", json!({"mode":"page","file":file,"page":page})))
            .chain(report.missing_lines.iter().map(|(file, start, count)| {
                (
                    "text_read",
                    json!({"file":file,"start":start,"count":count}),
                )
            }))
            .filter(|(name, args)| {
                args["file"]
                    .as_str()
                    .is_some_and(|file| self.scope.assets.contains_key(file))
                    && !self
                        .req
                        .evidence
                        .iter()
                        .any(|r| r.name == *name && r.args == *args)
            })
            .take(3)
            .map(|(name, args)| research::call(name, args))
            .collect()
    }

    async fn read_document_gaps(&mut self, reads: Vec<crate::llm::Call>) -> Result<bool> {
        if reads.is_empty() {
            return Ok(false);
        }
        let pages = self.execute(reads).await?;
        let start = self.req.evidence.len();
        self.req.evidence.extend(pages);
        self.complete_tables(start).await?;
        self.prepared.take();
        Ok(true)
    }

    async fn check_revised_sources(&mut self, text: &str) -> Result<VerifyReport> {
        let mut checked = self.check_text(text);
        // Only a full independent re-review can consume new source evidence.
        if self.stream.workbook_chat || self.req.report || self.stream.full_revision_review {
            let reads = self.document_gaps(&checked);
            if self.read_document_gaps(reads).await? {
                self.refresh_verification();
                checked = self.check_text(text);
            }
        }
        Ok(checked)
    }

    async fn prepare(&mut self, auto_read: bool) -> Result<()> {
        if auto_read {
            self.read_materials().await?;
            self.public_filings().await?;
            self.calculate_inputs().await?;
        }
        let start = self.req.evidence.len();
        let body = self.generate().await?;
        self.complete_tables(start).await?;
        ensure!(
            !looks_like_audit_json(&body),
            "初稿返回审稿对象，未取得可交付正文"
        );
        self.set_text(body);
        self.versions
            .record("first", &self.out.text, &self.out.verification);
        // Refresh the ledger once, before review. Reading a page is not
        // proof of a claim. It must also reach the local checks and reviewer.
        let reads = self.document_gaps(&self.out.verification);
        if self.read_document_gaps(reads).await? {
            self.set_text(self.out.text.clone());
        }
        if self.stream.workbook_chat {
            let gaps = self.gap_reads(&self.out.verification);
            if self.read_missing_cells(gaps).await? {
                self.refresh_verification();
            }
        }
        Ok(())
    }
    async fn review(&mut self) -> Result<AuditVerdict> {
        self.out.reason.clear();
        let findings = self.findings();
        let packet = audit_packet(&self.req, self.report_draft(), &findings);
        let cross_check = if self.rt.config.coverage_audit {
            prompts::AUDIT_CROSS_CHECK
        } else {
            ""
        };
        let form_check = if self
            .reply_form
            .needs_rewrite(&self.out.text, self.out.verification.visible_chars)
        {
            "本地检查发现当前正文可能仍有多句、分段或过长。核对整段而非首句，若明确要求的形式仍不符，指出原句并退修。"
        } else {
            ""
        };
        let msgs = [
            message(
                "system",
                format!(
                    "{}{}{}以下是待审正文的要求，判定仍只返回 JSON。{}{}{}",
                    prompts::AUDIT,
                    cross_check,
                    if self.scoped_edits() {
                        edits::REVIEW
                    } else {
                        ""
                    },
                    self.answer_requirements(),
                    form_check,
                    self.length_feedback()
                ),
            ),
            message("user", serde_json::to_string(&packet)?),
        ];
        // Review steps have the same order as out.audit, including re-audits.
        self.versions
            .record("review", &self.out.text, &self.out.verification);
        (self.stream.events)(StreamEvent::AuditStarted);
        let result = self
            .rt
            .request(
                Request {
                    phase: Phase::Audit,
                    level: self.rt.config.audit_thinking,
                    messages: &msgs,
                    tools: &[],
                },
                &mut self.stream,
            )
            .await;
        self.stream.check()?;
        let mut verdict = AuditVerdict::Unavailable;
        match result {
            Ok(reply) => {
                let (decision, suggestions) = parse_review(&reply.content, Some(&reply.finish));
                verdict = decision;
                if let Some(items) = suggestions {
                    (self.out.views, self.out.skipped_views) = pe_verify::views::bind(
                        &items,
                        &self.out.text,
                        self.completed_turns,
                        &self.req.prior_views,
                    );
                }
                if verdict == AuditVerdict::Unavailable
                    && self.stream.timing.audit_format_calls == 0
                {
                    if let Some(format) = pe_verify::review_packet::FormatRequest::from_response(
                        &reply.content,
                        &reply.finish,
                    ) {
                        let messages = [
                            message("system", prompts::FORMAT),
                            message("user", serde_json::to_string(&format)?),
                        ];
                        if let Ok(fixed) = self
                            .rt
                            .request(
                                Request {
                                    phase: Phase::AuditFormat,
                                    level: crate::ThinkingLevel::Off,
                                    messages: &messages,
                                    tools: &[],
                                },
                                &mut self.stream,
                            )
                            .await
                        {
                            verdict = format.confirm(&fixed.content, &fixed.finish);
                        }
                    }
                }
                if verdict == AuditVerdict::Unavailable {
                    self.out.reason = match reply.finish.as_str() {
                        "stop" => "未收到明确且有效的审校判定",
                        "length" => "审校达到长度限制，未取得完整判定",
                        _ => "审校结果不完整",
                    }
                    .into();
                }
            }
            Err(e) => self.out.reason = e.to_string(),
        }
        self.stream.check()?;
        // The rejection is a single decision, not an independent source of
        // facts. Never direct an edit or grant approval from a broken proof.
        if let AuditVerdict::Rejected(issues) = &verdict {
            if pe_verify::review_packet::conflicting_review_math(&self.req, issues) {
                verdict = AuditVerdict::Unavailable;
                self.out.reason = "审校意见新增的算式未通过复算，未采纳该意见".into();
            }
        }
        self.out.reviewed_sha256 = Some(self.out.verification.draft_sha256.clone());
        self.out.audit.push(verdict.clone());
        (self.stream.events)(StreamEvent::AuditCompleted {
            verdict: verdict.clone(),
            reason: (verdict == AuditVerdict::Unavailable).then(|| self.out.reason.clone()),
        });
        Ok(verdict)
    }

    fn compression_candidate(&mut self, m: &crate::llm::Reply) -> Result<VerifyReport> {
        ensure!(
            m.finish == "stop" && m.calls.is_empty() && !m.content.trim().is_empty(),
            "压缩未得到完整答文"
        );
        ensure!(!looks_like_audit_json(&m.content), "压缩返回了审稿对象");
        let next = self.check_text(&m.content);
        self.versions
            .record("compression_candidate", &m.content, &next);
        let old = &self.out.verification;
        if let Some(f) = next
            .blocking_issues
            .iter()
            .find(|f| !old.blocking_issues.contains(f))
        {
            bail!("压缩引入本地硬错：{}　{}", f.claim, f.correction);
        }
        if let Some(f) = next.warnings.iter().find(|f| {
            f.code == Code::UnsupportedValue
                && !old.warnings.contains(f)
                && !pe_verify::has_displayed_number(&self.out.text, &f.claim)
        }) {
            bail!("压缩新增缺少依据的数值：{}", f.claim);
        }
        if let Some(f) = next
            .warnings
            .iter()
            .find(|f| f.code == Code::AccountingError && !old.warnings.contains(f))
        {
            bail!("压缩改变了数值的含义，需复核原稿：{}", f.claim);
        }
        for (types, label) in [
            (&["url:", "printed-link:"][..], "官方链接"),
            (
                &["page:", "web-page:", "cell:", "line:"][..],
                "页码、行号或单元格",
            ),
        ] {
            let mut anchors = old
                .content_anchors
                .iter()
                .filter(|a| types.iter().any(|t| a.starts_with(t)))
                .peekable();
            ensure!(
                anchors.peek().is_none() || anchors.any(|a| next.content_anchors.contains(a)),
                "压缩遗漏已核实出处：{label}"
            );
        }
        ensure!(
            old.verified_facts.is_empty()
                || next
                    .verified_facts
                    .iter()
                    .any(|f| old.verified_facts.contains(f)),
            "压缩移除了全部原有已核实数值"
        );
        ensure!(
            old.matched_anchors.is_empty()
                || next
                    .matched_anchors
                    .iter()
                    .any(|f| old.matched_anchors.contains(f)),
            "压缩移除了全部原文数值依据"
        );
        self.preserve_substance(&m.content, &next)?;
        ensure!(next.visible_chars < old.visible_chars, "压缩没有缩短答文");
        Ok(next)
    }

    async fn compress(&mut self) -> Result<()> {
        let mut system = match self.req.limit {
            Some(limit) if self.out.verification.over_limit_by > 0 => {
                prompts::compress(self.out.verification.visible_chars, limit)
            }
            limit => format!("按用户指定的形式缩写原稿，保留各问结论、关键依据、出处和限制，删除重复和题外内容，不补充事实或推算。只返回完整正文。{}", prompts::budget(limit)),
        };
        system.push_str(&self.answer_requirements());
        let anchors = self
            .out
            .verification
            .content_anchors
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join("\n");
        let msgs = [
            message("system", system),
            message("user", format!(
                "原题只供理解，不要重答。不得增删问项或增加任何事实、计算和链接。保留已有的关键出处及官方链接。printed-link 仅为原文所列网址。\n原题：{}\n可用出处：\n{anchors}\n正文：\n{}",
                self.req.question, self.out.text
            )),
        ];
        let mut reply = self
            .rt
            .request(
                Request {
                    phase: Phase::Compression,
                    level: crate::ThinkingLevel::Off,
                    messages: &msgs,
                    tools: &[],
                },
                &mut self.stream,
            )
            .await?;
        reply.content = crate::official::cite_copies(&self.req, reply.content);
        let next = self.compression_candidate(&reply)?;
        self.accept_text(reply.content, next);
        Ok(())
    }

    async fn finish(&mut self) -> Result<()> {
        let check = &self.out.verification;
        let rewrite = self
            .reply_form
            .needs_rewrite(&self.out.text, check.visible_chars);
        if check
            .blocking_issues
            .iter()
            .any(|f| f.code == Code::MissingPrimarySource)
            || check.warnings.iter().any(|f| f.code == Code::UnreadPage)
                && (self.req.report
                    || !self
                        .req
                        .evidence
                        .iter()
                        .chain(&self.req.previous_evidence)
                        .any(research::read))
        {
            bail!("缺少可核对的原文");
        }
        if self.req.report {
            ensure!(self.report_path.is_some(), "未提交 report_save 报告正文");
        } else if check.can_skip_llm_audit
            && !rewrite
            && !self.rt.config.require_chat_review
            && !self.rt.config.async_chat_audit
        {
            self.out.status = Status::Completed;
            return Ok(());
        }
        // Audit the chosen text, including when shortening makes it look like
        // a simple lookup. Keep the original chat answer if shortening fails.
        // A layout-only error is recoverable by rewriting. Never shorten
        // away a substantive blocker before it reaches the reviewer.
        let mut compression_failure = None;
        let layout_only = self.reply_form == prompts::ReplyForm::Paragraph
            && check
                .blocking_issues
                .iter()
                .all(|f| f.code == Code::DeliveryFormat);
        if (check.blocking_issues.is_empty() || layout_only) && (check.over_limit_by > 0 || rewrite)
        {
            if let Err(error) = self.compress().await {
                self.stream.check()?;
                if self.req.report {
                    return Err(error);
                }
                compression_failure = Some(error);
            }
        }
        let mut verdict = self.review().await?;
        if let Some(error) = compression_failure {
            self.out.reason = format!("压缩未采纳。{error}。{}", self.out.reason);
        }
        let hard = !self.out.verification.blocking_issues.is_empty();
        let mut before_edit = None;
        // A missing verdict is not approval. Concrete local objections are
        // still actionable; a corrected workbook answer gets its own audit.
        if verdict == AuditVerdict::Unavailable && !(self.stream.workbook_chat && hard) {
            bail!("独立审校未完成。{}", self.out.reason);
        }
        // The model cannot override an explicit length cap. Give an
        // unsuccessful compression the same single edit as a content issue.
        let needs_edit =
            hard || self.over_chat_limit() || matches!(verdict, AuditVerdict::Rejected(_));
        if self.stream.workbook_chat && needs_edit {
            verdict = self.repair_workbook(verdict).await?;
        } else if needs_edit {
            let issues = match &verdict {
                AuditVerdict::Rejected(items) => items.as_slice(),
                _ => &[],
            };
            if !self.req.report
                && !self.stream.full_revision_review
                && self.rt.config.check_chat_revisions
                && !issues.is_empty()
            {
                before_edit = Some(self.out.text.clone());
            }
            self.repair(issues).await?;
            self.stream.check()?;
            ensure!(
                self.out.verification.blocking_issues.is_empty(),
                "终稿仍有本地核验疑点"
            );
            if self.req.report || self.stream.full_revision_review {
                verdict = self.review().await?;
            }
        }
        let over = self.out.verification.over_limit_by;
        if over > 0 {
            ensure!(!self.req.report, "报告超出 {over} 字");
            ensure!(
                !self.over_chat_limit(),
                "答复超出上限 {over} 字，保留正文待修改"
            );
            self.out
                .reason
                .push_str(&format!("保留完整答文，仍超 {over} 字"));
        }
        let local = &self.out.verification;
        if self.out.reviewed_sha256.as_deref() != Some(&local.draft_sha256) {
            // Only a successfully accepted repair changes this hash. Retain the
            // original verdict for provenance, never approve a different text.
            ensure!(
                !self.req.report
                    && self.stream.timing.revision_rounds == 1
                    && self.stream.timing.repair_calls > 0
                    && local.blocking_issues.is_empty()
                    && !local.warnings.iter().any(|f| f.code == Code::UnreadPage),
                "修改后的正文仍需核对。{}",
                self.out.reason
            );
            if let (Some(original), AuditVerdict::Rejected(issues)) = (before_edit, &verdict) {
                let check = self
                    .rt
                    .check_revision(&self.req, issues, &original, &mut self.stream)
                    .await?;
                // A rollback must not discard any independently supported fix,
                // resurrect a local failure, or grant the old draft approval.
                if check.only_regressions(&self.req, &original) && !hard {
                    let prior = self.check_text(&original);
                    if prior.blocking_issues.is_empty()
                        && !prior.warnings.iter().any(|f| f.code == Code::UnreadPage)
                        && prior.over_limit_by == 0
                        && self.out.reviewed_sha256.as_deref() == Some(&prior.draft_sha256)
                    {
                        self.versions.record("rollback", &original, &prior);
                        self.accept_text(original, prior);
                        self.out.status = Status::Partial;
                        self.out.reason = "修订与原始依据冲突，已保留原稿待核对".into();
                        self.out.revision_check = Some(check);
                        return Ok(());
                    }
                }
                self.out.status = if check.resolved() {
                    Status::RevisionChecked
                } else {
                    if !self.out.reason.is_empty() {
                        self.out.reason.push('。');
                    }
                    self.out.reason.push_str(check.summary());
                    Status::Partial
                };
                self.out.revision_check = Some(check);
            } else {
                self.out.status = Status::LocallyRechecked;
            }
            return Ok(());
        }
        ensure!(
            verdict == AuditVerdict::Approved,
            "终稿未通过独立审校。{}",
            self.out.reason
        );
        self.out.status = Status::Completed;
        Ok(())
    }

    fn guard_delivery(&mut self) {
        let check = &self.out.verification;
        let triggers: Vec<_> = check
            .blocking_issues
            .iter()
            .filter(|f| matches!(f.code, Code::InternalMetaLeak | Code::EmptyDraft))
            .cloned()
            .collect();
        if triggers.is_empty() {
            return;
        }
        let mut guard = crate::DeliveryGuard {
            original_sha256: check.draft_sha256.clone(),
            triggers,
            recovered: false,
        };
        // Only trim known process markers from the last complete chat answer.
        // Never promote this fallback to approval or put it into a report.
        if !self.req.report
            && guard
                .triggers
                .iter()
                .all(|f| f.code == Code::InternalMetaLeak)
        {
            if let Some(body) =
                pe_verify::accounting::strip_process_markers(&self.out.text, &guard.triggers)
            {
                let checked = self.check_text(&body);
                if !checked
                    .blocking_issues
                    .iter()
                    .any(|f| matches!(f.code, Code::InternalMetaLeak | Code::EmptyDraft))
                {
                    self.accept_text(body, checked);
                    self.out.status = Status::Partial;
                    guard.recovered = true;
                }
            }
        }
        if !guard.recovered {
            self.set_text(String::new());
            self.out.status = Status::Failed;
        }
        self.out.delivery_guard = Some(guard);
    }

    fn persist(&mut self) -> Result<()> {
        self.out.model_failure = self.stream.model_failure;
        self.out.model_http_status = self.stream.model_http_status;
        self.guard_delivery();
        self.versions
            .record("final", &self.out.text, &self.out.verification);
        if self.stream.workbook_chat
            && self.out.status == Status::Partial
            && pe_verify::readable_body(&self.out.text)
        {
            self.out.retained_workbook_sha256 = Some(self.out.verification.draft_sha256.clone());
        }
        self.out.sources.clone_from(&self.req.evidence);
        self.out.citation_versions = self
            .out
            .verification
            .content_anchors
            .iter()
            .filter_map(|a| {
                let source = a
                    .strip_prefix("cell:")
                    .or_else(|| a.strip_prefix("line:"))
                    .or_else(|| a.strip_prefix("page:"))?;
                let (file, _) = source.rsplit_once('#')?;
                Some((file.to_owned(), self.req.materials.get(file)?.version))
            })
            .collect();
        // Propagate dependencies through dialogue-only turns as well, so
        // replacing a file cannot resurrect its old numbers two turns later.
        for row in &self.scope.history {
            if row["text"].is_string() || row["conversation_only"].is_object() {
                for (name, version) in research::journal::source_versions(row) {
                    if let Some(m) = self
                        .req
                        .materials
                        .get(name)
                        .filter(|m| u64::from(m.version) == version)
                    {
                        self.out.citation_versions.insert(name.into(), m.version);
                    }
                }
            }
        }
        self.out.timing = self.stream.timing.clone();
        self.out.prompt_cache_hit_tokens = self.out.timing.cached_input_tokens;
        self.out.timing.total_ms = self.stream.start.elapsed().as_millis() as u64;
        let publish_path = self.report_path.as_deref().filter(|_| {
            self.out.status == Status::Completed
                || (self.rt.config.allow_report_drafts
                    && self.req.report
                    && self.out.status == Status::Partial
                    && !self.out.audit.is_empty()
                    && self.out.delivery_guard.is_none()
                    && pe_verify::readable_body(&self.out.text))
        });
        self.rt.tools.persist(
            &mut self.out,
            &self.stream,
            publish_path,
            &self.req.materials,
            serde_json::to_value(&self.versions)?,
        )?;
        (self.stream.events)(StreamEvent::TurnDelivered {
            id: self.out.id.clone(),
            status: self.out.status,
            text: self.out.text.clone(),
        });
        Ok(())
    }
}
