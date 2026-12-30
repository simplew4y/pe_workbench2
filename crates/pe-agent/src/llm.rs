use crate::{CancellationToken, EventSink, ModelFailure, Runtime, StreamEvent, ThinkingLevel};
use anyhow::{anyhow, bail, ensure, Context, Result};
use futures_util::StreamExt;
use pe_core::{GenerationUsage, TokenCount, TurnTiming};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    Inputs,
    Primary,
    /// Zero starts a revision. Subsequent steps consume read-only tool results.
    Repair {
        step: u8,
        scoped: bool,
    },
    Reconcile(usize),
    Audit,
    AuditFormat,
    Compression,
}
// Reconciliation shares one wall-clock budget across transport retries.
// A local two-slot decoder must have time to finish the entire JSON response
// and return its usage trailer even at a sustained 40 tokens per second.
fn reconcile_budget(local: bool, limit: u64) -> Duration {
    Duration::from_secs(if local {
        (limit.div_ceil(40) + 6).clamp(12, 60)
    } else {
        12
    })
}

#[test]
fn reconciliation_is_bounded_for_every_backend() {
    assert_eq!(reconcile_budget(false, 1536).as_secs(), 12);
    assert_eq!(reconcile_budget(true, 1536).as_secs(), 45);
    assert_eq!(reconcile_budget(true, 2048).as_secs(), 58);
    assert_eq!(reconcile_budget(true, 65536).as_secs(), 60);
    assert_eq!(reconcile_budget(true, 16).as_secs(), 12);
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Inputs => "inputs",
            Self::Primary => "primary",
            Self::Repair { .. } => "repair",
            Self::Reconcile(_) => "reconcile",
            Self::Audit => "audit",
            Self::AuditFormat => "audit_format",
            Self::Compression => "compression",
        }
    }
    fn count(self, t: &mut TurnTiming) {
        *match self {
            Self::Inputs => &mut t.intent_calls,
            Self::Primary => &mut t.primary_calls,
            Self::Repair { .. } => &mut t.repair_calls,
            Self::Reconcile(_) => &mut t.reconcile_calls,
            Self::Audit => &mut t.audit_calls,
            Self::AuditFormat => &mut t.audit_format_calls,
            Self::Compression => &mut t.compression_calls,
        } += 1;
    }
}
pub(crate) const WORKBOOK_REVISIONS: u32 = 2;
pub(crate) const REPAIR_LOOKUPS: u8 = 4;
// Ordinary answers have one batch of read-only lookups in their single edit.
pub(crate) const CHAT_REPAIR_LOOKUPS: u8 = 1;
pub(crate) struct TurnStream {
    pub start: Instant,
    pub report: bool,
    pub workbook_chat: bool,
    pub full_revision_review: bool,
    pub timing: TurnTiming,
    pub events: EventSink,
    pub cancel: CancellationToken,
    pub model_failure: Option<ModelFailure>,
    pub model_http_status: Option<u16>,
    pub stopped_body: Option<String>,
}
impl TurnStream {
    pub fn check(&self) -> Result<()> {
        ensure!(!self.cancel.is_cancelled(), "轮次已取消");
        Ok(())
    }
    pub fn text(&mut self, phase: &'static str, s: &str) {
        if s.is_empty() {
            return;
        }
        if self.timing.first_token_ms.is_none() && s.chars().any(|ch| !ch.is_whitespace()) {
            self.timing.first_token_ms = Some(self.start.elapsed().as_millis() as u64);
        }
        (self.events)(StreamEvent::TextDelta {
            phase,
            text: s.into(),
        });
    }
}
#[derive(Default, Serialize, Deserialize, Clone)]
pub(crate) struct Function {
    pub name: String,
    pub arguments: String,
}
#[derive(Default, Clone)]
pub(crate) struct Call {
    pub id: String,
    pub function: Function,
}
#[derive(Default)]
pub(crate) struct Reply {
    pub content: String,
    reasoning: String,
    pub calls: BTreeMap<usize, Call>,
    pub finish: String,
}
impl Reply {
    pub fn has_answer(&self) -> bool {
        let text = self.content.trim();
        self.calls.is_empty()
            && !text.is_empty()
            && !text.starts_with("<tool_call>")
            && !text.starts_with("<think>")
    }

