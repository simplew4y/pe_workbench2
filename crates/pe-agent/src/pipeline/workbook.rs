use super::*;
use crate::llm::{REPAIR_LOOKUPS, WORKBOOK_REVISIONS};

const MAX_TOOL_CALLS: usize = 12;

fn repair_tool(name: &str) -> bool {
    matches!(
        name,
        "workbook_query" | "workbook_trace" | "calc" | "unit_convert" | "scenario_calc"
    )
}

impl Turn {
    // Fill small gaps, including sparse ranges, using the ordinary scoped reader.
    // Never choose between two books based solely on an address in model prose.
    pub(super) async fn read_missing_cells(&mut self, findings: &[Finding]) -> Result<bool> {
        let mut books = self
            .scope
            .assets
            .values()
            .filter(|a| matches!(a.kind.as_str(), "xlsx" | "xlsm"));
        let Some(book) = books.next() else {
            return Ok(false);
        };
        if books.next().is_some() {
            return Ok(false);
        }
        let mut seen = std::collections::BTreeSet::new();
        let reads = findings
            .iter()
            .filter(|f| f.code == Code::UnknownCell && seen.insert(&f.claim))
            .filter_map(|f| {
                let range = f.claim.parse::<pe_core::CellRange>().ok()?;
                let size = u64::from(range.end.row - range.start.row + 1)
                    * u64::from(range.end.col - range.start.col + 1);
                let args = json!({"file":book.name,"mode":"range","address":f.claim});
                (size <= 120
                    && !self
                        .req
                        .evidence
                        .iter()
                        .any(|r| r.name == "workbook_query" && r.args == args))
                .then(|| research::call("workbook_query", args))
            })
            .take(3)
            .collect::<Vec<_>>();
        if reads.is_empty() {
            return Ok(false);
        }
        let receipts = self.execute(reads).await?;
        self.req.evidence.extend(receipts);
        Ok(true)
    }

    pub(super) fn refresh_verification(&mut self) {
        self.prepared.take();
        self.out.verification = self.check_text(&self.out.text.clone());
    }

    fn revision_messages(
        &self,
        issues: &[String],
        discarded: &[Finding],
        final_only: bool,
    ) -> Result<Vec<Value>> {
        let mut packet =
            serde_json::to_value(repair_packet(&self.req, None, &self.findings(), issues))?;
        if !discarded.is_empty() {
            packet["discarded_findings"] = json!(discarded);
        }
        let mut system = format!(
            "{}{}{}",
            prompts::REPAIR,
            prompts::WORKBOOK_REPAIR,
            prompts::budget(self.req.limit)
        );
        if final_only {
            system.push_str("查询已结束。仅据现有证据给出完整修订正文，不调用工具。");
        }
        Ok(vec![
            message("system", system),
            message("user", serde_json::to_string(&packet)?),
        ])
    }

    async fn workbook_candidate(
        &mut self,
        issues: &[String],
        discarded: &[Finding],
    ) -> Result<String> {
        let tools = self
            .scope
            .schemas
            .iter()
            .filter(|schema| schema["function"]["name"].as_str().is_some_and(repair_tool))
            .cloned()
            .collect::<Vec<_>>();
        let mut messages = self.revision_messages(issues, discarded, false)?;
        let mut remaining = MAX_TOOL_CALLS;
        for step in 0..=REPAIR_LOOKUPS {
            let final_only = step == REPAIR_LOOKUPS || remaining == 0;
            if final_only {
                // Start a fresh transcript with the updated ledger, without tool roles.
                messages = self.revision_messages(issues, discarded, true)?;
            }
            let reply = self
                .rt
                .request(
                    Request {
                        phase: Phase::Repair(step),
                        level: self.rt.config.primary_thinking,
                        messages: &messages,
                        tools: if final_only { &[] } else { &tools },
                    },
                    &mut self.stream,
                )
                .await?;
            if reply.calls.is_empty() {
                ensure!(
                    reply.has_answer() && !looks_like_audit_json(&reply.content),
                    "修订未取得完整正文"
                );
                return Ok(reply.content);
            }
            // A provider can return unadvertised calls. Validate the entire
            // batch before executing even its first member.
            ensure!(
                !final_only
                    && reply.calls.len() <= remaining
                    && reply.calls.values().all(|c| tools
                        .iter()
                        .any(|t| t["function"]["name"] == c.function.name)),
                "修订包含超出范围的工具请求"
            );
            remaining -= reply.calls.len();
            messages.push(reply.history(self.rt.config.wire_style()));
            let receipts = self.execute(reply.calls.into_values().collect()).await?;
            for r in receipts {
                messages.push(json!({"role":"tool","tool_call_id":r.id,"content":serde_json::to_string(&r.result)?}));
                self.req.evidence.push(r);
            }
        }
        bail!("修订查询已达上限")
    }

