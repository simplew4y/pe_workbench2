//! Stable evidence identifiers, workbook addresses and financial dimensions.
mod address;
mod finance;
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
    WebDocument,
    MarketQuote,
    SearchLead,
}
impl SourceKind {
    pub fn is_authoritative_fact(self) -> bool {
        self != Self::SearchLead
    }
}
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnTiming {
    pub total_ms: u64,
    pub first_token_ms: Option<u64>,
    pub tool_ms: u64,
    pub l0_verify_ms: u64,
    pub audit_ms: u64,
    pub primary_calls: u32,
    pub tool_calls: u32,
    pub intent_calls: u32,
    pub l0_verify_calls: u32,
    pub audit_calls: u32,
    #[serde(default)]
    pub compression_calls: u32,
    pub repair_calls: u32,
    pub reconcile_calls: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cached_input_tokens: u64,
    #[serde(default)]
    pub stage_tokens: StageTokens,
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
    pub repair: TokenCount,
    #[serde(default)]
    pub compression: TokenCount,
    pub reconcile: TokenCount,
}