    pub fn history(&self, config: &crate::AgentConfig) -> Value {
        let mut m = json!({"role":"assistant","content":self.content});
        if !self.calls.is_empty() {
            m["tool_calls"] = json!(self
                .calls
                .values()
                .map(|c| json!({"type":"function","id":c.id,"function":c.function}))
                .collect::<Vec<_>>());
            // DeepSeek needs this field verbatim even across several rounds of tools.
            if config.wire_style() == crate::ApiStyle::DeepSeek {
                m["reasoning_content"] = json!(self.reasoning);
            } else if config.local_qwen4.as_ref().is_some_and(|q| q.is_autodl()) {
                m["reasoning"] = json!(self.reasoning);
            }
        }
        m
    }
}
pub(crate) struct Request<'a> {
    pub phase: Phase,
    pub level: ThinkingLevel,
    pub messages: &'a [Value],
    pub tools: &'a [Value],
}
struct Decoder<'a> {
    state: &'a mut TurnStream,
    phase: Phase,
    reply: Reply,
    usage: TokenCount,
    output_tokens: Option<u64>,
    reasoning_tokens: Option<u64>,
    done: bool,
}
impl Decoder<'_> {
    fn frame(&mut self, data: &str) -> Result<()> {
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).context("无效的 SSE JSON")?;
        if let Some(e) = v.get("error").filter(|e| !e.is_null()) {
            // An HTTP 200 stream can still carry an error event. Its code
            // need not be an HTTP status. Never echo untrusted event text.
            self.state.model_failure =
                Some(classify_detail(e).unwrap_or(ModelFailure::InvalidResponse));
            bail!("模型服务返回流错误");
        }
        if let Some(u) = v["usage"].as_object() {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            self.output_tokens = u.get("completion_tokens").and_then(Value::as_u64);
            self.reasoning_tokens =
                v["usage"]["completion_tokens_details"]["reasoning_tokens"].as_u64();
            self.usage = TokenCount {
                input: n("prompt_tokens"),
                output: self.output_tokens.unwrap_or(0),
                cache_read: u
                    .get("prompt_cache_hit_tokens")
                    .and_then(Value::as_u64)
                    .or_else(|| v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64())
                    .unwrap_or(0),
            };
        }
        for choice in v["choices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| c["index"].as_u64().unwrap_or(0) == 0)
        {
            let d = &choice["delta"];
            if let Some(s) = d["reasoning_content"]
                .as_str()
                .filter(|s| !s.is_empty())
                .or_else(|| d["reasoning"].as_str().filter(|s| !s.is_empty()))
            {
                self.reply.reasoning.push_str(s);
                (self.state.events)(StreamEvent::ThinkingDelta {
                    phase: self.phase.name(),
                    text: s.into(),
                });
            }
            if let Some(s) = d["content"].as_str() {
                self.reply.content.push_str(s);
                if self.phase == Phase::Primary {
                    self.state.text(self.phase.name(), s);
                }
            }
            for f in d["tool_calls"].as_array().into_iter().flatten() {
                let i = f["index"].as_u64().context("工具增量缺少 index")?;
                let c = self.reply.calls.entry(i as usize).or_default();
                for (field, fragment) in [
                    (&mut c.id, &f["id"]),
                    (&mut c.function.name, &f["function"]["name"]),
                    (&mut c.function.arguments, &f["function"]["arguments"]),
                ] {
                    if let Some(s) = fragment.as_str() {
                        field.push_str(s);
                    }
                }
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.reply.finish = reason.into();
            }
        }
        Ok(())
    }
}

#[derive(Debug)]
struct MissingDone;
impl std::fmt::Display for MissingDone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SSE 提前断开，缺少 [DONE]")
    }
}
impl std::error::Error for MissingDone {}

