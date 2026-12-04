//! Criterion-first publication surface and exact task/card approval bindings.

use super::*;
use atomic_canonical::CanonicalNode;

fn card_summary(result: &Value) -> Value {
    if result.get("metric").is_some() {
        let mut summary = json!({"metric":result["metric"],"subject":result["subject"],"current_value":result["current_value"],"location":result["after_location"]});
        if result.get("delta").is_some() {
            summary["before_value"] = result["before_value"].clone();
            summary["delta"] = result["delta"].clone();
        }
        summary
    } else {
        json!({"audit":result["audit"],"observations":result["observations"].as_array().into_iter().flatten().map(|item| json!({"id":item["id"],"summary":item["finding"]["summary"],"locations":item["finding"]["locations"],"comparison":item["comparison"]})).collect::<Vec<_>>()})
    }
}

impl ReviewSubject {
    pub(super) fn source_markdown(&self, uid: &str) -> Result<String, RepositoryError> {
        let plan = self
            .criterion_review
            .as_ref()
            .ok_or_else(|| refused("criterion evidence missing"))?;
        if self.work.len() != 1 || plan.criteria.is_empty() {
            return Err(refused(
                "source review requires one intent with original acceptance criteria",
            ));
        }
        let mut body = format!("## Review {}\n\nJudge each original acceptance criterion below. Audit/metric observations, blast-radius analysis and structural KG in report {} support these judgments; they are not separate checklists. Missing analysis is a limitation, never a passing verdict.\n\n", self.work[0].key, self.report_hash);
        for card in &plan.cards {
            let criterion = &card.result["criterion"];
            body.push_str(&format!(
                ":::task{{#{uid}-task-card-{} status=open criteria={}}}\n{}\n\nPinned criterion evidence:\n```json\n{}\n```\n{}\n:::\n\n",
                card.id, card.assessment.criterion, criterion["text"].as_str().unwrap_or_default(),
                serde_json::to_string(&card.result).map_err(refused)?, card.assessment.directive(),
            ));
        }
        for finding in self.priority_findings() {
            body.push_str(&format!(
                "Additional explicit acceptance required: F{} [{}] {}.\n\n",
                finding["number"],
                finding["finding"]["severity"].as_str().unwrap_or("unknown"),
                finding["finding"]["summary"].as_str().unwrap_or_default()
            ));
        }
        Ok(REVIEW_TEMPLATE
            .replace("{{subject}}", &self.urn()?)
            .replace("{{report_hash}}", &self.report_hash)
            .replace("{{view}}", &self.scope.view)
            .replace("{{state}}", &self.scope.view_state)
            .replace(
                "{{reviews}}",
                &format!("::ref{{to={} edge=reviews}}\n", self.work[0].intent),
            )
            .replace("{{checklist}}", &body))
    }