    pub(super) async fn repair_workbook(
        &mut self,
        mut verdict: AuditVerdict,
    ) -> Result<AuditVerdict> {
        let mut discarded = Vec::new();
        let mut previous = self.out.verification.draft_sha256.clone();
        for _ in 0..WORKBOOK_REVISIONS {
            let issues = match &verdict {
                AuditVerdict::Rejected(items) => items.as_slice(),
                AuditVerdict::Approved => &[],
                AuditVerdict::Unavailable => bail!("独立审校未完成。{}", self.out.reason),
            };
            let before = self.req.evidence.len();
            let candidate = self.workbook_candidate(issues, &discarded).await;
            if self.req.evidence.len() != before {
                self.refresh_verification();
            }
            let text = crate::official::cite_copies(&self.req, candidate?);
            let mut checked = self.check_text(&text);
            if self.read_missing_cells(&checked.blocking_issues).await? {
                self.refresh_verification();
                checked = self.check_text(&text);
            }
            let added_proof = self.req.evidence[before..].iter().any(|r| {
                r.ok && !r.partial
                    && !self.req.evidence[..before].iter().any(|old| {
                        old.ok && old.name == r.name && old.args == r.args && old.result == r.result
                    })
            });
            ensure!(
                (checked.draft_sha256 != previous && text != self.out.text) || added_proof,
                "修订未提供新的正文或依据"
            );
            previous.clone_from(&checked.draft_sha256);
            if !checked.blocking_issues.is_empty() {
                // Keep the last reviewed text as the base. Pass concrete new
                // objections to the next attempt without adopting a bad draft.
                discarded = checked.blocking_issues;
                continue;
            }
            if text != self.out.text {
                self.adopt_revision(text, checked)?;
            } else {
                self.out.views.clear();
                self.out.skipped_views = 0;
            }
            discarded.clear();
            verdict = self.review().await?;
            if !matches!(verdict, AuditVerdict::Rejected(_)) {
                break;
            }
        }
        ensure!(
            discarded.is_empty() && self.out.verification.blocking_issues.is_empty(),
            "修订后仍有未核实的表格引用或数值"
        );
        ensure!(
            verdict != AuditVerdict::Unavailable,
            "独立审校未完成。{}",
            self.out.reason
        );
        Ok(verdict)
    }

    pub(super) fn hold_unresolved_workbook(&mut self) {
        if !self.stream.workbook_chat
            || self.out.status != Status::Partial
            || (self.out.verification.blocking_issues.is_empty()
                && !self
                    .out
                    .audit
                    .iter()
                    .any(|v| matches!(v, AuditVerdict::Rejected(_)))
                && self.stream.timing.revision_rounds == 0)
        {
            return;
        }
        self.out.withheld_workbook = Some(crate::WithheldWorkbook {
            draft_sha256: self.out.verification.draft_sha256.clone(),
            blockers: self.out.verification.blocking_issues.clone(),
        });
        self.prepared.take();
        self.set_text(crate::delivery::WORKBOOK_HOLD.into());
    }
}
