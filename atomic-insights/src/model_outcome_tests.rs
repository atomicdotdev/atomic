//! Outcomes and reviews, derived from a hand-built snapshot.

use std::collections::BTreeMap;

use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::{KgEdge, KgNode};
use atomic_repository::WorkflowSnapshot;

use super::*;
use crate::outcomes::{Condition, GoalDoc};

pub(super) const PROJECT: &str = "urn:atomic:project:P";

pub(super) fn change(hash: &str, micros: u64) -> KgNode {
    KgNode::new(format!("change:{hash}"), Class::Change, hash, "vcs").with_metadata(
        serde_json::json!({
            "hash": hash, "created_at": "2026-11-10T10:00:00+00:00",
            "ai_usage_state": "recorded",
            "ai_usage_records": [{
                "id": format!("rec-{hash}"), "vendor": "anthropic", "model": "opus",
                "tool": "CLI: opencode", "tokens": null, "cost_usd_micros": micros,
            }],
        }),
    )
}

pub(super) fn intent_id(uid: &str) -> String {
    format!("{PROJECT}:intent:{uid}")
}

pub(super) fn intent(uid: &str) -> KgNode {
    KgNode::new(intent_id(uid), Class::FeatureIntent, uid, "vault")
        .with_type(Class::WorkIntent)
        .with_metadata(serde_json::json!({
            "uid": uid, "human_key": format!("ATOM-{uid}"),
            "vault_path": format!("intents/{uid}/intent.md"),
        }))
}

pub(super) fn doc(uid: &str, frontmatter: serde_json::Value) -> (String, VaultDoc) {
    (
        format!("intents/{uid}/intent.md"),
        VaultDoc {
            frontmatter,
            body: String::new(),
        },
    )
}

/// Three work intents and two reviews. W1 serves `growth`; W2 serves
/// `quality` first and `growth` second; W3 serves nothing. Change SHARED is
/// evidence for both W1 and W2. R1 (by rev, done) reviews W1; R2 (by dana,
/// still open) reviews W2.
///
/// `swift-meadow-a3f2` is a goal as Atomic's tools start one: a work
/// session, not marked as an outcome. W1 and W3 were worked on in it. W3
/// also names `gone`, a goal no file describes.
fn model() -> InsightsModel {
    model_with(Vec::new(), Vec::new(), Vec::new())
}

pub(super) fn implements(change: &str, uid: &str) -> KgEdge {
    KgEdge::new(
        format!("change:{change}"),
        intent_id(uid),
        Predicate::Implements,
    )
}

