//! Deterministic evidence, accounting and publication checks. Drafts are immutable inputs.
pub mod accounting;
pub mod arithmetic;
pub mod evidence;
pub mod markdown;
pub mod publish;
mod valuation;
pub use publish::publish_report;
pub use review_packet::{AuditPacket, AuditVerdict};
mod numbers;
pub mod review_packet;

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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct VerifyRequest {
    pub question: String,
    pub prior_questions: Vec<String>,
    pub prior_answers: Vec<String>,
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
    EmptyDraft,
    InternalMetaLeak,
    AccountingError,
    ArithmeticMismatch,
    UnsupportedValue,
    DividendScaleMismatch,
    MagnitudeMismatch,
    UnreadPage,
    UnknownCell,
    UnverifiedUrl,
    StaleVersion,
    EvidenceMismatch,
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
    RootFact,
    VerifiedDerivedFact,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Fact {
    pub kind: FactKind,
    pub hypothetical: bool,
    pub version: Option<u32>,
    pub sha256: String,
    pub id: String,
    pub value: Decimal,
    pub unit: Unit,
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
    pub visible_chars: usize,
    pub over_limit_by: usize,
    pub can_skip_llm_audit: bool,
    pub domain_rules: Vec<String>,
    pub content_anchors: std::collections::BTreeSet<String>,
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
fn evaluate(req: &VerifyRequest, mut ledger: evidence::Ledger) -> VerifyReport {
    let doc = markdown::parse(&req.draft);
    let mut report = VerifyReport {
        draft_sha256: publish::hash(req.draft.as_bytes()),
        visible_chars: doc.visible_chars,
        over_limit_by: req.limit.map_or(0, |n| doc.visible_chars.saturating_sub(n)),
        domain_rules: review_packet::domains(req),
        ..Default::default()
    };
    if doc.visible_chars == 0 {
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
    accounting::coverage_ranking(&doc, &mut report);
    accounting::review_balances(&doc, req, &mut report);
    valuation::check(&doc, &mut report);
    let mut all_bound = true;
    for url in &doc.urls {
        if !ledger.urls.contains(url) {
            report.block(
                Code::UnverifiedUrl,
                url,
                "需要成功读取该 URL 的正文或从已读原件取得准确链接",
            );
        }
    }
    for block in &doc.blocks {
        let ctx = block.context();
        accounting::internal_meta(&block.text, &req.question, &mut report);
        accounting::check(&block.text, &ctx, req, &mut report);
        ledger.references(&ctx, &block.text, &mut report);
        let covered = arithmetic::verify(&block.text, &ctx, &mut ledger, &mut report);
        all_bound &= ledger.claims(&block.text, &ctx, &covered, &mut report);
    }
    report.verified_facts = ledger.used_facts();
    report.can_skip_llm_audit = closed
        && !req.report
        && all_bound
        && !report.verified_facts.is_empty()
        && report.blocking_issues.is_empty()
        && report.warnings.is_empty()
        && report.over_limit_by == 0;
    report
}
