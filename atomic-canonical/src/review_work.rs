//! Actionable criterion evidence, distinct from the complete coverage inventory.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

use crate::review_finding::{Check, CheckStatus};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardOutcome {
    Pending,
    Met,
    Unmet,
}

/// Embedded on a review task. Old tasks omit this field byte-for-byte.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardAssessment {
    #[serde(rename = "reviewedIntent")]
    pub intent: String,
    #[serde(rename = "reviewedCriterion")]
    pub criterion: String,
    #[serde(rename = "cardReference")]
    pub card: String,
    #[serde(rename = "cardResultHash")]
    pub result_hash: String,
    #[serde(rename = "reviewOutcome")]
    pub outcome: CardOutcome,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rationale: Option<String>,
    #[serde(
        rename = "reviewEvidence",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub evidence: Option<String>,
    #[serde(
        rename = "approvedBy",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub approved_by: Option<String>,
}

impl CardAssessment {
    pub fn has_judgment_evidence(&self) -> bool {
        [&self.rationale, &self.evidence]
            .iter()
            .all(|text| text.as_ref().is_some_and(|text| !text.trim().is_empty()))
    }

    /// Definition identity excludes mutable inspection/approval state, not pins.
    pub fn definition(&self) -> (&str, &str, &str, &str) {
        (&self.intent, &self.criterion, &self.card, &self.result_hash)
    }