/// [`model`], with more nodes, edges and intent files added to it.
pub(super) fn model_with(
    more_nodes: Vec<KgNode>,
    more_edges: Vec<KgEdge>,
    more_docs: Vec<(String, VaultDoc)>,
) -> InsightsModel {
    let mut snapshot = WorkflowSnapshot {
        generation: 0,
        ontology_version: "test",
        identity: String::new(),
        nodes: vec![
            intent("W1"),
            intent("W2"),
            intent("W3"),
            intent("R1"),
            intent("R2"),
            change("A", 1_000_000),
            change("B", 500_000),
            change("SHARED", 250_000),
            change("D", 100_000),
        ],
        edges: vec![
            implements("A", "W1"),
            implements("B", "W2"),
            implements("SHARED", "W1"),
            implements("SHARED", "W2"),
            implements("D", "W3"),
            KgEdge::new(intent_id("R1"), intent_id("W1"), Predicate::Reviews),
            KgEdge::new(intent_id("R2"), intent_id("W2"), Predicate::Reviews),
        ],
    };
    snapshot.nodes.extend(more_nodes);
    snapshot.edges.extend(more_edges);
    let mut docs = BTreeMap::from([
        doc(
            "W1",
            serde_json::json!({
                "status": "done", "created_by": "dana",
                "goals": ["swift-meadow-a3f2", "growth"],
                "blocked_by": ["ATOM-R1"],
            }),
        ),
        doc(
            "W2",
            serde_json::json!({
                "status": "needs-review", "created_by": "dana", "goals": ["quality", "growth"],
            }),
        ),
        doc(
            "W3",
            // Waits for W2 (not finished) and for the finished review R1.
            serde_json::json!({
                "status": "in_progress", "goals": ["swift-meadow-a3f2", "gone"],
                "blocked_by": ["ATOM-W2", "ATOM-R1"],
            }),
        ),
        doc(
            "R1",
            serde_json::json!({"kind": "review", "status": "done", "created_by": "rev"}),
        ),
        doc(
            "R2",
            serde_json::json!({"kind": "review", "status": "in_progress", "created_by": "dana"}),
        ),
    ]);
    docs.extend(more_docs);
    let outcome = || Some("outcome".to_string());
    let goals = BTreeMap::from([
        (
            "growth".to_string(),
            GoalDoc {
                kind: outcome(),
                title: Some("Grow paid accounts".into()),
                owner: Some("lee".into()),
                status: Some("active".into()),
                conditions: vec![
                    Condition {
                        text: "Ten paying teams".into(),
                        met: true,
                        met_at: None,
                        met_by: None,
                    },
                    Condition {
                        text: "Churn under 2%".into(),
                        met: false,
                        met_at: None,
                        met_by: None,
                    },
                ],
                ..GoalDoc::default()
            },
        ),
        (
            "quality".to_string(),
            GoalDoc {
                kind: outcome(),
                ..GoalDoc::default()
            },
        ),
        (
            "swift-meadow-a3f2".to_string(),
            GoalDoc {
                title: Some("swift-meadow-a3f2".into()),
                owner: Some("dana".into()),
                status: Some("completed".into()),
                ..GoalDoc::default()
            },
        ),
    ]);
    // W1 and its review are signed by different identities; W2 and its
    // review by the same one.
    let signers = BTreeMap::from(
        [
            ("W1", "did:a"),
            ("R1", "did:b"),
            ("W2", "did:a"),
            ("R2", "did:a"),
        ]
        .map(|(uid, did)| (uid.to_string(), did.to_string())),
    );
    InsightsModel::derive(&ModelInputs {
        view: "main",
        view_changes: &[],
        snapshot: &snapshot,
        docs: &docs,
        reviewed: &BTreeSet::new(),
        status_points: &BTreeMap::new(),
        goals: &goals,
        signers: &signers,
        state_views: &BTreeMap::new(),
        notes: super::FileNotes::none(),
    })
    .unwrap()
}

#[test]
fn an_intent_counts_under_the_first_outcome_it_names() {
    let report = model().outcomes(Window::default()).unwrap();

    // Largest spend first. An outcome whose file gives no title is listed
    // by id.
    let growth = &report.outcomes[0];
    assert_eq!(
        (growth.id.as_str(), growth.title.as_str()),
        ("growth", "Grow paid accounts")
    );
    assert_eq!(growth.intents, ["W1"]);
    assert_eq!(growth.related_intents, ["W2"]);
    assert_eq!(growth.usage.cost_usd_micros, 1_250_000);
    // The same spend, by the day its changes were recorded: what the trend is drawn from.
    let by_day: Vec<(String, u64)> = growth
        .by_day
        .iter()
        .map(|day| (day.date.to_string(), day.usage.cost_usd_micros))
        .collect();
    assert_eq!(by_day, [("2026-11-10".to_string(), 1_250_000)]);
    // Everything it ever cost, by day, is what a cumulative curve is drawn from;
    // nothing here is older than the period, so the two agree.
    assert_eq!(growth.by_day_all_time, growth.by_day);
    // And the same spend by the model that did the work.
    let by_model: Vec<(&str, &str, u64)> = growth
        .by_model
        .iter()
        .map(|m| (m.vendor.as_str(), m.model.as_str(), m.usage.cost_usd_micros))
        .collect();
    assert_eq!(by_model, [("anthropic", "opus", 1_250_000)]);

    let quality = &report.outcomes[1];
    assert_eq!(
        (quality.id.as_str(), quality.title.as_str()),
        ("quality", "quality")
    );
    assert_eq!(quality.intents, ["W2"]);
    assert!(quality.related_intents.is_empty());
    // SHARED is evidence for W1 and for W2, which count under different
    // outcomes. Its spend is counted once, with the first of them.
    assert_eq!(quality.usage.cost_usd_micros, 500_000);
    assert_eq!(report.outcomes.len(), 2);

    assert_eq!(report.outcomes[0].owner.as_deref(), Some("lee"));
    assert_eq!(
        report.outcomes[0].intents_by_status,
        BTreeMap::from([("done".to_string(), 1)])
    );
}

