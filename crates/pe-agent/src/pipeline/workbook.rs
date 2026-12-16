use super::*;
use crate::llm::{REPAIR_LOOKUPS, WORKBOOK_REVISIONS};

use pe_core::CellRange;

const MAX_TOOL_CALLS: usize = 12;
// Spend at most the previous three full ranges, including when sparse
// citations span several workbooks. Limit simultaneous small lookups too.
const GAP_READS: usize = 9;
const GAP_TOTAL: u64 = 360;
const GAP_CELLS: u64 = 120;

// A truncated receipt is not proof. Re-read adjacent missing cells together
// without widening the scope to uncited cells or raising the read limit.
fn gap_ranges(missing: impl Iterator<Item = CellRange>) -> Vec<CellRange> {
    let mut reads: Vec<CellRange> = vec![];
    for next in missing {
        let size = u64::from(next.end.row - next.start.row + 1)
            * u64::from(next.end.col - next.start.col + 1);
        if size > GAP_CELLS || reads.contains(&next) {
            continue;
        }
        if let Some(prev) = reads.iter_mut().find(|prev| {
            prev.sheet == next.sheet
                && ((prev.start.col == prev.end.col
                    && prev.end.col == next.start.col
                    && next.start.col == next.end.col
                    && next.start.row == prev.end.row + 1
                    && u64::from(next.end.row - prev.start.row) < GAP_CELLS)
                    || (prev.start.row == prev.end.row
                        && prev.end.row == next.start.row
                        && next.start.row == next.end.row
                        && next.start.col == prev.end.col + 1
                        && u64::from(next.end.col - prev.start.col) < GAP_CELLS))
        }) {
            prev.end = next.end;
        } else if reads.len() < GAP_READS {
            reads.push(next);
        }
    }
    reads
}

fn repair_tool(name: &str) -> bool {
    matches!(
        name,
        // The actual tools are also intersected with this turn's schemas.
        // Re-reading a referenced PDF or re-running a read-only what-if must
        // not abort an otherwise repairable mixed-material workbook turn.
        "workbook_query"
            | "workbook_trace"
            | "calc"
            | "unit_convert"
            | "scenario_calc"
            | "pdf_read"
            | "text_read"
            | "model_whatif"
    )
}

impl Turn {
    pub(super) fn gap_reads(&self, report: &VerifyReport) -> Vec<crate::llm::Call> {
        let books = self
            .scope
            .assets
            .values()
            .filter(|a| matches!(a.kind.as_str(), "xlsx" | "xlsm"))
            .collect::<Vec<_>>();
        let mut missing = report.missing_cells.clone();
        // An overview may itself be incomplete. Only a single bound book
        // allows a fallback to the literal address of a missing sheet.
        if let [book] = books.as_slice() {
            for issue in report
                .blocking_issues
                .iter()
                .filter(|f| f.code == Code::UnknownCell)
                .take(128)
            {
                let Some((sheet, coords)) = issue.claim.rsplit_once('!') else {
                    continue;
                };
                let loc = format!("{sheet}!{}", coords.replace(['：', '–', '—'], ":"));
                if let Ok(range) = loc.parse::<CellRange>() {
                    missing.push((book.name.clone(), range));
                }
            }
        }
        let already_read = |file: &str, range: &CellRange| {
            self.req.evidence.iter().any(|r| {
                r.name == "workbook_query"
                    && r.args["file"] == file
                    && r.args["mode"] == "range"
                    && r.args["address"]
                        .as_str()
                        .and_then(|v| v.parse::<CellRange>().ok())
                        .as_ref()
                        == Some(range)
            })
        };
        let mut reads = Vec::new();
        let mut remaining = GAP_TOTAL;
        for book in books {
            let mut ranges = missing
                .iter()
                .filter(|(file, r)| {
                    file == &book.name && book.may_have_sheet(&r.sheet) && !already_read(file, r)
                })
                .map(|(_, r)| r.clone())
                .collect::<Vec<_>>();
            ranges.sort_by(|a, b| {
                (&a.sheet, a.start.row, a.start.col, a.end.row, a.end.col).cmp(&(
                    &b.sheet,
                    b.start.row,
                    b.start.col,
                    b.end.row,
                    b.end.col,
                ))
            });
            ranges.dedup();
            for r in gap_ranges(ranges.into_iter()) {
                let count =
                    u64::from(r.end.row - r.start.row + 1) * u64::from(r.end.col - r.start.col + 1);
                if count > remaining || already_read(&book.name, &r) {
                    continue;
                }
                remaining -= count;
                let address = if r.start == r.end {
                    format!("{}!{}", pe_core::format_sheet(&r.sheet), r.start)
                } else {
                    r.to_string()
                };
                reads.push(research::call(
                    "workbook_query",
                    json!({"file":book.name,"mode":"range","address":address}),
                ));
                if reads.len() == GAP_READS || remaining == 0 {
                    return reads;
                }
            }
        }
        reads
    }

