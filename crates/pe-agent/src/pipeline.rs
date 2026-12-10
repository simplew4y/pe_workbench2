use crate::{
    llm::{Phase, Request, TurnStream},
    prompts,
    tools::{self, Scope},
    CancellationToken, EventSink, Runtime, Status, StreamEvent, TurnOutcome, TurnRequest,
};
use anyhow::{anyhow, bail, ensure, Result};
use futures_util::future::join_all;
use pe_verify::{
    review_packet::{audit_packet, looks_like_audit_json, parse_audit_verdict, repair_packet},
    AuditVerdict, Code, Finding, PreparedVerification, Receipt, Task, VerifyReport, VerifyRequest,
};
use serde_json::{json, Value};
use std::{sync::Arc, time::Instant};
use tokio::task::JoinSet;

fn message(role: &str, content: impl Into<String>) -> Value {
    json!({"role":role,"content":content.into()})
}

struct Turn {
    rt: Runtime,
    stream: TurnStream,
    req: VerifyRequest,
    scope: Arc<Scope>,
    out: TurnOutcome,
    report_path: Option<String>,
    compressions_left: u8,
    prepared: std::sync::OnceLock<PreparedVerification>,
}
pub(crate) async fn run(
    rt: &Runtime,
    turn: TurnRequest,
    cancel: CancellationToken,
    events: EventSink,
    jobs: &mut JoinSet<Result<()>>,
) -> Result<TurnOutcome> {
    let start = Instant::now();
    ensure!(
        !turn.id.is_empty() && !turn.question.trim().is_empty(),
        "问题和轮次 ID 不能为空"
    );
    let history = rt.tools.history()?;
    rt.tools.check_new_id(&turn.id)?;
    let prev = tools::previous(&history)?;
    let all = rt.tools.materials(
        turn.files.iter().cloned().chain(
            prev.iter()
                .filter_map(|r| r.result["file"].as_str().map(str::to_owned)),
        ),
    )?;
    let report = turn.task == Task::Report || prompts::wants_report(&turn.question);
    let online = rt.config.enable_web
        && turn.online != Some(false)
        && !["不联网", "不得联网", "禁止联网", "无需联网"]
            .iter()
            .any(|s| turn.question.contains(s));
    let req = VerifyRequest {
        question: turn.question.clone(),
        task: turn.task,
        report,
        prior_questions: history
            .iter()
            .filter_map(|r| r["question"].as_str().map(str::to_owned))
            .collect(),
        prior_answers: history
            .iter()
            .filter_map(|r| r["text"].as_str().map(str::to_owned))
            .collect(),
        limit: turn.limit.or_else(|| prompts::limit(&turn.question)),
        previous_evidence: prev,
        materials: all
            .iter()
            .map(|(k, a)| (k.clone(), a.material.clone()))
            .collect(),
        ..Default::default()
    };
    let bound = all
        .into_iter()
        .filter(|(n, _)| turn.files.contains(n))
        .collect();
    let out = TurnOutcome {
        id: turn.id,
        question: turn.question,
        text: String::new(),
        reason: String::new(),
        model: rt.config.model.clone(),
        status: Status::Failed,
        timing: Default::default(),
        audit: vec![],
        review_issues: Vec::new(),
        sources: vec![],
        citation_versions: Default::default(),
        report: None,
        verification: VerifyReport::default(),
        prompt_cache_hit_tokens: 0,
        pending_delivery_ms: None,
    };
    let mut t = Turn {
        rt: rt.clone(),
        stream: TurnStream {
            start,
            timing: Default::default(),
            cancel,
            events,
        },
        scope: Arc::new(Scope::new(bound, history, online, report)),
        req,
        out,
        report_path: None,
        compressions_left: 1,
        prepared: Default::default(),
    };
    if let Err(e) = t.prepare().await {
        t.stream.check()?;
        t.out.reason = e.to_string();
        if !t.out.text.is_empty() {
            t.out.status = Status::Partial;
        }
        t.persist(false)?;
        return Ok(t.out);
    }
    if rt.config.async_chat_audit && !report && t.out.verification.blocking_issues.is_empty() {
        t.out.status = Status::Pending;
        t.out.reason = "独立审校进行中".into();
        t.persist(false)?;
        let provisional = t.out.clone();
        jobs.spawn(async move {
            let pending = t.out.text.clone();
            let issues = match t.background_review().await {
                Ok(issues) => issues,
                Err(err) => {
                    t.out.status = Status::ReviewedWithIssues;
                    t.out.reason = err.to_string();
                    let mut items = match t.out.audit.last() {
                        Some(AuditVerdict::Rejected(items)) => items.clone(),
                        _ => Vec::new(),
                    };
                    items.push(t.out.reason.clone());
                    items
                }
            };
            t.out.review_issues.clone_from(&issues);
            t.persist(true)?;
            let revised = pending != t.out.text;
            (t.stream.events)(StreamEvent::AuditUpdated {
                id: t.out.id.clone(),
                status: t.out.status,
                text: revised.then(|| t.out.text.clone()),
                revised,
                issues,
            });
            Ok(())
        });
        return Ok(provisional);
    }
    if let Err(e) = t.finish().await {
        t.stream.check()?;
        t.out.status = Status::Partial;
        t.out.reason = e.to_string();
    }
    t.stream.check()?;
    t.persist(false)?;
    Ok(t.out)
}
impl Turn {
    fn messages(&self) -> Vec<Value> {
        let mut m = vec![message("system", prompts::SYSTEM)];
        let mut index = Vec::new();
        for h in &self.scope.history {
            if let (Some(q), Some(s)) = (h["question"].as_str(), h["text"].as_str()) {
                m.push(message("user", q));
                m.push(message("assistant", s));
            }
            for r in h["sources"].as_array().into_iter().flatten() {
                index.push(json!({"turn":h["id"],"tool":r["name"],"file":r["result"]["file"],"version":r["result"]["version"],"page":r["result"]["page"],"address":r["args"]["address"],"url":r["result"]["url"]}));
            }
        }
        m.push(message(
            "system",
            format!(
                "本轮绑定材料：{}。前文证据索引（可调用 history_search）：{}。{}",
                self.scope
                    .assets
                    .keys()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join("，"),
                json!(index),
                prompts::budget(self.req.limit)
            ),
        ));
        m.push(message("user", &self.req.question));
        m
    }
    async fn generate(&mut self) -> Result<String> {
        let mut msgs = self.messages();
        let rt = &self.rt;
        for step in 0..=12 {
            let schemas = if step < 12 {
                self.scope.schemas.as_slice()
            } else {
                &[]
            };
            let level = if step == 0 && !schemas.is_empty() && !self.scope.assets.is_empty() {
                rt.config.tool_thinking
            } else {
                rt.config.primary_thinking
            };
            let reply = rt
                .request(
                    Request {
                        phase: Phase::Primary,
                        level,
                        messages: &msgs,
                        tools: schemas,
                    },
                    &mut self.stream,
                )
                .await?;
            if reply.calls.is_empty() {
                ensure!(!reply.content.trim().is_empty(), "模型未返回正文");
                return Ok(reply.content);
            }
            ensure!(!schemas.is_empty(), "工具循环超出上限");
            msgs.push(reply.history());
            let begin = Instant::now();
            let calls = reply
                .calls
                .into_values()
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
                            Ok(a) => {
                                let r = rt.tool(&name, a.clone(), scope).await;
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
            let mut formal = None;
            for r in receipts {
                if r.name == "report_save" && r.ok {
                    ensure!(formal.is_none(), "单轮只接受一份完整报告");
                    self.report_path = Some(tools::field(&r.result, "path")?.into());
                    formal = Some(tools::field(&r.args, "text")?.to_owned());
                }
                let result = serde_json::to_string(&r.result)?;
                msgs.push(json!({"role":"tool","tool_call_id":r.id,"content":result}));
                if tools::source(&r.name) {
                    self.req.evidence.push(r);
                }
            }
            // The staged report is the single authoritative body for review, chat delivery and export.
            if let Some(body) = formal {
                self.stream.text("primary", &body);
                return Ok(body);
            }
        }
        bail!("工具循环没有取得答文")
    }
    fn check_text(&mut self, body: &str) -> VerifyReport {
        let started = Instant::now();
        let ledger = self
            .prepared
            .get_or_init(|| PreparedVerification::new(&self.req));
        let report = ledger.verify(body, self.req.limit, self.req.report);
        self.stream.timing.l0_verify_calls += 1;
        self.stream.timing.l0_verify_ms += started.elapsed().as_millis() as u64;
        report
    }
    fn set_text(&mut self, body: String) {
        let checked = self.check_text(&body);
        self.accept_text(body, checked);
    }
    fn accept_text(&mut self, body: String, checked: VerifyReport) {
        self.out.verification = checked;
        self.req.draft.clone_from(&body);
        self.out.text = body;
    }
    fn blockers(&self) -> Vec<String> {
        self.out
            .verification
            .blocking_issues
            .iter()
            .map(|f| format!("{}　{}", f.claim, f.correction))
            .collect()
    }
    fn findings(&self) -> Vec<Finding> {
        let v = &self.out.verification;
        v.blocking_issues
            .iter()
            .chain(&v.warnings)
            .cloned()
            .collect()
    }
    fn report_draft(&self) -> Option<&str> {
        self.report_path.as_ref().map(|_| self.out.text.as_str())
    }
    async fn repair(&mut self, issues: &[String]) -> Result<()> {
        let payload = serde_json::to_string(&repair_packet(
            &self.req,
            self.report_draft(),
            &self.findings(),
            issues,
        ))?;
        let mut msgs = vec![
            message(
                "system",
                format!("{}{}", prompts::REPAIR, prompts::budget(self.req.limit)),
            ),
            message("user", payload),
        ];
        for attempt in 0..2 {
            let reply = self
                .rt
                .request(
                    Request {
                        phase: Phase::Repair,
                        level: self.rt.config.repair_thinking,
                        messages: &msgs,
                        tools: &[],
                    },
                    &mut self.stream,
                )
                .await?;
            ensure!(
                reply.calls.is_empty() && !reply.content.trim().is_empty(),
                "修订未得到完整答文"
            );
            if !looks_like_audit_json(&reply.content) {
                let checked = self.check_text(&reply.content);
                ensure!(
                    !checked
                        .blocking_issues
                        .iter()
                        .any(|f| f.code == Code::InternalMetaLeak),
                    "修订仍含内部过程，已保留原稿"
                );
                self.accept_text(reply.content, checked);
                return Ok(());
            }
            if attempt == 0 {
                msgs.push(message(
                    "user",
                    "上次返回了审稿对象。请直接回答原题，交付修订后的研究正文。",
                ));
            }
        }
        bail!("连续两次修订均返回审稿对象，已保留修订前的正文")
    }
    async fn prepare(&mut self) -> Result<()> {
        let body = self.generate().await?;
        ensure!(
            !looks_like_audit_json(&body),
            "初稿返回审稿对象，未取得可交付正文"
        );
        self.set_text(body);
        let hard = self.blockers();
        if !hard.is_empty() {
            self.repair(&hard).await?;
        }
        Ok(())
    }
    async fn review(&mut self) -> Result<AuditVerdict> {
        let mut msgs = vec![
            message("system", prompts::AUDIT),
            message(
                "user",
                serde_json::to_string(&audit_packet(
                    &self.req,
                    self.report_draft(),
                    &self.findings(),
                ))?,
            ),
        ];
        (self.stream.events)(StreamEvent::AuditStarted);
        let mut verdict = AuditVerdict::Unavailable;
        let mut diagnostic = String::new();
        for attempt in 0..2 {
            let reply = self
                .rt
                .request(
                    Request {
                        phase: Phase::Audit,
                        level: if attempt == 0 {
                            self.rt.config.audit_thinking
                        } else {
                            crate::ThinkingLevel::Off
                        },
                        messages: &msgs,
                        tools: &[],
                    },
                    &mut self.stream,
                )
                .await;
            let m = match reply {
                Ok(m) => m,
                Err(e) => {
                    if !diagnostic.is_empty() {
                        diagnostic.push_str("；格式重试请求失败：");
                    }
                    diagnostic.push_str(&e.to_string());
                    break;
                }
            };
            verdict = parse_audit_verdict(&m.content, Some(&m.finish));
            if verdict != AuditVerdict::Unavailable {
                break;
            }
            let preview: String = m.content.chars().take(200).collect();
            diagnostic = format!("finish_reason={}，响应前200字符：{}", m.finish, preview);
            if attempt == 0 {
                msgs.push(message("user", r#"上一次审校响应未按严格 JSON 输出。请重新核对同一份材料，仅输出 {"pass":true,"issues":[]} 或 {"pass":false,"issues":["具体问题与改法"]}。"#));
            }
        }
        let reason = (verdict == AuditVerdict::Unavailable).then_some(diagnostic);
        if let Some(reason) = &reason {
            self.out.reason.clone_from(reason);
        }
        self.out.audit.push(verdict.clone());
        (self.stream.events)(StreamEvent::AuditCompleted {
            verdict: verdict.clone(),
            reason,
        });
        self.stream.check()?;
        Ok(verdict)
    }
    fn compression_candidate(&mut self, m: &crate::llm::Reply) -> Result<VerifyReport> {
        ensure!(
            m.finish == "stop" && m.calls.is_empty() && !m.content.trim().is_empty(),
            "压缩未得到完整答文"
        );
        ensure!(!looks_like_audit_json(&m.content), "压缩返回了审稿对象");
        let next = self.check_text(&m.content);
        let old = &self.out.verification;
        if let Some(f) = next
            .blocking_issues
            .iter()
            .find(|f| !old.blocking_issues.contains(f))
        {
            bail!("压缩引入本地硬错：{}　{}", f.claim, f.correction);
        }
        for (types, label) in [
            (&["url:"][..], "官方链接"),
            (&["page:", "cell:"][..], "页码或单元格"),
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
        ensure!(next.visible_chars < old.visible_chars, "压缩没有缩短答文");
        Ok(next)
    }

    async fn compress(&mut self) -> Result<()> {
        let Some(limit) = self.req.limit else {
            return Ok(());
        };
        let mut feedback = String::new();
        if self.out.verification.over_limit_by > 0 && self.compressions_left > 0 {
            self.compressions_left -= 1;
            let current = self.out.verification.visible_chars;
            let anchors = self
                .out
                .verification
                .content_anchors
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n");
            let msgs = [
                message("system", prompts::compress(current, limit)),
                message("user", format!(
                    "原题：{}\n已核验的核心出处：\n{anchors}\n如有官方链接，至少保留其中 1 个；如有页码或单元格，至少保留其中 1 处。不要编造新数字。\n{feedback}\n完整待压缩正文：\n{}",
                    self.req.question, self.out.text
                )),
            ];
            let result = self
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
                .await;
            self.stream.check()?;
            match result.and_then(|m| self.compression_candidate(&m).map(|next| (m.content, next)))
            {
                Ok((text, next)) => {
                    self.accept_text(text, next);
                    feedback.clear();
                }
                Err(e) => feedback = format!("压缩候选未采纳：{e}。"),
            }
        }
        if self.out.verification.over_limit_by > 0 {
            let note = format!(
                "{feedback}保留完整答文，仍超 {} 字",
                self.out.verification.over_limit_by
            );
            ensure!(
                !self.req.report
                    && self.out.audit.last() == Some(&AuditVerdict::Approved)
                    && self.blockers().is_empty(),
                "{note}"
            );
            self.out.reason = note;
        }
        Ok(())
    }
    async fn finish(&mut self) -> Result<()> {
        ensure!(
            self.blockers().is_empty(),
            "本地核验未通过：{}",
            self.blockers().join("；")
        );
        if self.req.report {
            ensure!(self.report_path.is_some(), "未提交 report_save 报告正文");
            self.compress().await?;
        }
        if self.req.report || !self.out.verification.can_skip_llm_audit {
            let mut v = self.review().await?;
            if let AuditVerdict::Rejected(issues) = v {
                self.repair(&issues).await?;
                ensure!(
                    self.blockers().is_empty(),
                    "修订后仍有本地硬错：{}",
                    self.blockers().join("；")
                );
                if self.req.report {
                    self.compress().await?;
                }
                v = self.review().await?;
            }
            verdict_ok(&v, &self.out.reason)?;
        }
        self.out.reason.clear();
        if !self.req.report {
            self.compress().await?;
        }
        self.stream.check()?;
        self.out.status = Status::Completed;
        Ok(())
    }
    async fn background_review(&mut self) -> Result<Vec<String>> {
        let mut verdict = self.review().await?;
        if let AuditVerdict::Rejected(issues) = verdict {
            let safe = self.out.text.clone();
            self.repair(&issues).await?;
            let hard = self.blockers();
            if !hard.is_empty() {
                self.set_text(safe);
                self.out.status = Status::ReviewedWithIssues;
                let issues = [issues, hard].concat();
                self.out.reason = issues.join("；");
                return Ok(issues);
            }
            verdict = self.review().await?;
            if verdict != AuditVerdict::Approved {
                // The revision has never passed independent review. Keep the L0-checked draft the user saw.
                self.set_text(safe);
                if let AuditVerdict::Rejected(second) = &mut verdict {
                    for first in issues {
                        if !second.contains(&first) {
                            second.push(first);
                        }
                    }
                }
            }
        }
        match verdict {
            AuditVerdict::Approved => {
                self.out.reason.clear();
                self.compress().await?;
                self.out.status = Status::Completed;
                Ok(Vec::new())
            }
            AuditVerdict::Rejected(issues) => {
                self.out.status = Status::ReviewedWithIssues;
                self.out.reason = issues.join("；");
                Ok(issues)
            }
            AuditVerdict::Unavailable => {
                self.out.status = Status::Partial;
                Ok(vec![self.out.reason.clone()])
            }
        }
    }
    fn persist(&mut self, background: bool) -> Result<()> {
        // The first draft can itself contain process notes. If repair failed there is no clean fallback.
        if self
            .out
            .verification
            .blocking_issues
            .iter()
            .any(|f| f.code == Code::InternalMetaLeak)
        {
            self.set_text(String::new());
            self.out.status = Status::Failed;
            self.out.reason = "未取得可交付的研究正文".into();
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
                    .or_else(|| a.strip_prefix("page:"))?;
                let (file, _) = source.rsplit_once('#')?;
                Some((file.to_owned(), self.req.materials.get(file)?.version))
            })
            .collect();
        self.out.timing = self.stream.timing.clone();
        self.out.prompt_cache_hit_tokens = self.out.timing.cached_input_tokens;
        self.out.timing.total_ms = self.stream.start.elapsed().as_millis() as u64;
        if self.out.status == Status::Pending {
            self.out.pending_delivery_ms = Some(self.out.timing.total_ms);
        }
        let publish_path = self
            .report_path
            .as_deref()
            .filter(|_| self.out.status == Status::Completed);
        self.rt.tools.persist(
            &mut self.out,
            background,
            &self.stream,
            publish_path,
            &self.req.materials,
        )?;
        if !background {
            (self.stream.events)(StreamEvent::TurnDelivered {
                id: self.out.id.clone(),
                status: self.out.status,
                text: self.out.text.clone(),
            });
        }
        Ok(())
    }
}
fn verdict_ok(v: &AuditVerdict, detail: &str) -> Result<()> {
    match v {
        AuditVerdict::Approved => Ok(()),
        AuditVerdict::Rejected(issues) => Err(anyhow!("独立审校退回：{}", issues.join("；"))),
        AuditVerdict::Unavailable => bail!("独立审校不可用。{detail}"),
    }
}