/// What a review cost is part of what the reviewed work cost. A review
/// names no outcome of its own, so its spend counts where that work counts;
/// otherwise it would be in the total and in no part of it.
#[test]
fn what_a_review_cost_counts_where_the_work_it_reviews_counts() {
    let model = model_with(
        vec![
            intent("R3"),
            change("RV1", 30_000),
            change("RV2", 20_000),
            change("RV3", 10_000),
        ],
        vec![
            implements("RV1", "R1"),
            implements("RV2", "R2"),
            implements("RV3", "R3"),
            KgEdge::new(intent_id("R3"), intent_id("W3"), Predicate::Reviews),
        ],
        vec![doc(
            "R3",
            serde_json::json!({"kind": "review", "status": "done"}),
        )],
    );
    let report = model.outcomes(Window::default()).unwrap();
    let spend = |id: &str| {
        let outcome = report.outcomes.iter().find(|o| o.id == id).unwrap();
        (outcome.usage.cost_usd_micros, outcome.intents.clone())
    };

    // R1 reviews W1 (growth), R2 reviews W2 (quality first), R3 reviews W3
    // (no outcome). The work listed under each is unchanged: a review is
    // not work towards the outcome.
    assert_eq!(
        spend("growth"),
        (1_250_000 + 30_000, vec!["W1".to_string()])
    );
    assert_eq!(spend("quality"), (500_000 + 20_000, vec!["W2".to_string()]));
    assert_eq!(report.unlinked.intents, ["W3"]);
    assert_eq!(report.unlinked.usage.cost_usd_micros, 100_000 + 10_000);
    assert_eq!(report.unlinked.usage_all_time.cost_usd_micros, 110_000);
}

#[test]
fn a_goal_is_an_outcome_only_when_its_file_says_so() {
    let model = model();
    let report = model.outcomes(Window::default()).unwrap();

    // Neither the work session nor the goal no file describes is listed.
    let ids: Vec<&str> = report.outcomes.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["growth", "quality"]);

    // W1 names the work session first: it still counts under `growth`, the
    // first outcome it names, and is not merely related to it.
    assert_eq!(report.outcomes[0].intents, ["W1"]);
    let w1 = model.intent("W1").unwrap().unwrap().intent;
    assert_eq!(w1.outcome.as_deref(), Some("growth"));

    // W3 names goals, but no outcome: its spend stays in the total.
    assert_eq!(report.unlinked.intents, ["W3"]);
    let w3 = model.intent("W3").unwrap().unwrap().intent;
    assert_eq!(w3.outcome, None);
    assert!(model
        .intents_where(None, Some("swift-meadow-a3f2"), Window::default())
        .unwrap()
        .is_empty());
}

#[test]
fn work_that_names_no_outcome_is_reported_apart() {
    let report = model().outcomes(Window::default()).unwrap();

    // The two reviews name no outcome either, but a review is about other
    // work; it is not work without an outcome.
    assert_eq!(report.unlinked.intents, ["W3"]);
    assert_eq!(report.unlinked.usage.cost_usd_micros, 100_000);
    assert_eq!(
        report.unlinked.intents_by_status,
        BTreeMap::from([("in_progress".to_string(), 1)])
    );
}