    pub(in crate::repository) fn validate_card_approval(
        &self,
        approval: &Value,
    ) -> Result<(), RepositoryError> {
        if approval["schema"] != "atomic.review-approval.v2" {
            return Ok(());
        }
        let plan = self
            .criterion_review
            .as_ref()
            .ok_or_else(|| refused("criterion approval has no retained worklist"))?;
        let complete = self
            .work
            .iter()
            .all(|work| plan.completely_covers(&work.intent));
        let bindings = approval["criterionReviews"]
            .as_array()
            .ok_or_else(|| refused("criterion approval bindings missing"))?;
        if approval["coverageComplete"] != complete || bindings.len() != plan.cards.len() {
            return Err(refused(
                "approval coverage differs from its retained criterion evidence",
            ));
        }
        for card in &plan.cards {
            let matches: Vec<_> = bindings
                .iter()
                .filter(|binding| {
                    binding["task"]
                        .as_str()
                        .is_some_and(|task| task.ends_with(&format!("-task-card-{}", card.id)))
                })
                .collect();
            if matches.len() != 1 {
                return Err(refused("approval has missing or duplicate card tasks"));
            }
            let binding = matches[0];
            if binding["intent"] != card.assessment.intent
                || binding["criterion"] != card.assessment.criterion
                || binding["card"] != card.assessment.card
                || binding["resultHash"] != card.assessment.result_hash
                || binding["result"] != card.result
                || binding["outcome"] != "met"
                || !["rationale", "evidence"]
                    .iter()
                    .all(|key| binding[*key].as_str().is_some_and(|s| !s.trim().is_empty()))
            {
                return Err(refused(
                    "approval does not bind the retained original criterion/card result",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn card_markdown(&self, uid: &str) -> Result<String, RepositoryError> {
        let plan = self
            .criterion_review
            .as_ref()
            .ok_or_else(|| refused("criterion worklist missing"))?;
        let reviews = self
            .work
            .iter()
            .map(|work| format!("::ref{{to={} edge=reviews}}\n", work.intent))
            .collect::<String>();
        let mut body = String::from("## Evidence-backed criterion review\n\nOnly constructible, evidence-linked results appear below. Full values, source pins and evidence remain in the retained subject. Execution is not a verdict; human approval remains separate.\n\n");
        for card in &plan.cards {
            body.push_str(&format!(
                ":::task{{#{uid}-task-card-{} status=open criteria={}}}\nReview the original criterion against this pinned {} card.\n```json\n{}\n```\n{}\n:::\n\n",
                card.id, card.assessment.criterion, if card.result.get("metric").is_some() {"metric"} else {"audit"},
                serde_json::to_string(&json!({"criterion":plan.criteria.iter().find(|criterion| criterion.criterion == card.assessment.criterion).map(|criterion| &criterion.text),"path":card.path,"result":card_summary(&card.result),"criterion_evidence":card.relevance})).map_err(refused)?,
                card.assessment.directive(),
            ));
        }
        if !plan.cards.is_empty() {
            for finding in self.priority_findings() {
                let number = finding["number"]
                    .as_u64()
                    .ok_or_else(|| refused("finding number missing"))?;
                body.push_str(&format!(
                    ":::acceptance-criterion{{#{uid}-ac-finding-{number} status=unmet}}\nObtain additional explicit human acceptance of F{number} [{}] in report {} with its finding-specific rationale.\n:::\n\n:::task{{#{uid}-task-finding-{number} status=open criteria={uid}-ac-finding-{number}}}\nRetain human acceptance of F{number}; do not erase or downgrade the finding.\n:::\n\n", finding["finding"]["severity"].as_str().unwrap_or("unknown"), self.report_hash
                ));
            }
            body.push_str(&format!(
                ":::acceptance-criterion{{#{uid}-ac-approval status=unmet}}\nObtain explicit identity-signed approval of the exact criterion/task/card judgments in report {}. Uncovered criteria are not approved.\n:::\n\n:::task{{#{uid}-task-approval status=open criteria={uid}-ac-approval}}\nA human approves this exact review using atomic review publish <intent:id> --approve.\n:::\n\n", self.report_hash
            ));
        }
        if !plan.diagnostics.is_empty() {
            body.push_str("## Coverage diagnostics — not review tasks\n\nUnavailable, inapplicable and unlinked observations are omitted from this checklist. Full reasons remain in the retained subject's criterion_review.diagnostics; none count as passing evidence.\n\n```json\n");
            let uncovered: Vec<_> = plan
                .criteria
                .iter()
                .filter(|criterion| {
                    !plan
                        .cards
                        .iter()
                        .any(|card| card.assessment.criterion == criterion.criterion)
                })
                .map(|criterion| &criterion.criterion)
                .collect();
            body.push_str(&serde_json::to_string_pretty(&json!({"omitted_observations_and_criteria":plan.diagnostics.len(),"unassessed_criteria":uncovered})).map_err(refused)?);
            body.push_str("\n```\n");
        }
        Ok(REVIEW_TEMPLATE
            .replace("{{subject}}", &self.urn()?)
            .replace("{{report_hash}}", &self.report_hash)
            .replace("{{view}}", &self.scope.view)
            .replace("{{state}}", &self.scope.view_state)
            .replace("{{reviews}}", &reviews)
            .replace("{{checklist}}", &body))
    }

    pub(super) fn card_approvals(
        &self,
        node: &CanonicalNode,
        did: &str,
    ) -> Result<Vec<Value>, RepositoryError> {
        let Some(plan) = &self.criterion_review else {
            return Ok(Vec::new());
        };
        if plan.cards.is_empty() {
            return Err(refused(
                "no constructible evidence-linked cards were reviewed",
            ));
        }
        let mut approvals = Vec::new();
        for card in &plan.cards {
            let expected_suffix = format!("-task-card-{}", card.id);
            let task = node
                .has_task
                .iter()
                .find(|task| task.id.ends_with(&expected_suffix))
                .ok_or_else(|| refused("required criterion/card review task missing"))?;
            let judgment = task
                .review_card
                .as_ref()
                .ok_or_else(|| refused("review task has no typed card judgment"))?;
            if judgment.definition() != card.assessment.definition()
                || task.satisfies.as_slice() != std::slice::from_ref(&card.assessment.criterion)
                || atomic_canonical::review_work::digest(&card.result) != judgment.result_hash
            {
                return Err(refused(
                    "review task does not match the pinned source criterion/card result",
                ));
            }
            if judgment.approved_by.is_some() {
                return Err(refused("draft contains a prefilled human card approval"));
            }
            if task.task_status != "done"
                || judgment.outcome != CardOutcome::Met
                || !judgment.has_judgment_evidence()
            {
                return Err(refused(format!(
                    "incomplete card review for {}: requires a completed, evidenced met judgment",
                    judgment.criterion
                )));
            }
            approvals.push(json!({"task":task.id,"intent":judgment.intent,"criterion":judgment.criterion,"card":judgment.card,"resultHash":judgment.result_hash,"result":card.result,"outcome":"met","rationale":judgment.rationale,"evidence":judgment.evidence,"approvedBy":did}));
        }
        if node
            .has_task
            .iter()
            .filter(|task| task.review_card.is_some())
            .count()
            != approvals.len()
        {
            return Err(refused(
                "review contains an extra or duplicate criterion/card judgment",
            ));
        }
        Ok(approvals)
    }
}