    pub fn directive(&self) -> String {
        let mut attrs = format!(
            "intent={} criterion={} card={} result={} outcome={}",
            self.intent,
            self.criterion,
            self.card,
            self.result_hash,
            match self.outcome {
                CardOutcome::Pending => "pending",
                CardOutcome::Met => "met",
                CardOutcome::Unmet => "unmet",
            }
        );
        for (name, text) in [
            ("rationale", &self.rationale),
            ("evidence", &self.evidence),
            ("approvedBy", &self.approved_by),
        ] {
            if let Some(text) = text {
                attrs.push_str(&format!(
                    " {name}={}",
                    serde_json::to_string(text).expect("string")
                ));
            }
        }
        format!("::review-card{{{attrs}}}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CriterionEvidence {
    pub intent: String,
    pub criterion: String,
    pub text: String,
    /// Explicit criterion evidence, never inferred from neighboring task files.
    pub anchors: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewCard {
    pub id: String,
    pub source: String,
    pub path: String,
    pub assessment: CardAssessment,
    pub result: Value,
    pub relevance: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Omission {
    pub reference: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewWorklist {
    pub schema: String,
    pub criteria: Vec<CriterionEvidence>,
    pub cards: Vec<ReviewCard>,
    pub diagnostics: Vec<Omission>,
}

pub fn digest(value: &impl Serialize) -> String {
    crate::hash::content_hash(&serde_json::to_value(value).expect("serializable review evidence"))
}

// Require whole evidence tokens. Do not match src/a.rs inside other/src/a.rs,
// or use arbitrary task-path overlap as a criterion verdict.
fn cites(text: &str, reference: &str) -> bool {
    citation(text, reference).is_some()
}

fn citation(text: &str, reference: &str) -> Option<Option<(u32, u32)>> {
    text.split(|c: char| c.is_whitespace() || "`\"'()[],;".contains(c))
        .find_map(|token| {
            if token == reference {
                return Some(None);
            }
            let range = token.strip_prefix(reference)?.strip_prefix(':')?;
            let (start, end) = range.split_once('-').unwrap_or((range, range));
            let (start, end) = (start.parse::<u32>().ok()?, end.parse::<u32>().ok()?);
            (start > 0 && end >= start).then_some(Some((start, end)))
        })
}

fn constrain_region(result: &mut Value, range: Option<(u32, u32)>) -> bool {
    let Some((start, end)) = range else {
        return true;
    };
    let overlaps = |location: &Value| {
        location["start_line"]
            .as_u64()
            .zip(location["end_line"].as_u64())
            .is_some_and(|(lo, hi)| lo <= u64::from(end) && hi >= u64::from(start))
    };
    let path = result["path"].as_str().unwrap_or_default().to_owned();
    if result.get("metric").is_some() {
        overlaps(&result["after_location"])
    } else if let Some(observations) = result["observations"].as_array_mut() {
        observations.retain(|item| {
            item["finding"]["locations"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|location| location["path"] == path && overlaps(location))
        });
        !observations.is_empty()
    } else {
        false
    }
}

fn observation(report: &Value, node: &Value) -> Result<(String, String, String, Value), String> {
    let mut properties = node["properties"].clone();
    let source = properties["change"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("recorded source is missing")?
        .to_string();
    let path = properties["path"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("recorded path is missing")?
        .to_string();
    if path.split('/').any(|part| part == ".vault") {
        return Err("vault metadata is not code evidence".into());
    }
    match node["kind"].as_str() {
        Some("check") => {
            let check: Check = serde_json::from_value(properties).map_err(|e| e.to_string())?;
            if check.status != CheckStatus::Completed {
                return Err("audit was not completed".into());
            }
            if check.detail.trim().is_empty() {
                return Err("audit has no recorded observation detail".into());
            }
            if !atomic_audit::AUDIT_CARDS
                .iter()
                .any(|card| card.id == check.rule)
            {
                return Err("audit rule is not registered".into());
            }
            let findings: Vec<_> = report["graph"]["findings"].as_array().into_iter().flatten().filter_map(|item| {
                if item["finding"]["requirement_or_rule"]["id"] != check.rule { return None; }
                let finding: crate::review_finding::ReviewFinding = serde_json::from_value(item["finding"].clone()).ok()?;
                if finding.validate().is_err() || !finding.locations.iter().any(|location| location.path == check.path) { return None; }
                let in_source = finding.change == check.change || report["view_comparison"]["files"].as_array().into_iter().flatten().any(|file| {
                    file["source_ref"] == finding.change && file["analysis"]["checks"].as_array().into_iter().flatten().any(|candidate| candidate["change"] == check.change && candidate["path"] == check.path && candidate["rule"] == check.rule)
                });
                if !in_source || item["id"].as_str().is_none_or(|id| id.is_empty()) { return None; }
                Some(json!({"id":item["id"],"finding":finding,"comparison":item.get("comparison")}))
            }).collect();
            if findings.is_empty() {
                return Err("completed audit has no concrete pinned observation; execution coverage is not review work".into());
            }
            Ok((
                source,
                path,
                check.rule.clone(),
                json!({"audit":check.rule,"observations":findings}),
            ))
        }
        Some("metric") => {
            let object = properties
                .as_object_mut()
                .ok_or("metric properties missing")?;
            object.remove("change");
            object.remove("scope_kind");
            let metric: atomic_audit::metrics::ExtractedMetric =
                serde_json::from_value(properties).map_err(|e| e.to_string())?;
            if metric.convention.trim().is_empty() || metric.observation.subject.trim().is_empty() {
                return Err("metric counting convention or subject is missing".into());
            }
            use atomic_audit::Measurement;
            let mut result = json!({"metric":metric.observation.metric.id(),"subject":metric.observation.subject,"convention":metric.convention});
            match (&metric.observation.before, &metric.observation.after) {
                (before, Measurement::Measured { value }) => {
                    if !metric.after_location.as_ref().is_some_and(|location| {
                        location.start_line > 0 && location.end_line >= location.start_line
                    }) {
                        return Err("measured metric lacks its valid recorded location".into());
                    }
                    result["current_value"] = json!(value);
                    result["after_location"] = json!(metric.after_location);
                    if let Measurement::Measured { value: old } = before {
                        if let Some(delta) = metric.delta.filter(|_| {
                            !metric.subject_identity_ambiguous
                                && metric.before_location.as_ref().is_some_and(|location| {
                                    location.start_line > 0
                                        && location.end_line >= location.start_line
                                })
                        }) {
                            if delta != i64::from(*value) - i64::from(*old) {
                                return Err("metric delta is inconsistent".into());
                            }
                            result["before_value"] = json!(old);
                            result["before_location"] = json!(metric.before_location);
                            result["delta"] = json!(delta);
                        }
                    }
                }
                _ => {
                    return Err(
                        "no measured current value; historical/unavailable data is diagnostic only"
                            .into(),
                    )
                }
            }
            Ok((source, path, metric.observation.metric.id().into(), result))
        }
        _ => Err("not an audit or metric observation".into()),
    }
}

impl ReviewWorklist {
    /// One judgment per original criterion. Machine observations are evidence,
    /// never independent review obligations or substitutes for a verdict.
    pub fn for_intent(report: &Value, criteria: Vec<CriterionEvidence>) -> Self {
        let mut plan = Self::construct(report, criteria);
        let observations = std::mem::take(&mut plan.cards);
        let report_hash = digest(report);
        let graph_hash = digest(&report["graph"]);
        plan.cards = plan.criteria.iter().map(|criterion| {
            let result = json!({
                "criterion": criterion,
                "observations": observations.iter().filter(|card| card.assessment.criterion == criterion.criterion).collect::<Vec<_>>(),
                "reportContentHash": report_hash,
                "structuralEvidenceHash": graph_hash,
            });
            let id = digest(&result);
            ReviewCard {
                id: id.clone(), source: report_hash.clone(), path: String::new(),
                assessment: CardAssessment {
                    intent: criterion.intent.clone(), criterion: criterion.criterion.clone(),
                    card: format!("urn:atomic:criterion-evidence:{id}"), result_hash: digest(&result),
                    outcome: CardOutcome::Pending, rationale: None, evidence: None, approved_by: None,
                },
                result, relevance: "Original criterion, declared evidence and pinned report context; unavailable observations are not passing evidence".into(),
            }
        }).collect();
        plan.schema = "atomic.criterion-review-worklist.v2".into();
        plan
    }

    /// Build only evidence-linked, constructible work. Execution is not a verdict.
    pub fn construct(report: &Value, mut criteria: Vec<CriterionEvidence>) -> Self {
        criteria.sort_by(|a, b| (&a.intent, &a.criterion).cmp(&(&b.intent, &b.criterion)));
        let mut cards = BTreeMap::new();
        let mut diagnostics = BTreeSet::new();
        let observations: Vec<_> = report["graph"]["nodes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|node| matches!(node["kind"].as_str(), Some("check" | "metric")))
            .collect();
        let mut identities = BTreeMap::new();
        let mut ambiguous = BTreeSet::new();
        for node in &observations {
            if let Some(id) = node["id"].as_str() {
                if identities
                    .insert(id, *node)
                    .is_some_and(|previous| previous != *node)
                {
                    ambiguous.insert(id);
                }
            }
        }
        for node in observations {
            let reference = node["id"].as_str().unwrap_or_default();
            if reference.is_empty() {
                continue;
            }
            if ambiguous.contains(reference) {
                diagnostics.insert((
                    reference.into(),
                    "ambiguous observation identity; no review item was created".into(),
                ));
                continue;
            }
            let (source, path, _card, mut result) = match observation(report, node) {
                Ok(value) => value,
                Err(reason) => {
                    diagnostics.insert((reference.to_string(), reason));
                    continue;
                }
            };
            result["source"] = json!(source);
            result["path"] = json!(path);
            let mut linked = false;
            for criterion in &criteria {
                let delta_anchor = criterion.anchors.iter().find(|anchor| {
                    cites(anchor, &format!("delta:{reference}"))
                        || cites(anchor, &format!("delta:{path}"))
                });
                if delta_anchor.is_some() && result.get("delta").is_none() {
                    diagnostics.insert((criterion.criterion.clone(), format!("requested delta for {reference} cannot be constructed; no current-value substitute was queued")));
                    continue;
                }
                let anchor = delta_anchor.or_else(|| {
                    criterion.anchors.iter().find(|anchor| {
                        cites(anchor, reference)
                            || cites(anchor, &path)
                            || cites(anchor, &format!("current:{reference}"))
                            || cites(anchor, &format!("current:{path}"))
                    })
                });
                let Some(anchor) = anchor else {
                    continue;
                };
                let cited = [
                    format!("delta:{reference}"),
                    format!("delta:{path}"),
                    reference.to_owned(),
                    path.clone(),
                    format!("current:{reference}"),
                    format!("current:{path}"),
                ]
                .into_iter()
                .find(|candidate| cites(anchor, candidate))
                .expect("matched explicit evidence anchor");
                let range = citation(anchor, &cited).expect("matched citation");
                let mut card_result = result.clone();
                if !constrain_region(&mut card_result, range) {
                    diagnostics.insert((
                        criterion.criterion.clone(),
                        format!("{reference} is outside the explicit criterion evidence range"),
                    ));
                    continue;
                }
                linked = true;
                let id = digest(&(
                    &criterion.intent,
                    &criterion.criterion,
                    reference,
                    &source,
                    &path,
                    &card_result,
                    anchor,
                ));
                cards.insert(
                    id.clone(),
                    ReviewCard {
                        id: id.clone(),
                        source: source.clone(),
                        path: path.clone(),
                        assessment: CardAssessment {
                            intent: criterion.intent.clone(),
                            criterion: criterion.criterion.clone(),
                            card: reference.into(),
                            result_hash: digest(&card_result),
                            outcome: CardOutcome::Pending,
                            rationale: None,
                            evidence: None,
                            approved_by: None,
                        },
                        result: card_result,
                        relevance: format!(
                            "Original criterion evidence explicitly cites {cited}{}",
                            range
                                .map(|(start, end)| format!(":{start}-{end}"))
                                .unwrap_or_default()
                        ),
                    },
                );
            }
            if !linked {
                diagnostics.insert((
                    reference.into(),
                    "no explicit criterion evidence anchor references this observation or path"
                        .into(),
                ));
            }
        }
        for criterion in &criteria {
            if !cards
                .values()
                .any(|card| card.assessment.criterion == criterion.criterion)
            {
                diagnostics.insert((criterion.criterion.clone(),"no constructible card linked to this criterion's evidence; not assessed, not met".into()));
            }
        }
        Self {
            schema: "atomic.criterion-review-worklist.v1".into(),
            criteria,
            cards: cards.into_values().collect(),
            diagnostics: diagnostics
                .into_iter()
                .map(|(reference, reason)| Omission { reference, reason })
                .collect(),
        }
    }

    pub fn completely_covers(&self, intent: &str) -> bool {
        let criteria: Vec<_> = self
            .criteria
            .iter()
            .filter(|c| c.intent == intent)
            .collect();
        !criteria.is_empty()
            && criteria.iter().all(|c| {
                self.cards
                    .iter()
                    .any(|card| card.assessment.criterion == c.criterion)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn criterion() -> CriterionEvidence {
        CriterionEvidence {
            intent: "urn:atomic:intent:WORK".into(),
            criterion: "urn:atomic:ac:WORK-ac-1".into(),
            text: "The implementation is maintainable".into(),
            anchors: vec!["Inspected `src/lib.rs:10-20` against the requirement".into()],
        }
    }

    fn audit(status: &str, path: &str) -> Value {
        json!({"id":format!("check:{status}:{path}"),"kind":"check","properties":{"change":"recorded:one","path":path,"rule":"structural.syntax","status":status,"detail":"grammar inspection"}})
    }

    fn metric(before: Value, after: Value) -> Value {
        json!({"id":"metric:EXACT","kind":"metric","properties":{"change":"recorded:one","path":"src/lib.rs","scope":"function","convention":"atomic.metrics.syntax.v1","detail":"recorded source","delta":null,"before_location":null,"after_location":{"start_line":10,"end_line":20},"observation":{"metric":"nesting_depth","subject":"function:lib::run","before":before,"after":after}}})
    }

    fn finding() -> Value {
        json!({"id":"finding:syntax","number":1,"finding":{"analyzer":"synthetic-test","change":"recorded:one","summary":"A pinned syntax observation","locations":[{"path":"src/lib.rs","side":"after","start_line":10,"end_line":10}],"requirement_or_rule":{"id":"structural.syntax","explanation":"inspect the grammar result"},"evidence":[{"kind":"source","reference":"recorded:one/src/lib.rs:10","observation":"synthetic grammar observation"}],"introduced_by_change":{"status":"unknown","rationale":"synthetic fixture"},"severity":"info","confidence":"low","proposed_correction":"inspect the recorded source"}})
    }

    #[test]
    fn creates_only_constructible_explicitly_relevant_work_and_never_infers_a_verdict() {
        let mut report = json!({"graph":{"nodes":[audit("completed","src/lib.rs"),audit("skipped","src/lib.rs"),audit("error","src/lib.rs"),audit("completed","other/src/lib.rs")]}});
        assert!(
            ReviewWorklist::construct(&report, vec![criterion()])
                .cards
                .is_empty(),
            "a completed checker is not itself an audit observation"
        );
        report["graph"]["findings"] = json!([finding()]);
        let plan = ReviewWorklist::construct(&report, vec![criterion()]);
        assert_eq!(plan.cards.len(), 1);
        assert_eq!(plan.cards[0].assessment.criterion, criterion().criterion);
        assert_eq!(plan.cards[0].assessment.outcome, CardOutcome::Pending);
        assert!(plan.cards[0].assessment.approved_by.is_none());
        assert_eq!(
            plan.cards[0].assessment.result_hash,
            digest(&plan.cards[0].result)
        );
        assert!(plan.diagnostics.len() >= 2);
        let unrelated = ReviewWorklist::construct(
            &report,
            vec![CriterionEvidence {
                anchors: vec!["cargo test -p some-crate".into()],
                ..criterion()
            }],
        );
        assert!(unrelated.cards.is_empty());
        assert!(!unrelated.completely_covers(&criterion().intent));
    }

    #[test]
    fn no_baseline_keeps_a_real_current_zero_without_creating_a_delta_review() {
        let plan = ReviewWorklist::construct(
            &json!({"graph":{"nodes":[metric(json!({"status":"unavailable","reason":"no baseline"}),json!({"status":"measured","value":0}))]}}),
            vec![criterion()],
        );
        assert_eq!(plan.cards.len(), 1);
        assert_eq!(plan.cards[0].result["current_value"], 0);
        assert!(plan.cards[0].result.get("delta").is_none());
        assert!(plan.cards[0].result.get("before_value").is_none());
        let unavailable = ReviewWorklist::construct(
            &json!({"graph":{"nodes":[metric(json!({"status":"unavailable","reason":"no baseline"}),json!({"status":"not_applicable","reason":"unsupported subject"}))]}}),
            vec![criterion()],
        );
        assert!(unavailable.cards.is_empty());
        assert!(!unavailable.diagnostics.is_empty());
        let needs_delta = CriterionEvidence {
            anchors: vec!["delta:src/lib.rs".into()],
            ..criterion()
        };
        let missing = ReviewWorklist::construct(
            &json!({"graph":{"nodes":[metric(json!({"status":"unavailable","reason":"no baseline"}),json!({"status":"measured","value":0}))]}}),
            vec![needs_delta.clone()],
        );
        assert!(missing.cards.is_empty());
        assert!(missing
            .diagnostics
            .iter()
            .any(|item| item.reason.contains("no current-value substitute")));
        let mut comparable = metric(
            json!({"status":"measured","value":3}),
            json!({"status":"measured","value":2}),
        );
        comparable["properties"]["before_location"] = json!({"start_line":10,"end_line":20});
        comparable["properties"]["delta"] = json!(-1);
        let available =
            ReviewWorklist::construct(&json!({"graph":{"nodes":[comparable]}}), vec![needs_delta]);
        assert_eq!(available.cards.len(), 1);
        assert_eq!(available.cards[0].result["delta"], -1);
    }

    #[test]
    fn review_directive_links_the_original_criterion_and_round_trips_a_met_judgment() {
        let assessment = CardAssessment {
            intent: criterion().intent,
            criterion: criterion().criterion,
            card: "metric:EXACT".into(),
            result_hash: "result:PINNED".into(),
            outcome: CardOutcome::Met,
            rationale: Some("The measured result meets this requirement".into()),
            evidence: Some("metric:EXACT at the pinned recorded state".into()),
            approved_by: None,
        };
        let body = format!("::ref{{to={} edge=reviews}}\n:::task{{#review-1 status=done criteria={}}}\nInspect the criterion.\n{}\n:::\n", assessment.intent, assessment.criterion, assessment.directive());
        let node = crate::lift::lift_intent(
            json!({"id":"R1","kind":"review","status":"in_progress"})
                .as_object()
                .unwrap(),
            &body,
        )
        .unwrap();
        assert_eq!(node.has_task[0].review_card.as_ref(), Some(&assessment));
        assert_eq!(
            node.has_task[0].satisfies.as_slice(),
            std::slice::from_ref(&assessment.criterion)
        );
        assert!(crate::validate_intent(&node)
            .results
            .iter()
            .all(|v| v.shape != "TaskShape" && v.shape != "ReviewCardShape"));
        let text = crate::render(&node, crate::render::Target::Cli);
        assert!(text.contains("Original criterion: urn:atomic:ac:WORK-ac-1"));
        assert!(text.contains("pending explicit human approval"));
        assert!(
            crate::context::undefined_terms(&node.to_value()).is_empty(),
            "{:?}",
            crate::context::undefined_terms(&node.to_value())
        );
    }

    #[test]
    fn evidence_ranges_and_ambiguous_observation_ids_do_not_queue_unrelated_work() {
        let mut far_finding = finding();
        far_finding["id"] = json!("finding:far");
        far_finding["finding"]["locations"][0]["start_line"] = json!(99);
        far_finding["finding"]["locations"][0]["end_line"] = json!(99);
        let mut far_metric = metric(
            json!({"status":"unavailable","reason":"no baseline"}),
            json!({"status":"measured","value":1}),
        );
        far_metric["properties"]["after_location"] = json!({"start_line":99,"end_line":100});
        let report = json!({"graph":{"nodes":[audit("completed","src/lib.rs"),far_metric],"findings":[far_finding,finding()]}});
        let plan = ReviewWorklist::construct(&report, vec![criterion()]);
        assert_eq!(plan.cards.len(), 1);
        assert_eq!(
            plan.cards[0].result["observations"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            plan.cards[0].result["observations"][0]["id"],
            "finding:syntax"
        );
        let original = metric(
            json!({"status":"unavailable","reason":"no baseline"}),
            json!({"status":"measured","value":1}),
        );
        let mut different = original.clone();
        different["properties"]["observation"]["after"]["value"] = json!(2);
        let ambiguous = ReviewWorklist::construct(
            &json!({"graph":{"nodes":[original,different]}}),
            vec![criterion()],
        );
        assert!(ambiguous.cards.is_empty());
        assert!(ambiguous
            .diagnostics
            .iter()
            .any(|item| item.reason.contains("ambiguous observation identity")));
    }
}