#[test]
fn a_review_is_an_intent_that_reviews_another() {
    let model = model();
    let by_uid: BTreeMap<String, IntentSummary> = model
        .intents(None)
        .unwrap()
        .into_iter()
        .map(|intent| (intent.uid.clone(), intent))
        .collect();

    let reviewed = &by_uid["W1"];
    assert_eq!(reviewed.review, "reviewed");
    assert_eq!(reviewed.outcome.as_deref(), Some("growth"));
    assert_eq!(reviewed.reviews.len(), 1);
    assert_eq!(reviewed.reviews[0].key, "ATOM-R1");
    assert_eq!(reviewed.reviews[0].reviewer.as_deref(), Some("rev"));
    assert_eq!(reviewed.reviews[0].signed_by.as_deref(), Some("did:b"));
    assert_eq!(reviewed.reviews[0].independent, Some(true));
    assert_eq!(reviewed.signed_by.as_deref(), Some("did:a"));

    // A review signed by the author's own identity is reported, and
    // reported as not independent.
    let waiting = &by_uid["W2"];
    assert_eq!(waiting.review, "in_review");
    assert_eq!(waiting.reviews[0].independent, Some(false));

    // An unsigned intent says nothing about who signed it.
    assert_eq!(by_uid["W3"].signed_by, None);
    assert_eq!(by_uid["W3"].review, "none");
    assert!(by_uid["W3"].reviews.is_empty());

    // growth: its one intent is done and reviewed. quality: its one intent
    // waits for a review that is not finished.
    let outcomes = model.outcomes(Window::default()).unwrap().outcomes;
    assert_eq!(outcomes[0].unreviewed_intents, 0);
    assert_eq!(outcomes[1].unreviewed_intents, 1);
}

#[test]
fn an_outcome_is_accepted_only_when_its_owner_ticked_every_condition() {
    let report = model().outcomes(Window::default()).unwrap();

    // One of two conditions is met; finished intents do not change that.
    assert_eq!(report.outcomes[0].conditions.len(), 2);
    assert!(!report.outcomes[0].accepted);
    // An outcome with no conditions is never accepted.
    assert!(report.outcomes[1].conditions.is_empty());
    assert!(!report.outcomes[1].accepted);
}

#[test]
fn outcome_spend_follows_the_requested_days_and_keeps_the_all_time_figure() {
    // Every change in the fixture was recorded on November 10.
    let later = Window {
        from: chrono::NaiveDate::from_ymd_opt(2026, 11, 11),
        to: None,
    };
    let report = model().outcomes(later).unwrap();

    assert!(report
        .outcomes
        .iter()
        .all(|outcome| outcome.usage.cost_usd_micros == 0));
    let mut all_time: Vec<u64> = report
        .outcomes
        .iter()
        .map(|outcome| outcome.usage_all_time.cost_usd_micros)
        .collect();
    all_time.sort_unstable();
    // SHARED counts once, under the first of the two outcomes it serves.
    assert_eq!(all_time, [500_000, 1_250_000]);
    assert_eq!(report.unlinked.usage.cost_usd_micros, 0);
    assert_eq!(report.unlinked.usage_all_time.cost_usd_micros, 100_000);
}

#[test]
fn an_intent_is_blocked_while_something_it_waits_for_is_unfinished() {
    let model = model();
    let blocked = |uid: &str| {
        model
            .intents(None)
            .unwrap()
            .into_iter()
            .find(|intent| intent.uid == uid)
            .unwrap()
            .blocked
    };

    assert!(blocked("W3"));
    // Everything W1 waits for is done.
    assert!(!blocked("W1"));
    assert!(!blocked("W2"));
}

#[test]
fn intents_can_be_listed_for_one_outcome() {
    let uids = |outcome: &str| -> Vec<String> {
        model()
            .intents_where(None, Some(outcome), Window::default())
            .unwrap()
            .into_iter()
            .map(|intent| intent.uid)
            .collect()
    };

    assert_eq!(uids("growth"), ["W1"]);
    // W2 names `growth` second, so it counts under `quality`.
    assert_eq!(uids("quality"), ["W2"]);
    assert!(uids("nope").is_empty());
}

#[test]
fn an_intent_reports_its_spend_inside_the_requested_days_too() {
    // Every change in the fixture was recorded on November 10.
    let later = Window {
        from: chrono::NaiveDate::from_ymd_opt(2026, 11, 11),
        to: None,
    };
    let model = model();
    let w1 = |period: Window| {
        model
            .intents_where(None, Some("growth"), period)
            .unwrap()
            .remove(0)
    };

    assert_eq!(
        w1(Window::default()).usage_in_period.cost_usd_micros,
        1_250_000
    );
    assert_eq!(w1(later).usage_in_period.cost_usd_micros, 0);
    assert_eq!(w1(later).usage.cost_usd_micros, 1_250_000);
    let detail = model.intent_in("W1", later).unwrap().unwrap();
    assert_eq!(detail.intent.usage_in_period.cost_usd_micros, 0);
}