    pub(super) async fn read_missing_cells(
        &mut self,
        reads: Vec<crate::llm::Call>,
    ) -> Result<bool> {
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
        } else if self.out.audit.len() > 1 && !issues.is_empty() {
            // An independently rejected revision also needs the existing
            // evidence-only retry, even when the local validator passed it.
            packet["discarded_findings"] = std::mem::replace(&mut packet["issues"], json!([]));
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
                    && reply.calls.values().all(|c| tools
                        .iter()
                        .any(|t| t["function"]["name"] == c.function.name)),
                "修订包含超出范围的工具请求"
            );
            if reply.calls.len() > remaining {
                // Reject the whole batch. Use the existing final-only attempt
                // with the evidence already gathered, as on exact exhaustion.
                remaining = 0;
                continue;
            }
            remaining -= reply.calls.len();
            messages.push(reply.history(&self.rt.config));
            let receipts = self.execute(reply.calls.into_values().collect()).await?;
            for r in receipts {
                messages.push(json!({"role":"tool","tool_call_id":r.id,"content":serde_json::to_string(&r.result)?}));
                self.req.evidence.push(r);
            }
        }
        bail!("修订查询已达上限")
    }

    // A local checker can identify a particular equation or cell citation.
    // Drop entire affected rows, never edit individual numbers in place.
    // This is still a draft and must pass both checks, including whether
    // the remaining prose depends on a removed calculation.
    fn omit_disputed_lines(
        &mut self,
        text: &str,
        check: &VerifyReport,
    ) -> Result<(String, VerifyReport)> {
        let issues = &check.blocking_issues;
        ensure!(
            issues.iter().all(|f| matches!(
                f.code,
                Code::ArithmeticMismatch
                    | Code::EvidenceMismatch
                    | Code::UnknownCell
                    | Code::ColumnMismatch
                    | Code::MagnitudeMismatch
            ) && !f.claim.trim().is_empty()),
            "存在无法安全分离的核验问题"
        );
        let mut kept = Vec::new();
        let mut removed = 0;
        for line in text.lines() {
            let doc = pe_verify::markdown::parse(line);
            if issues
                .iter()
                .any(|f| doc.blocks.iter().any(|b| b.text.contains(f.claim.trim())))
            {
                ensure!(
                    !line.trim_start().starts_with('#'),
                    "无法单独移除标题中的问题"
                );
                removed += 1;
            } else {
                kept.push(line);
            }
        }
        ensure!(removed > 0, "未能准确定位问题行");
        let mut body = kept.join("\n");
        ensure!(
            body.chars().any(|c| c.is_ascii_digit()) && body.len() >= text.len() / 2,
            "剩余内容不足以回答原问题"
        );
        body.push_str("\n\n部分数值或公式未能核实，已省略相关内容。");
        let verified = self.check_text(&body);
        ensure!(
            verified.blocking_issues.is_empty()
                && (verified
                    .content_anchors
                    .iter()
                    .any(|a| a.starts_with("cell:"))
                    || !verified.verified_facts.is_empty()),
            "剩余内容缺少可核实的依据"
        );
        Ok((body, verified))
    }

    pub(super) async fn repair_workbook(
        &mut self,
        mut verdict: AuditVerdict,
    ) -> Result<AuditVerdict> {
        let mut discarded = Vec::new();
        let mut previous = self.out.verification.draft_sha256.clone();
        for round in 1..=WORKBOOK_REVISIONS {
            let issues = match &verdict {
                AuditVerdict::Rejected(items) => items.as_slice(),
                AuditVerdict::Approved => &[],
                AuditVerdict::Unavailable if !self.out.verification.blocking_issues.is_empty() => {
                    &[]
                }
                AuditVerdict::Unavailable => bail!("独立审校未完成。{}", self.out.reason),
            };
            let before = self.req.evidence.len();
            let candidate = self.workbook_candidate(issues, &discarded).await;
            if self.req.evidence.len() != before {
                self.refresh_verification();
            }
            let mut text = crate::official::cite_copies(&self.req, candidate?);
            let mut checked = self.check_revised_sources(&text).await?;
            if self.read_missing_cells(self.gap_reads(&checked)).await? {
                self.refresh_verification();
                checked = self.check_text(&text);
            }
            let added_proof = self.req.evidence[before..].iter().any(|r| {
                r.ok && !r.partial
                    && !self.req.evidence[..before].iter().any(|old| {
                        old.ok && old.name == r.name && old.args == r.args && old.result == r.result
                    })
            });
            if !checked.blocking_issues.is_empty() {
                // Keep the last reviewed text as the base. Pass concrete new
                // objections to the next attempt without adopting a bad draft.
                self.out
                    .discarded_workbook_revisions
                    .push((&checked).into());
                if round < WORKBOOK_REVISIONS && checked.draft_sha256 != previous {
                    previous = checked.draft_sha256;
                    discarded = checked.blocking_issues;
                    continue;
                }
                (text, checked) = self.omit_disputed_lines(&text, &checked)?;
            }
            ensure!(
                (checked.draft_sha256 != previous && text != self.out.text) || added_proof,
                "修订未提供新的正文或依据"
            );
            previous.clone_from(&checked.draft_sha256);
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
        // Keep the actual source locations so the UI can show an independently
        // constructed excerpt even after the disputed analysis is discarded.
        let mut withheld = crate::WithheldWorkbook::from(&self.out.verification);
        withheld.cell_anchors = self
            .out
            .verification
            .content_anchors
            .iter()
            .filter(|a| a.starts_with("cell:"))
            .take(128)
            .cloned()
            .collect();
        self.prepared.take();
        if self.out.reviewed_sha256.as_ref() == Some(&withheld.draft_sha256)
            && matches!(self.out.audit.last(), Some(AuditVerdict::Rejected(_)))
        {
            if let Some((_, body)) = self
                .confirmed_paragraph
                .take()
                .filter(|(reads, _)| *reads == self.req.evidence.len())
            {
                // A paragraph must still stand up without surrounding headers,
                // omitted qualifiers or evidence belonging to a different draft.
                let checked = self.check_text(&body);
                if checked.blocking_issues.is_empty()
                    && checked.warnings.is_empty()
                    && checked
                        .content_anchors
                        .iter()
                        .any(|a| a.starts_with("cell:"))
                    && checked.draft_sha256 != withheld.draft_sha256
                {
                    withheld.confirmed_sha256 = Some(checked.draft_sha256.clone());
                    self.accept_text(body, checked);
                }
            }
        }
        if withheld.confirmed_sha256.is_none() {
            self.set_text(crate::delivery::WORKBOOK_HOLD.into());
        }
        self.out.withheld_workbook = Some(withheld);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gap_reads_cover_only_cited_cells_within_both_limits() {
        let plan = |items: &[&str]| {
            gap_ranges(items.iter().map(|s| s.parse().unwrap()))
                .iter()
                .map(|r| r.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            plan(&["X!C1", "Y!C2", "X!C2", "X!C3", "Y!D2", "X!C5", "Z!A1"]),
            ["X!C1:C3", "Y!C2:D2", "X!C5:C5", "Z!A1:A1"]
        );
        assert_eq!(
            plan(&[
                "X!A1", "X!A3", "X!A5", "X!A7", "X!A9", "X!A11", "X!A13", "X!A15", "X!A17", "X!A19"
            ])
            .len(),
            GAP_READS
        );
        assert_eq!(
            plan(&["X!A1:B61", "X!A1:A119", "X!A120", "X!A121"]),
            ["X!A1:A120", "X!A121:A121"]
        );
    }
}
