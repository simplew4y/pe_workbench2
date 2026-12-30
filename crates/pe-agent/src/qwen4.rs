//! Settings for local and AutoDL vLLM instances, independent of the cloud Qwen API.
use crate::{llm::TurnStream, AgentConfig, ApiStyle, ModelFailure};
use anyhow::{bail, ensure, Result};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct LocalQwen4 {
    base: Url,
    autodl: bool,
    api_key: Option<String>,
    pub(crate) slots: Arc<Semaphore>,
}

impl LocalQwen4 {
    pub const MODEL: &'static str = "qwen4-35b-a3b-fp8";
    pub const CONTEXT: u64 = 524_288;
    pub const OUTPUT: u64 = 65_536;
    pub const AUTODL_OUTPUT: u64 = 32 * 1024;
    pub const AUTODL_INPUT: u64 = Self::CONTEXT - Self::AUTODL_OUTPUT;
    pub const AUTODL_THINKING: u64 = Self::AUTODL_OUTPUT - 8 * 1024;
    pub const CONCURRENCY: usize = 2;

    pub fn new(base: &str) -> Result<Self> {
        let base = Url::parse(base)?;
        ensure!(
            base.scheme() == "http"
                && matches!(base.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"))
                && matches!(base.path(), "/v1" | "/v1/")
                && base.username().is_empty()
                && base.password().is_none()
                && base.query().is_none()
                && base.fragment().is_none(),
            "PE_QWEN4_BASE_URL 需要本机 HTTP 地址，路径为 /v1"
        );
        Ok(Self {
            base,
            autodl: false,
            api_key: None,
            slots: Arc::new(Semaphore::new(Self::CONCURRENCY)),
        })
    }

    pub fn autodl(base: &str, api_key: Option<String>) -> Result<Self> {
        let base = Url::parse(base.trim_end_matches('/'))?;
        let loopback = matches!(base.host_str(), Some("127.0.0.1" | "[::1]" | "localhost"));
        ensure!((base.scheme() == "https" || (loopback && base.scheme() == "http"))
            && base.username().is_empty() && base.password().is_none()
            && base.query().is_none() && base.fragment().is_none()
            && base.path().ends_with("/v1"), "AUTODL_BASE_URL 需要以 /v1 结尾的 HTTPS 或本机回环 HTTP 基址，不能包含凭据、查询参数或片段");
        ensure!(
            loopback || api_key.as_ref().is_some_and(|s| !s.trim().is_empty()),
            "请配置 AUTODL_API_KEY"
        );
        Ok(Self {
            base,
            autodl: true,
            api_key,
            slots: Arc::new(Semaphore::new(Self::CONCURRENCY)),
        })
    }

    pub fn is_autodl(&self) -> bool {
        self.autodl
    }

    pub fn output_limit(&self) -> u64 {
        if self.autodl {
            Self::AUTODL_OUTPUT
        } else {
            Self::OUTPUT
        }
    }

    pub fn configure(&self, cfg: &mut AgentConfig) -> Result<()> {
        cfg.model = Self::MODEL.into();
        cfg.endpoint = format!(
            "{}/chat/completions",
            self.base.as_str().trim_end_matches('/')
        );
        cfg.api_style = ApiStyle::Qwen;
        cfg.api_key.clone_from(&self.api_key);
        cfg.local_qwen4 = Some(self.clone());
        // At two simultaneous long generations, 64K output may take ~10 minutes.
        cfg.timeout = Duration::from_secs(900);
        Ok(())
    }

    // Small requests have ample headroom. For large requests ask vLLM to count
    // the rendered chat template (including tools), never truncate evidence.
    pub(crate) async fn fit(
        &self,
        client: &Client,
        body: &mut Value,
        state: &mut TurnStream,
    ) -> Result<()> {
        if !self.autodl && serde_json::to_vec(body)?.len() < 256 * 1024 {
            return Ok(());
        }
        let mut retried = false;
        loop {
            let mut input = json!({
                "model":Self::MODEL, "messages":body["messages"],
                "chat_template_kwargs":body["chat_template_kwargs"], "add_generation_prompt":true
            });
            if let Some(tools) = body.get("tools") {
                input["tools"] = tools.clone();
            }
            #[derive(serde::Deserialize)]
            struct Count {
                count: u64,
                max_model_len: u64,
            }
            // Resolve from the configured /v1 path to preserve the gateway prefix.
            let url = if self.autodl {
                self.base.join("tokenize")?
            } else {
                self.base.join("/tokenize")?
            };
            let mut req = client
                .post(url)
                .timeout(Duration::from_secs(45))
                .json(&input);
            if let Some(key) = &self.api_key {
                req = req.bearer_auth(key);
            }
            let count = tokio::select! {
                _ = state.cancel.cancelled() => bail!("轮次已取消"),
                result = async { req.send().await?.error_for_status()?.json::<Count>().await } => result,
            };
            let count = count.map_err(|e| {
                state.model_failure = Some(ModelFailure::InvalidResponse);
                e.without_url()
            })?;
            if self.autodl {
                let limit = Self::CONTEXT
                    .min(count.max_model_len)
                    .saturating_sub(Self::AUTODL_OUTPUT);
                if count.count == 0 || limit == 0 {
                    state.model_failure = Some(ModelFailure::InvalidResponse);
                    bail!("Qwen4 分词服务返回的输入长度或上下文窗口无效");
                }
                if count.count <= limit {
                    return Ok(());
                }
                // Keep questions, tool calls and receipts intact when retrying.
                if !retried {
                    let mut removed = false;
                    for msg in body["messages"].as_array_mut().expect("chat messages") {
                        if msg["role"] == "assistant" && msg["tool_calls"].is_array() {
                            if let Some(obj) = msg.as_object_mut() {
                                removed |= obj.remove("reasoning").is_some();
                            }
                        }
                    }
                    if removed {
                        retried = true;
                        continue;
                    }
                }
                state.model_failure = Some(ModelFailure::ContextLength);
                bail!("Qwen4 输入共 {} 个 token，超过上限 {limit}（最多 480K，已为思考和正文预留 32K）。请缩短问题、减少材料或新建会话。", count.count);
            }
            let room = Self::CONTEXT
                .min(count.max_model_len)
                .saturating_sub(count.count);
            if room == 0 {
                state.model_failure = Some(ModelFailure::ContextLength);
                bail!("Qwen4 输入已占满上下文");
            }
            body["max_tokens"] =
                json!(room.min(body["max_tokens"].as_u64().unwrap_or(Self::OUTPUT)));
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cloned_sessions_share_two_local_slots() {
        let local = LocalQwen4::new("http://127.0.0.1:8008/v1").unwrap();
        let other = local.clone();
        let first = local.slots.acquire().await.unwrap();
        let _second = other.slots.acquire().await.unwrap();
        assert!(local.slots.try_acquire().is_err());
        drop(first);
        assert!(other.slots.try_acquire().is_ok());
    }
}
