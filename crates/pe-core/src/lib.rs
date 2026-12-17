//! Stable evidence identifiers, workbook addresses and financial dimensions.
mod address;
mod finance;
mod origin;
pub use origin::*;
pub mod scenario;
pub use address::*;
pub use finance::*;
pub use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

macro_rules! id_type {
    ($($name:ident),+)=>{$(
        #[derive(Clone, Debug, Eq, PartialEq, Hash, Ord, PartialOrd, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub String);
        impl From<&str> for $name { fn from(value:&str)->Self {Self(value.to_owned())} }
        impl std::fmt::Display for $name {fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {f.write_str(&self.0)}}
    )+}
}
id_type!(ProjectId, MaterialId, SessionId, TurnId);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceKind {
    WorkbookCell,
    CalcReceipt,
    PdfPage,
    PdfTableCell,
    WebDocument,
    MarketQuote,
    SearchLead,
}
impl SourceKind {
    pub fn is_authoritative_fact(self) -> bool {
        matches!(self, Self::WorkbookCell | Self::PdfTableCell)
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTiming {
    pub total_ms: u64,
    pub first_token_ms: Option<u64>,
    pub tool_ms: u64,
    pub l0_verify_ms: u64,
    pub audit_ms: u64,
    #[serde(default)]
    pub audit_format_ms: u64,
    #[serde(default)]
    pub repair_ms: u64,
    #[serde(default)]
    pub compression_ms: u64,
    #[serde(default)]
    pub primary_ms: u64,
    #[serde(default)]
    pub intent_ms: u64,
    /// Logical rounds exclude transport retries and tool follow-ups within a revision.
    #[serde(default)]
    pub audit_rounds: u32,
    #[serde(default)]
    pub revision_rounds: u32,
    #[serde(default)]
    pub audit_format_calls: u32,
    pub primary_calls: u32,
    pub tool_calls: u32,
    #[serde(default)]
    pub index_lookups: u32,
    #[serde(default)]
    pub index_hits: u32,
    pub intent_calls: u32,
    pub l0_verify_calls: u32,
    pub audit_calls: u32,
    #[serde(default)]
    pub compression_calls: u32,
    pub repair_calls: u32,
    /// Retries are already included in each stage request count.
    #[serde(default)]
    pub transport_retries: u32,
    pub reconcile_calls: u32,
    #[serde(default)]
    pub reconcile_ms: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub stage_tokens: StageTokens,
    /// Per physical model request. No generated text or reasoning is persisted here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub generations: Vec<GenerationUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GenerationUsage {
    pub phase: String,
    pub max_tokens: u64,
    pub finish_reason: Option<String>,
    pub received_done: bool,
    pub output_tokens: Option<u64>,
    /// Reported by the provider when available, never inferred from length.
    pub reasoning_tokens: Option<u64>,
    pub reasoning_chars: usize,
    pub content_chars: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenCount {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageTokens {
    pub primary: TokenCount,
    pub intent: TokenCount,
    pub tool: TokenCount,
    pub l0_verify: TokenCount,
    pub audit: TokenCount,
    #[serde(default)]
    pub audit_format: TokenCount,
    pub repair: TokenCount,
    #[serde(default)]
    pub compression: TokenCount,
    pub reconcile: TokenCount,
}
