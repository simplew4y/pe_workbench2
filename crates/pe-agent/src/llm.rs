use crate::{CancellationToken, EventSink, Runtime, StreamEvent, ThinkingLevel};
use anyhow::{anyhow, bail, ensure, Context, Result};
use futures_util::StreamExt;
use pe_core::{TokenCount, TurnTiming};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::BTreeMap, time::Instant};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Phase {
    Primary,
    Repair,
    Audit,
    Compression,
}
impl Phase {
    fn name(self) -> &'static str {
        match self {
            Self::Primary => "primary",
            Self::Repair => "repair",
            Self::Audit => "audit",
            Self::Compression => "compression",
        }
    }
    fn count(self, t: &mut TurnTiming) {
        *match self {
            Self::Primary => &mut t.primary_calls,
            Self::Repair => &mut t.repair_calls,
            Self::Audit => &mut t.audit_calls,
            Self::Compression => &mut t.compression_calls,
        } += 1;
    }
}
pub(crate) struct TurnStream {
    pub start: Instant,
    pub timing: TurnTiming,
    pub events: EventSink,
    pub cancel: CancellationToken,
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
    pub fn history(&self) -> Value {
        let mut m = json!({"role":"assistant","content":self.content});
        if !self.calls.is_empty() {
            m["tool_calls"] = json!(self
                .calls
                .values()
                .map(|c| json!({"type":"function","id":c.id,"function":c.function}))
                .collect::<Vec<_>>());
            // DeepSeek needs this field verbatim even across several rounds of tools.
            m["reasoning_content"] = json!(self.reasoning);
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
    done: bool,
}
impl Decoder<'_> {
    fn frame(&mut self, data: &str) -> Result<()> {
        if data.trim() == "[DONE]" {
            self.done = true;
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).context("无效的 SSE JSON")?;
        if let Some(e) = v.get("error") {
            bail!(
                "模型流错误：{}",
                e["message"].as_str().unwrap_or("未知错误")
            );
        }
        if let Some(u) = v["usage"].as_object() {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            self.usage = TokenCount {
                input: n("prompt_tokens"),
                output: n("completion_tokens"),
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
            if let Some(s) = d["reasoning_content"].as_str().filter(|s| !s.is_empty()) {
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

impl Runtime {
    pub(crate) async fn request(&self, req: Request<'_>, state: &mut TurnStream) -> Result<Reply> {
        state.check()?;
        let phase = req.phase;
        phase.count(&mut state.timing);
        let thinking = req.level != ThinkingLevel::Off;
        let max_tokens = match req.level {
            ThinkingLevel::High => 16000,
            ThinkingLevel::Off if phase != Phase::Audit => 4096,
            _ => 8192,
        };
        let mut body = json!({
            "model":self.config.model,
            "messages":req.messages,
            "thinking":{"type":if thinking{"enabled"}else{"disabled"}},
            "max_tokens":max_tokens,
            "stream":true,
            "stream_options":{"include_usage":true},
        });
        if thinking {
            body["reasoning_effort"] = json!(req.level);
        }
        if phase == Phase::Audit {
            body["response_format"] = json!({"type":"json_object"});
        }
        if !req.tools.is_empty() {
            body["tools"] = json!(req.tools);
        }
        let mut http = self.client.post(&self.config.endpoint).json(&body);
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
            done: false,
        };
        let read = async {
            let response = http.send().await?.error_for_status()?;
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
            ensure!(d.done, "SSE 提前断开，缺少 [DONE]");
            // These stages validate finished candidates themselves and can retry a truncated response.
            if matches!(phase, Phase::Audit | Phase::Compression) && d.reply.finish != "stop" {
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
        if phase == Phase::Audit {
            t.audit_ms += started.elapsed().as_millis() as u64;
        }
        t.input_tokens += d.usage.input;
        t.output_tokens += d.usage.output;
        t.cached_input_tokens += d.usage.cache_read;
        let u = match phase {
            Phase::Primary => &mut t.stage_tokens.primary,
            Phase::Audit => &mut t.stage_tokens.audit,
            Phase::Repair => &mut t.stage_tokens.repair,
            Phase::Compression => &mut t.stage_tokens.compression,
        };
        u.input += d.usage.input;
        u.output += d.usage.output;
        u.cache_read += d.usage.cache_read;
        res?;
        Ok(d.reply)
    }
}
