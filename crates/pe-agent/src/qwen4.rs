//! Settings for our local vLLM instance, independent of the cloud Qwen API.
use crate::{llm::TurnStream, AgentConfig, ApiStyle, ModelFailure};
use anyhow::{bail, ensure, Result};
use reqwest::{Client, Url};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio::sync::Semaphore;

#[derive(Clone)]
pub struct LocalQwen4 {
    base: Url,
    pub(crate) slots: Arc<Semaphore>,
}

impl LocalQwen4 {
    pub const MODEL: &'static str = "qwen4-35b-a3b-fp8";
    pub const CONTEXT: u64 = 524_288;
    pub const OUTPUT: u64 = 65_536;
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
            slots: Arc::new(Semaphore::new(Self::CONCURRENCY)),
        })
    }

    pub fn configure(&self, cfg: &mut AgentConfig) -> Result<()> {
        cfg.model = Self::MODEL.into();
        cfg.endpoint = self.base.join("/v1/chat/completions")?.into();
        cfg.api_style = ApiStyle::Qwen;
        cfg.api_key = None;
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
        if serde_json::to_vec(body)?.len() < 256 * 1024 {
            return Ok(());
        }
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
        let req = client
            .post(self.base.join("/tokenize")?)
            .timeout(Duration::from_secs(45))
            .json(&input);
        let count = tokio::select! {
            _ = state.cancel.cancelled() => bail!("轮次已取消"),
            result = async { req.send().await?.error_for_status()?.json::<Count>().await } => result,
        };
        let count = count.map_err(|e| {
            state.model_failure = Some(ModelFailure::InvalidResponse);
            e.without_url()
        })?;
        let room = Self::CONTEXT
            .min(count.max_model_len)
            .saturating_sub(count.count);
        if room == 0 {
            state.model_failure = Some(ModelFailure::ContextLength);
            bail!("Qwen4 输入已占满上下文");
        }
        body["max_tokens"] = json!(room.min(body["max_tokens"].as_u64().unwrap_or(Self::OUTPUT)));
        Ok(())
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
