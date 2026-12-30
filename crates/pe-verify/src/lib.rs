//! Deterministic evidence, accounting and publication checks. Drafts are immutable inputs.
pub mod accounting;
pub mod arithmetic;
pub mod evidence;
pub mod markdown;
pub mod publish;
mod scenario_check;
mod segment;
pub use scenario_check::{bind_comparison, comparison_base, explicit_portfolio};
pub use segment::{
    aligned_page, segment_continuation, segment_header_at_end, segment_margins, SegmentMargin,
};
mod valuation;
pub use publish::publish_report;
pub use review_packet::{AuditPacket, AuditVerdict};
pub use valuation::{explicit_capacity, explicit_margin};
mod adjacent_ids;
pub fn has_adjacent_ids(req: &VerifyRequest) -> bool {
    !adjacent_ids::index(req).is_empty()
}
mod numbers;
pub mod review_packet;
pub mod views;

use pe_core::{Decimal, Period, Unit};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

mod patterns;
pub use patterns::initialize;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Receipt {
    pub id: String,
    pub name: String,
    pub ok: bool,
    pub partial: bool,
    pub args: Value,
    pub result: Value,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Material {
    pub version: u32,
    pub sha256: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    #[default]
    Auto,
    Lookup,
    Calculation,
    Open,
    Report,
}

/// What the reader actually saw, with its caveats. This data is only
/// serialized into conversation and review packets, never into the ledger.
#[derive(Debug, Clone, Serialize)]
pub struct UnverifiedAnswer {
    pub turn: usize,
    pub question: String,
    pub answer: String,
    pub status: String,
    pub doubts: Vec<String>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifyRequest {
    pub question: String,
    pub prior_questions: Vec<String>,
    pub prior_answers: Vec<String>,
    /// Original one-based turn numbers when the conversation window has gaps.
    #[serde(skip)]
    pub prior_turn_numbers: Vec<usize>,
    #[serde(skip)]
    pub prior_unverified: Vec<UnverifiedAnswer>,
    /// An explicit retrieval outside of the automatic dialogue window.
    /// These excerpts cannot be promoted to evidence or calculation inputs.
    #[serde(skip)]
    pub recalled_dialogue: Vec<Value>,
    /// Prior judgments and source locators are context only, never evidence.
    #[serde(skip)]
    pub prior_views: Vec<views::Thread>,
    #[serde(skip)]
    pub prior_anchors: std::collections::BTreeSet<String>,
    /// Positions in prior_questions eligible for the user-only premise index.
    #[serde(skip)]
    pub prior_input_turns: Vec<usize>,
    pub draft: String,
    pub limit: Option<usize>,
    pub task: Task,
    pub report: bool,
    pub scenario: bool,
    pub materials: BTreeMap<String, Material>,
    pub evidence: Vec<Receipt>,
    pub previous_evidence: Vec<Receipt>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Severity {
    Blocking,
    Warning,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Code {
    DeliveryFormat,
    UnboundQualifier,
    EmptyDraft,
    InternalMetaLeak,
    AccountingError,
    ArithmeticMismatch,
    UnsupportedValue,
    DividendScaleMismatch,
    MagnitudeMismatch,
    UnreadPage,
    UnreadLine,
    MissingPrimarySource,
    UnknownCell,
    UnverifiedUrl,
    StaleVersion,
    EvidenceMismatch,
    AdjacentIdMismatch,
    InventedPremiseOrUnit,
    InventoryDenominator,
    TaxCashTiming,
    ContractLiabilityDirection,
    ReceivableStockFlow,
    BookingsRecognition,
    ColumnMismatch,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub code: Code,
    pub claim: String,
    pub correction: String,
}
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum FactKind {
    /// Complete physical table cell.
    RootFact,
    /// A quote, scalar or other source lead, not a typed financial disclosure.
    SourceAnchor,
    UserInput,
    VerifiedDerivedFact,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Passage {
    /// Zero-based character position within the physical page, web body
    /// or individual text line identified by Fact.locator.
    pub offset: usize,
    pub raw_text: String,
    pub context: String,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fact {
    pub kind: FactKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub passage: Option<Passage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<pe_core::CellOrigin>,
    #[serde(default)]
    pub currency: pe_core::Currency,
    #[serde(default)]
    pub basis_type: pe_core::BasisType,
    pub hypothetical: bool,
    pub version: Option<u32>,
    pub sha256: String,
    pub id: String,
    pub value: Decimal,
    pub unit: Unit,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_label: Option<char>,
    pub entity: String,
    pub metric: String,
    pub period: Option<Period>,
    pub file: String,
    pub locator: String,
    pub column: String,
    /// Empty only for a root; derived nodes point to earlier, trusted nodes.
    pub parents: Vec<String>,
}
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct VerifyReport {
    pub blocking_issues: Vec<Finding>,
    pub warnings: Vec<Finding>,
    pub verified_facts: Vec<Fact>,
    /// Located quotations do not certify a financial metric, period or issuer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub matched_anchors: Vec<Fact>,
    pub visible_chars: usize,
    pub over_limit_by: usize,
    pub can_skip_llm_audit: bool,
    /// Retained for archived verifier reports only. Never sent to a model.
    #[serde(default)]
    pub domain_rules: Vec<String>,
    pub content_anchors: std::collections::BTreeSet<String>,
    /// Unambiguous reread addresses, never evidence in their own right.
    #[serde(skip)]
    pub missing_cells: Vec<(String, pe_core::CellRange)>,
    /// Only unambiguously bound local pages are eligible for a follow-up read.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub missing_pages: std::collections::BTreeSet<(String, u64)>,
    /// Bound text file, start line, line count.
    #[serde(default, skip_serializing_if = "std::collections::BTreeSet::is_empty")]
    pub missing_lines: std::collections::BTreeSet<(String, u64, u64)>,
    pub draft_sha256: String,
}
impl VerifyReport {
    pub(crate) fn issue(
        &mut self,
        severity: Severity,
        code: Code,
        claim: &str,
        correction: impl Into<String>,
    ) {
        let list = match severity {
            Severity::Blocking => &mut self.blocking_issues,
            Severity::Warning => &mut self.warnings,
        };
        let finding = Finding {
            severity,
            code,
            claim: claim.to_owned(),
            correction: correction.into(),
        };
        if !list.contains(&finding) {
            list.push(finding)
        }
    }
    pub(crate) fn block(&mut self, code: Code, claim: &str, correction: impl Into<String>) {
        self.issue(Severity::Blocking, code, claim, correction);
    }
}
/// Reuse the evidence index across local repair and compression. The caller can change only the draft and its delivery constraints.
pub struct PreparedVerification {
    template: VerifyRequest,
    ledger: evidence::Ledger,
}
impl PreparedVerification {
    pub fn new(r: &VerifyRequest) -> Self {
        Self {
            template: VerifyRequest {
                question: r.question.clone(),
                prior_questions: r.prior_questions.clone(),
                prior_unverified: r.prior_unverified.clone(),
                recalled_dialogue: r.recalled_dialogue.clone(),
                materials: r.materials.clone(),
                scenario: r.scenario,
                task: r.task,
                ..Default::default()
            },
            ledger: evidence::Ledger::new(r),
        }
    }
    pub fn verify(&self, draft: &str, limit: Option<usize>, report: bool) -> VerifyReport {
        let req = VerifyRequest {
            draft: draft.to_owned(),
            limit,
            report,
            ..self.template.clone()
        };
        evaluate(&req, self.ledger.clone())
    }
}
pub fn verify_draft(req: &VerifyRequest) -> VerifyReport {
    evaluate(req, evidence::Ledger::new(req))
}
/// A transport success may still contain only whitespace, progress text,
/// punctuation or the internal reviewer object. Never promote such content.
pub fn readable_body(text: &str) -> bool {
    let core = text.trim_matches(|ch: char| !ch.is_alphanumeric());
    !core.is_empty()
        && !matches!(
            core,
            "生成中"
                | "正在生成"
                | "处理中"
                | "待补充"
                | "占位"
                | "暂无内容"
                | "null"
                | "undefined"
        )
        && !review_packet::looks_like_audit_json(text)
}
fn evaluate(req: &VerifyRequest, mut ledger: evidence::Ledger) -> VerifyReport {
    let doc = markdown::parse(&req.draft);
    let mut report = VerifyReport {
        draft_sha256: publish::hash(req.draft.as_bytes()),
        visible_chars: doc.visible_chars,
        over_limit_by: req.limit.map_or(0, |n| doc.visible_chars.saturating_sub(n)),
        ..Default::default()
    };
    if doc.visible_chars == 0 || !readable_body(&req.draft) {
        report.block(Code::EmptyDraft, "", "请提供完整正文");
    }
    report.content_anchors = markdown::anchors(&doc, &ledger.urls);
    let closed = review_packet::closed_task(req);
    if review_packet::looks_like_audit_json(&req.draft) {
        report.block(
            Code::InternalMetaLeak,
            "审稿对象",
            "请返回面向用户的完整研究正文。",
        );
    }
    let ids = adjacent_ids::index(req);
    adjacent_ids::check(&req.draft, &ids, &mut report);
    accounting::coverage_ranking(&doc, &mut report);
    segment::check(&doc, req, &ledger.segment_margins, &mut report);
    valuation::check(&doc, &req.question, &mut report);
    valuation::realized_returns(&doc, req, &mut report);
    if let Some(scenario) = &ledger.scenario_check {
        scenario.compare(&doc, &mut report);
    }
    let mut all_bound = true;
    for url in &doc.urls {
        if ledger.urls.contains(url) {
            continue;
        }
        if ledger.printed_urls.contains(url) && !req.report {
            report.content_anchors.insert(format!("printed-link:{url}"));
            report.issue(
                Severity::Warning,
                Code::UnverifiedUrl,
                url,
                "只核对了原件中列出的网址，未读取链接目标。只能用它指路。",
            );
        } else {
            report.block(
                Code::UnverifiedUrl,
                url,
                "尚未读到此链接的原文，不能据此作证。",
            );
        }
    }
    for block in &doc.blocks {
        let ctx = block.context();
        accounting::internal_meta(&block.text, &req.question, &mut report);
        accounting::uncertain_balance(&block.text, &mut report);
        arithmetic::comparisons(&block.text, &mut report);
        let pages = ledger.references(&ctx, block, &mut report);
        let covered = arithmetic::verify(&block.text, &ctx, &mut ledger, &mut report);
        all_bound &= ledger.claims(&block.text, &ctx, &covered, &pages, &mut report);
    }
    (report.matched_anchors, report.verified_facts) = ledger
        .used_facts()
        .into_iter()
        .partition(|f| f.kind == FactKind::SourceAnchor);
    report.can_skip_llm_audit = ids.is_empty()
        && closed
        && !req.report
        && all_bound
        && report.matched_anchors.is_empty()
        && report.verified_facts.iter().all(|f| !f.hypothetical)
        && report.blocking_issues.is_empty()
        && report.warnings.is_empty()
        && report.over_limit_by == 0
        && review_packet::lookup_only(req, &doc, &report.verified_facts);
    report
}

/// Test only exact visible amounts, including sign and unit, when deciding if
/// a compression introduces a new number. Never accept substrings inside larger
/// amounts, URLs, years or page references as evidence.
pub fn has_displayed_number(draft: &str, claim: &str) -> bool {
    let doc = markdown::parse(draft);
    doc.blocks
        .iter()
        .any(|b| numbers::scan(&b.text).any(|n| n.raw == claim && !numbers::metadata(&b.text, &n)))
}