// Never store or echo arbitrary upstream text (it can include keys, document
// contents or prompt fragments). Only retain the status and a known category.
fn http_failure(status: u16, bytes: &[u8]) -> ModelFailure {
    match status {
        401 | 403 => ModelFailure::AccessDenied,
        402 => ModelFailure::InsufficientBalance,
        429 => ModelFailure::RateLimited,
        408 | 500 | 502 | 503 | 504 => ModelFailure::Interrupted,
        _ => {
            let body = serde_json::from_slice::<Value>(bytes).unwrap_or_default();
            let error = body.get("error").unwrap_or(&body);
            classify_detail(error).unwrap_or(ModelFailure::InvalidRequest)
        }
    }
}

fn classify_detail(error: &Value) -> Option<ModelFailure> {
    let code = error["code"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let msg = error["message"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if code == "context_length_exceeded"
        || msg.contains("context length")
        || msg.contains("maximum context")
        || msg.contains("max_model_len")
    {
        Some(ModelFailure::ContextLength)
    } else if code == "insufficient_balance" || msg.contains("insufficient balance") {
        Some(ModelFailure::InsufficientBalance)
    } else if code == "model_not_found" || msg.contains("model does not exist") {
        Some(ModelFailure::ModelNotFound)
    } else {
        None
    }
}

async fn read_error(response: &mut reqwest::Response) -> ModelFailure {
    let mut prefix = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(2), async {
        while let Ok(Some(chunk)) = response.chunk().await {
            if prefix.len() + chunk.len() > 8192 {
                break;
            }
            prefix.extend_from_slice(&chunk);
        }
    })
    .await;
    http_failure(response.status().as_u16(), &prefix)
}

fn failure(error: &anyhow::Error) -> ModelFailure {
    if error.is::<MissingDone>() {
        return ModelFailure::Interrupted;
    }
    let Some(http) = error.downcast_ref::<reqwest::Error>() else {
        return ModelFailure::InvalidResponse;
    };
    match http.status().map(|s| s.as_u16()) {
        Some(status) => http_failure(status, &[]),
        // This client reads raw bytes. Invalid JSON and incomplete tool calls
        // are parsed separately and must never trigger a transport retry.
        None if http.is_timeout()
            || http.is_connect()
            || http.is_body()
            || http.is_decode()
            || error.chain().any(|e| {
                e.downcast_ref::<hyper::Error>()
                    .is_some_and(|h| h.is_incomplete_message() || h.is_closed())
            })
            || error.chain().any(|e| {
                e.downcast_ref::<std::io::Error>().is_some_and(|io| {
                    matches!(
                        io.kind(),
                        std::io::ErrorKind::ConnectionReset
                            | std::io::ErrorKind::BrokenPipe
                            | std::io::ErrorKind::ConnectionAborted
                            | std::io::ErrorKind::UnexpectedEof
                    )
                })
            }) =>
        {
            ModelFailure::Interrupted
        }
        None => ModelFailure::InvalidRequest,
    }
}

impl Runtime {
    pub(crate) async fn request(&self, req: Request<'_>, state: &mut TurnStream) -> Result<Reply> {
        state.check()?;
        let phase = req.phase;
        // A single guard at the transport boundary covers all paths, including
        // length edits. Retries reuse the immutable body below this guard.
        match phase {
            Phase::Audit => {
                let t = &state.timing;
                let limit = if state.workbook_chat {
                    1 + t.revision_rounds.min(WORKBOOK_REVISIONS)
                } else if state.report || (state.full_revision_review && t.revision_rounds == 1) {
                    2
                } else {
                    1
                };
                ensure!(t.audit_rounds < limit, "本轮审校已完成");
                state.timing.audit_rounds += 1;
            }
            Phase::Compression => {
                let t = &mut state.timing;
                ensure!(
                    t.audit_rounds == 0 && t.compression_calls == 0,
                    "仅允许在审校前压缩一次"
                );
                // Reports keep their existing shared edit limit. Preparing a
                // chat draft must not consume the only fix for a review finding.
                if state.report {
                    t.revision_rounds += 1;
                }
            }
            Phase::Repair { step, .. } => {
                let t = &mut state.timing;
                let limit = if state.workbook_chat {
                    WORKBOOK_REVISIONS
                } else {
                    1
                };
                let lookups = if state.workbook_chat {
                    REPAIR_LOOKUPS
                } else if self.config.full_chat_review && !state.report {
                    CHAT_REPAIR_LOOKUPS
                } else {
                    0
                };
                ensure!(
                    t.audit_rounds > 0
                        && if step == 0 {
                            t.revision_rounds < limit
                        } else {
                            t.revision_rounds > 0 && step <= lookups
                        },
                    "修订超出本轮审校预算"
                );
                if step == 0 {
                    t.revision_rounds += 1;
                }
            }
            Phase::AuditFormat => {
                ensure!(
                    state.timing.audit_format_calls == 0 && req.level == ThinkingLevel::Off,
                    "审校格式仅允许一次非思考模式修复"
                );
            }
            Phase::Reconcile(_) => {
                let t = &state.timing;
                ensure!(
                    !state.report
                        && t.audit_rounds == 1
                        && t.revision_rounds == 1
                        && t.repair_calls > 0
                        && (t.reconcile_calls == 0
                            || self.config.local_qwen4.is_some() && t.reconcile_calls == 1)
                        && req.level == ThinkingLevel::Off
                        && req.tools.is_empty(),
                    "普通聊天修订后的逐项复核已达上限"
                );
            }
            _ => {}
        }
        let thinking = req.level != ThinkingLevel::Off;
        let max_tokens = match req.level {
            // A repair returns the entire answer, not just the edited paragraphs.
            _ if matches!(phase, Phase::Primary | Phase::Repair { .. })
                && self.config.local_qwen4.is_some() =>
            {
                self.config
                    .local_qwen4
                    .as_ref()
                    .expect("configured Qwen4")
                    .output_limit()
            }
            _ if matches!(phase, Phase::Inputs | Phase::AuditFormat) => 800,
            _ if matches!(phase, Phase::Reconcile(_)) => {
                if self.config.local_qwen4.is_some() {
                    if state.timing.reconcile_calls == 0 {
                        2048
                    } else {
                        4096
                    }
                } else {
                    1536
                }
            }
            ThinkingLevel::Off if phase == Phase::Audit => 8192,
            ThinkingLevel::Off => 4096,
            ThinkingLevel::Low | ThinkingLevel::High => 16_384,
        };
        let mut body = json!({
            "model":self.config.model,
            "messages":req.messages,
            "max_tokens":max_tokens,
            "stream":true,
            "stream_options":{"include_usage":true},
        });
        let style = self.config.wire_style();
        match style {
            crate::ApiStyle::DeepSeek => {
                body["thinking"] = json!({"type":if thinking{"enabled"}else{"disabled"}});
                if thinking {
                    body["reasoning_effort"] = json!(req.level);
                }
            }
            crate::ApiStyle::Qwen if self.config.local_qwen4.is_some() => {
                body["chat_template_kwargs"] = json!({"enable_thinking":thinking});
            }
            crate::ApiStyle::Qwen => body["enable_thinking"] = json!(thinking),
            _ => {}
        }
        // Some thinking models cannot combine JSON mode and reasoning. The
        // same strict JSON parser still validates every audit and input result.
        if matches!(
            phase,
            Phase::Audit
                | Phase::Inputs
                | Phase::AuditFormat
                | Phase::Reconcile(_)
                | Phase::Repair { scoped: true, .. }
        ) && !(style == crate::ApiStyle::Qwen && thinking)
        {
            body["response_format"] = json!({"type":"json_object"});
        }
        // vLLM supports constrained JSON decoding with thinking off.
        // Keep provider-specific options out of other backends and phases.
        if let (Phase::Reconcile(count), Some(_)) = (phase, &self.config.local_qwen4) {
            body["response_format"] = crate::revision::response_format(count);
            body["temperature"] = json!(0);
        }
        if !req.tools.is_empty() {
            body["tools"] = json!(req.tools);
        }
        // Retry just this immutable model request. A fresh decoder discards
        // interrupted text and tool fragments; only complete replies execute.
        state.model_failure = None;
        state.model_http_status = None;
        state.stopped_body = None;
        let _slot = if let Some(local) = &self.config.local_qwen4 {
            let slot = tokio::select! {
                _ = state.cancel.cancelled() => bail!("轮次已取消"),
                result = local.slots.acquire() => result?,
            };
            local.fit(&self.client, &mut body, state).await?;
            // vLLM counts reasoning and visible text against the same maximum.
            // Reserve space for the actual answer or verdict after context fitting.
            if local.is_autodl()
                && thinking
                && matches!(phase, Phase::Primary | Phase::Repair { .. })
            {
                body["thinking_token_budget"] = json!(crate::LocalQwen4::AUTODL_THINKING);
            } else if thinking
                && (matches!(phase, Phase::Repair { .. })
                    || req.tools.is_empty() && matches!(phase, Phase::Primary | Phase::Audit))
            {
                let available = body["max_tokens"]
                    .as_u64()
                    .expect("numeric generation limit");
                let budget = (available / 2).min(16_384);
                if budget > 0 {
                    body["thinking_token_budget"] = json!(budget);
                }
            }
            Some(slot)
        } else {
            None
        };
        let mut delays = [1, 3].into_iter();
        let mut retries = 0;
        // The answer is already usable. Bound the whole follow-up check,
        // including transport retries, instead of timing each attempt afresh.
        let deadline = matches!(phase, Phase::Reconcile(_)).then(|| {
            Instant::now()
                + reconcile_budget(
                    self.config.local_qwen4.is_some(),
                    body["max_tokens"].as_u64().unwrap_or(max_tokens),
                )
        });
        loop {
            state.check()?;
            let result = self.request_once(&body, phase, state, deadline).await;
            state.check()?;
            if let Err(e) = &result {
                let kind = state.model_failure.take().unwrap_or_else(|| failure(e));
                // The optional JSON type repair is a single physical request.
                // A dropped format reply leaves this verdict unavailable.
                if kind == ModelFailure::Interrupted && phase != Phase::AuditFormat {
                    if let Some(seconds) = delays.next().filter(|s| {
                        deadline.is_none_or(|end| Instant::now() + Duration::from_secs(*s) < end)
                    }) {
                        retries += 1;
                        (state.events)(StreamEvent::ModelRetry {
                            attempt: Some(retries),
                        });
                        tokio::select! {
                            biased;
                            _ = state.cancel.cancelled() => bail!("轮次已取消"),
                            _ = tokio::time::sleep(Duration::from_secs(seconds)) => {}
                        }
                        state.check()?;
                        state.timing.transport_retries += 1;
                        continue;
                    }
                }
                state.model_failure = Some(kind);
                state.model_http_status = e
                    .downcast_ref::<reqwest::Error>()
                    .and_then(|err| err.status())
                    .map(|s| s.as_u16());
            }
            if retries > 0 {
                (state.events)(StreamEvent::ModelRetry { attempt: None });
            }
            return result;
        }
    }

    async fn request_once(
        &self,
        body: &Value,
        phase: Phase,
        state: &mut TurnStream,
        deadline: Option<Instant>,
    ) -> Result<Reply> {
        phase.count(&mut state.timing);
        let mut http = self.client.post(&self.config.endpoint).json(body);
        if let Some(end) = deadline {
            http = http.timeout(
                self.config
                    .timeout
                    .min(end.saturating_duration_since(Instant::now())),
            );
        }
        if let Some(key) = &self.config.api_key {
            http = http.bearer_auth(key);
        }
        let cancel = state.cancel.clone();
        let started = Instant::now();
        let mut d = Decoder {
            state,
            phase,
            reply: Reply::default(),
            usage: TokenCount::default(),
            output_tokens: None,
            reasoning_tokens: None,
            done: false,
        };
        let read = async {
            let mut response = http.send().await.map_err(reqwest::Error::without_url)?;
            if let Err(err) = response.error_for_status_ref() {
                d.state.model_failure = Some(read_error(&mut response).await);
                return Err(err.without_url().into());
            }
            let mut stream = response.bytes_stream();
            // Split bytes before UTF-8 decoding. An HTTP chunk can end inside a Chinese character.
            let mut pending = Vec::new();
            let mut data = Vec::new();
            while let Some(part) = stream.next().await {
                pending.extend(part?);
                let mut consumed = 0;
                while let Some(n) = pending[consumed..].iter().position(|b| *b == b'\n') {
                    let line = std::str::from_utf8(&pending[consumed..consumed + n])?
                        .trim_end_matches('\r');
                    consumed += n + 1;
                    if line.is_empty() && !data.is_empty() {
                        d.frame(&data.join("\n"))?;
                        data.clear();
                        if d.done {
                            break;
                        }
                    } else if let Some(s) = line.strip_prefix("data:") {
                        data.push(s.strip_prefix(' ').unwrap_or(s).to_owned());
                    }
                }
                pending.drain(..consumed);
                if d.done {
                    break;
                }
            }
            ensure!(d.done, MissingDone);
            // These stages reject unfinished candidates in their own parsers.
            if matches!(
                phase,
                Phase::Audit | Phase::AuditFormat | Phase::Compression | Phase::Reconcile(_)
            ) && d.reply.finish != "stop"
            {
                return Ok(());
            }
            ensure!(
                matches!(d.reply.finish.as_str(), "stop" | "tool_calls"),
                "模型回复不完整：{}",
                d.reply.finish
            );
            ensure!(
                d.reply
                    .calls
                    .values()
                    .all(|c| !c.id.is_empty() && !c.function.name.is_empty()),
                "模型返回不完整的工具调用"
            );
            ensure!(
                d.reply.calls.is_empty() == (d.reply.finish == "stop"),
                "工具调用与结束标记不一致"
            );
            Ok::<(), anyhow::Error>(())
        };
        let res =
            tokio::select! {biased; _=cancel.cancelled()=>Err(anyhow!("轮次已取消")),r=read=>r};
        let t = &mut d.state.timing;
        // Retain the end marker even for rejected/truncated candidates. Never
        // forward arbitrary provider error text through the public timing API.
        let finish_reason = match d.reply.finish.as_str() {
            "" => None,
            s @ ("stop"
            | "tool_calls"
            | "length"
            | "content_filter"
            | "insufficient_system_resource") => Some(s.to_owned()),
            _ => Some("other".to_owned()),
        };
        t.generations.push(GenerationUsage {
            phase: phase.name().into(),
            max_tokens: body["max_tokens"]
                .as_u64()
                .expect("numeric generation limit"),
            finish_reason,
            received_done: d.done,
            output_tokens: d.output_tokens,
            reasoning_tokens: d.reasoning_tokens,
            reasoning_chars: d.reply.reasoning.chars().count(),
            content_chars: d.reply.content.chars().count(),
        });
        t.input_tokens += d.usage.input;
        t.output_tokens += d.usage.output;
        t.cached_input_tokens += d.usage.cache_read;
        let (u, ms) = match phase {
            Phase::Inputs => (&mut t.stage_tokens.intent, &mut t.intent_ms),
            Phase::Primary => (&mut t.stage_tokens.primary, &mut t.primary_ms),
            Phase::Audit => (&mut t.stage_tokens.audit, &mut t.audit_ms),
            Phase::AuditFormat => (&mut t.stage_tokens.audit_format, &mut t.audit_format_ms),
            Phase::Repair { .. } => (&mut t.stage_tokens.repair, &mut t.repair_ms),
            Phase::Reconcile(_) => (&mut t.stage_tokens.reconcile, &mut t.reconcile_ms),
            Phase::Compression => (&mut t.stage_tokens.compression, &mut t.compression_ms),
        };
        *ms += started.elapsed().as_millis() as u64;
        u.input += d.usage.input;
        u.output += d.usage.output;
        u.cache_read += d.usage.cache_read;
        // Some streams end between finish_reason=stop and [DONE]. The
        // content is usable for a labelled display if all retries fail,
        // but it must never be treated as a successful model request.
        if phase == Phase::Primary
            && d.reply.finish == "stop"
            && d.reply.calls.is_empty()
            && !d.reply.content.trim().is_empty()
            && res
                .as_ref()
                .is_err_and(|e| failure(e) == ModelFailure::Interrupted)
            && !pe_verify::review_packet::looks_like_audit_json(&d.reply.content)
        {
            d.state.stopped_body = Some(std::mem::take(&mut d.reply.content));
        }
        res?;
        Ok(d.reply)
    }
}
