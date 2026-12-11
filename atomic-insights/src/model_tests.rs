use super::*;
use crate::intents::{Contributor, Progress};
use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::{KgEdge, KgNode};
use chrono::TimeZone;

/// Derive the model of view `main` from a snapshot and what else is given.
fn derive(
    view_changes: &[String],
    snapshot: &WorkflowSnapshot,
    docs: &BTreeMap<String, VaultDoc>,
    reviewed: &[&str],
    status_points: &BTreeMap<String, Vec<StatusPoint>>,
) -> Result<InsightsModel, ModelError> {
    InsightsModel::derive(&ModelInputs {
        view: "main",
        view_changes,
        snapshot,
        docs,
        reviewed: &reviewed.iter().map(|hash| hash.to_string()).collect(),
        status_points,
        goals: &BTreeMap::new(),
        signers: &BTreeMap::new(),
        state_views: &BTreeMap::new(),
        notes: super::FileNotes::none(),
    })
}

const PROJECT: &str = "urn:atomic:project:P";

fn change(hash: &str, at: &str, micros: Option<u64>) -> KgNode {
    let records = match micros {
        Some(micros) => serde_json::json!([{
            "id": format!("rec-{hash}"), "vendor": "anthropic", "model": "opus",
            "tool": "CLI: claude-code", "tokens": null, "cost_usd_micros": micros,
        }]),
        None => serde_json::json!([]),
    };
    KgNode::new(format!("change:{hash}"), Class::Change, hash, "vcs")
        .with_summary(format!("message of {hash}"))
        .with_metadata(serde_json::json!({
            "hash": hash,
            "created_at": at,
            "ai_usage_state": if micros.is_some() { "recorded" } else { "not_recorded" },
            "ai_usage_records": records,
        }))
}

fn intent(uid: &str, key: &str, path: &str) -> KgNode {
    KgNode::new(
        format!("{PROJECT}:intent:{uid}"),
        Class::FeatureIntent,
        "Ship export",
        "vault",
    )
    .with_type(Class::WorkIntent)
    .with_metadata(serde_json::json!({
        "uid": uid, "human_key": key, "status": "todo", "vault_path": path,
    }))
}

fn snapshot(nodes: Vec<KgNode>, edges: Vec<KgEdge>) -> WorkflowSnapshot {
    WorkflowSnapshot {
        generation: 0,
        ontology_version: "test",
        identity: String::new(),
        nodes,
        edges,
    }
}

fn doc(frontmatter: serde_json::Value) -> BTreeMap<String, VaultDoc> {
    BTreeMap::from([(
        "intents/U1/intent.md".to_string(),
        VaultDoc {
            frontmatter,
            body: "# Ship export\n".into(),
        },
    )])
}

/// One intent reached four ways: a session turn, an `implements` edge, a
/// declaration, and a change that edits its file.
fn linked() -> WorkflowSnapshot {
    let intent_id = format!("{PROJECT}:intent:U1");
    let file = KgNode::new("file:intent", Class::File, "intent.md", "vcs")
        .with_metadata(serde_json::json!({ "path": ".vault/intents/U1/intent.md" }));
    let session = KgNode::new("session:s1", Class::Session, "s1", "session_ledger")
        .with_metadata(serde_json::json!({ "status": "active" }));
    let turn = |n: u32, at: &str| {
        KgNode::new(
            format!("turn:{n}"),
            Class::SessionTurn,
            "turn",
            "session_ledger",
        )
        .with_metadata(serde_json::json!({ "created_at": at }))
    };
    snapshot(
        vec![
            intent("U1", "ATOM-1", "intents/U1/intent.md"),
            file,
            session,
            turn(0, "2026-11-10T10:00:00+00:00"),
            turn(1, "2026-11-12T08:00:00+00:00"),
            change("TURN", "2026-11-10T10:05:00+00:00", Some(1_000_000)),
            change("IMPL", "2026-11-11T10:00:00+00:00", Some(200_000)),
            change("DECL", "2026-11-12T10:00:00+00:00", Some(30_000)),
            change("FILE", "2026-11-09T10:00:00+00:00", None),
            change("OTHER", "2026-11-13T10:00:00+00:00", Some(4_000)),
            KgNode::new("id:dana", Class::Identity, "Dana", "vcs"),
            KgNode::new("concept:billing", Class::Concept, "billing", "vault"),
        ],
        vec![
            KgEdge::new("session:s1", "turn:0", Predicate::HasTurn),
            KgEdge::new("session:s1", "turn:1", Predicate::HasTurn),
            KgEdge::new("turn:0", &intent_id, Predicate::HasPlan),
            KgEdge::new(&intent_id, "turn:1", Predicate::GovernsTurn),
            KgEdge::new("turn:0", "change:TURN", Predicate::GeneratedChange),
            KgEdge::new("change:IMPL", &intent_id, Predicate::Implements),
            KgEdge::new(&intent_id, "change:DECL", Predicate::DeclaresImplementation),
            KgEdge::new("change:FILE", "file:intent", Predicate::ModifiesFile),
            KgEdge::new("change:TURN", "file:intent", Predicate::ModifiesFile),
            KgEdge::new("change:TURN", "id:dana", Predicate::AuthoredBy),
            KgEdge::new(&intent_id, "concept:billing", Predicate::HasLabel),
        ],
    )
}

fn model(view_changes: &[&str]) -> InsightsModel {
    let frontmatter = serde_json::json!({
        "title": "Ship billing export", "status": "in_progress", "priority": "high",
        "assignee": "dana", "created_by": "lee", "view": "feature-x",
        "blocked_by": ["ATOM-7"], "goals": ["goal-a"],
    });
    let hashes: Vec<String> = view_changes.iter().map(|h| h.to_string()).collect();
    derive(
        &hashes,
        &linked(),
        &doc(frontmatter),
        &["TURN"],
        &BTreeMap::new(),
    )
    .unwrap()
}

#[test]
fn an_intent_gathers_its_evidence_from_every_kind_of_link() {
    let detail = model(&["TURN", "FILE"]).intent("ATOM-1").unwrap().unwrap();

    let links: Vec<(&str, Vec<&str>, bool)> = detail
        .changes
        .iter()
        .map(|c| {
            (
                c.hash.as_str(),
                c.links.iter().map(String::as_str).collect(),
                c.in_view,
            )
        })
        .collect();
    // Newest first.
    assert_eq!(
        links,
        [
            ("DECL", vec!["declared"], false),
            ("IMPL", vec!["session"], false),
            ("TURN", vec!["session", "recorded"], true),
            ("FILE", vec!["recorded"], true),
        ]
    );
    let turn = &detail.changes[2];
    assert_eq!(turn.message, "message of TURN");
    assert_eq!(turn.authors, ["Dana"]);
    assert!(turn.reviewed);
    assert_eq!(turn.usage.cost_usd_micros, 1_000_000);
    // Usage counts every linked change, on this view or not.
    assert_eq!(detail.intent.usage.cost_usd_micros, 1_230_000);
    assert_eq!(detail.intent.changes, 4);
    assert_eq!(detail.intent.reviewed_changes, 1);
}

#[test]
fn front_matter_supplies_the_fields_the_graph_does_not_carry() {
    let summary = &model(&[]).intents(None).unwrap()[0];

    assert_eq!(summary.uid, "U1");
    assert_eq!(summary.key, "ATOM-1");
    assert_eq!(summary.title, "Ship billing export");
    assert_eq!(summary.status, "in_progress");
    assert_eq!(summary.kind, "feature");
    assert_eq!(summary.priority.as_deref(), Some("high"));
    assert_eq!(summary.assignee.as_deref(), Some("dana"));
    assert_eq!(summary.created_by.as_deref(), Some("lee"));
    assert_eq!(summary.view.as_deref(), Some("feature-x"));
    assert_eq!(summary.labels, ["billing"]);
    assert_eq!(summary.blocked_by, ["ATOM-7"]);
    // First and last change that edited the intent's own file.
    assert_eq!(
        summary.first_recorded_at.map(|t| t.to_rfc3339()).as_deref(),
        Some("2026-11-09T10:00:00+00:00")
    );
    assert_eq!(
        summary.last_recorded_at.map(|t| t.to_rfc3339()).as_deref(),
        Some("2026-11-10T10:05:00+00:00")
    );
}

#[test]
fn falls_back_to_the_graph_when_the_vault_entry_is_missing() {
    let model = derive(&[], &linked(), &BTreeMap::new(), &[], &BTreeMap::new()).unwrap();
    let summary = &model.intents(None).unwrap()[0];

    assert_eq!(summary.title, "Ship export");
    assert_eq!(summary.status, "todo");
    assert_eq!(summary.assignee, None);
}

#[test]
fn a_session_reports_its_turns_and_the_changes_they_produced() {
    let detail = model(&[]).intent("U1").unwrap().unwrap();

    assert_eq!(detail.sessions.len(), 1);
    let session = &detail.sessions[0];
    assert_eq!(
        (session.id.as_str(), session.turns, session.changes),
        ("s1", 2, 1)
    );
    assert_eq!(session.status.as_deref(), Some("active"));
    // Whoever its changes were recorded as is who the session worked for.
    assert_eq!(session.authors, ["Dana"]);
    assert_eq!(
        session.first_turn_at.map(|t| t.to_rfc3339()).as_deref(),
        Some("2026-11-10T10:00:00+00:00")
    );
    assert_eq!(
        session.last_turn_at.map(|t| t.to_rfc3339()).as_deref(),
        Some("2026-11-12T08:00:00+00:00")
    );
    assert_eq!(session.usage.cost_usd_micros, 1_000_000);
    assert_eq!(detail.goals, ["goal-a"]);
    assert_eq!(detail.body, "# Ship export\n");
}

#[test]
fn a_session_s_work_is_found_by_the_intent_s_uid_or_key() {
    let model = model(&[]);
    let by_uid = model.session_work("U1", "s1").unwrap();
    assert_eq!(model.session_work("ATOM-1", "s1").unwrap(), by_uid);
    // One entry per turn the intent's own session row counts: a graph the
    // repository holds, or a turn counted as having none here.
    let detail = model.intent("U1").unwrap().unwrap();
    assert_eq!(
        by_uid.graphs.len() as u64 + by_uid.unavailable,
        detail.sessions[0].turns
    );
    // Neither an unknown intent nor a session the intent does not have.
    assert_eq!(model.session_work("NOPE", "s1"), None);
    assert_eq!(model.session_work("U1", "other"), None);
}

#[test]
fn view_usage_covers_only_the_changes_the_view_lists() {
    let report = model(&["TURN", "OTHER", "GONE"])
        .usage(Window::default())
        .unwrap();

    assert_eq!(report.total.cost_usd_micros, 1_004_000);
    assert_eq!(
        (
            report.coverage.changes,
            report.coverage.with_usage,
            report.coverage.unavailable
        ),
        (3, 2, 1)
    );
    assert_eq!(report.by_intent.len(), 1);
    assert_eq!(report.by_intent[0].key, "ATOM-1");
    assert_eq!(report.by_intent[0].usage.cost_usd_micros, 1_000_000);
    assert_eq!(report.unattributed.cost_usd_micros, 4_000);
}

#[test]
fn all_views_usage_counts_work_the_view_does_not_list_yet() {
    let model = model(&["TURN"]);

    assert_eq!(
        model
            .usage(Window::default())
            .unwrap()
            .total
            .cost_usd_micros,
        1_000_000
    );
    // TURN, IMPL, DECL and OTHER carry usage; FILE does not.
    assert_eq!(
        model
            .usage_all_views(Window::default())
            .unwrap()
            .total
            .cost_usd_micros,
        1_234_000
    );
}

#[test]
fn criteria_and_tasks_count_what_is_met_and_done() {
    let intent_id = format!("{PROJECT}:intent:U1");
    let child = |id: &str, class: Class, status: &str| {
        KgNode::new(id, class, format!("text of {id}"), "vault").with_metadata(serde_json::json!({
            "status": status, "verifiedBy": "dana", "evidence": "ran the tests"
        }))
    };
    let snap = snapshot(
        vec![
            intent("U1", "ATOM-1", "intents/U1/intent.md"),
            child("ac:1", Class::AcceptanceCriterion, "met"),
            child("ac:2", Class::AcceptanceCriterion, "unmet"),
            child("task:1", Class::Task, "done"),
        ],
        vec![
            KgEdge::new(&intent_id, "ac:1", Predicate::HasAcceptanceCriterion),
            KgEdge::new(&intent_id, "ac:2", Predicate::HasAcceptanceCriterion),
            KgEdge::new(&intent_id, "task:1", Predicate::HasTask),
        ],
    );
    let model = derive(&[], &snap, &BTreeMap::new(), &[], &BTreeMap::new()).unwrap();
    let detail = model.intent("ATOM-1").unwrap().unwrap();

    assert_eq!(detail.intent.criteria, Progress { total: 2, done: 1 });
    assert_eq!(detail.intent.tasks, Progress { total: 1, done: 1 });
    assert_eq!(detail.criteria[0].text, "text of ac:1");
    assert_eq!(detail.criteria[0].verified_by.as_deref(), Some("dana"));
    assert_eq!(
        detail.criteria[0].evidence.as_deref(),
        Some("ran the tests")
    );
}

#[test]
fn filters_by_status_and_reports_an_unknown_intent_as_absent() {
    let model = model(&[]);

    assert_eq!(model.intents(Some("in_progress")).unwrap().len(), 1);
    assert!(model.intents(Some("done")).unwrap().is_empty());
    assert!(model.intent("ATOM-404").unwrap().is_none());
}

#[test]
fn refuses_usage_records_it_cannot_read() {
    let broken = KgNode::new("change:X", Class::Change, "X", "vcs").with_metadata(
        serde_json::json!({ "hash": "X", "ai_usage_state": "recorded", "ai_usage_records": "nope" }),
    );
    let result = derive(
        &[],
        &snapshot(vec![broken], vec![]),
        &BTreeMap::new(),
        &[],
        &BTreeMap::new(),
    );

    assert!(matches!(result, Err(ModelError::UsageRecords { .. })));
}

#[test]
fn only_a_change_a_review_pins_counts_as_reviewed() {
    let detail = model(&[]).intent("ATOM-1").unwrap().unwrap();

    let reviewed: Vec<&str> = detail
        .changes
        .iter()
        .filter(|change| change.reviewed)
        .map(|change| change.hash.as_str())
        .collect();
    assert_eq!(reviewed, ["TURN"]);
}

#[test]
fn the_status_history_says_when_the_current_status_began() {
    let at = |day: u32| Some(Utc.with_ymd_and_hms(2026, 11, day, 10, 0, 0).unwrap());
    let point = |change: &str, day: u32, status: &str| StatusPoint {
        change: change.to_string(),
        at: at(day),
        status: status.to_string(),
    };
    let points = BTreeMap::from([(
        "intents/U1/intent.md".to_string(),
        vec![
            point("FILE", 9, "backlog"),
            point("TURN", 10, "in_progress"),
            point("LATER", 12, "in_progress"),
        ],
    )]);
    let frontmatter = serde_json::json!({ "status": "in_progress" });
    let detail = derive(&[], &linked(), &doc(frontmatter), &[], &points)
        .unwrap()
        .intent("ATOM-1")
        .unwrap()
        .unwrap();

    let history: Vec<(&str, &str)> = detail
        .status_history
        .iter()
        .map(|step| (step.status.as_str(), step.change.as_str()))
        .collect();
    assert_eq!(history, [("backlog", "FILE"), ("in_progress", "TURN")]);
    assert_eq!(detail.intent.status_since, at(10));

    // A status the history does not end in has no known start.
    let done = serde_json::json!({ "status": "done" });
    let summary = &derive(&[], &linked(), &doc(done), &[], &points)
        .unwrap()
        .intents(None)
        .unwrap()[0];
    assert_eq!(summary.status_since, None);
}

/// An agent that edits the intent's file without declaring a plan still
/// shows up as a session that worked on the intent: its turn produced a
/// change linked to it.
#[test]
fn a_session_is_found_through_the_change_its_turn_produced() {
    let intent_id = format!("{PROJECT}:intent:U1");
    let file = KgNode::new("file:intent", Class::File, "intent.md", "vcs")
        .with_metadata(serde_json::json!({ "path": ".vault/intents/U1/intent.md" }));
    let session = KgNode::new("session:s9", Class::Session, "s9", "session_ledger");
    let turn = KgNode::new("turn:0", Class::SessionTurn, "turn", "session_ledger")
        .with_metadata(serde_json::json!({ "created_at": "2026-11-10T10:00:00+00:00" }));
    let blocker = KgNode::new(
        format!("{PROJECT}:intent:U2"),
        Class::FeatureIntent,
        "Other",
        "vault",
    )
    .with_type(Class::WorkIntent)
    .with_metadata(serde_json::json!({ "uid": "U2", "human_key": "ATOM-2", "status": "todo" }));
    let snap = snapshot(
        vec![
            intent("U1", "ATOM-1", "intents/U1/intent.md"),
            blocker,
            file,
            session,
            turn,
            change("EDIT", "2026-11-10T10:05:00+00:00", Some(700_000)),
        ],
        vec![
            KgEdge::new("session:s9", "turn:0", Predicate::HasTurn),
            KgEdge::new("turn:0", "change:EDIT", Predicate::GeneratedChange),
            KgEdge::new("change:EDIT", "file:intent", Predicate::ModifiesFile),
            // No plan edge between the turn and the intent.
            KgEdge::new(
                &intent_id,
                format!("{PROJECT}:intent:U2"),
                Predicate::BlockedBy,
            ),
        ],
    );
    let model = derive(&[], &snap, &BTreeMap::new(), &[], &BTreeMap::new()).unwrap();
    let detail = model.intent("ATOM-1").unwrap().unwrap();

    assert_eq!(detail.sessions.len(), 1);
    assert_eq!(detail.sessions[0].id, "s9");
    assert_eq!(detail.sessions[0].usage.cost_usd_micros, 700_000);
    // The tool and the model are the ones its changes' usage records name.
    assert_eq!(detail.sessions[0].tools, ["CLI: claude-code"]);
    assert_eq!(detail.sessions[0].models, ["opus"]);
    assert_eq!(detail.intent.sessions, 1);
    // A `blockedBy` reference in the intent's body blocks it too.
    assert_eq!(detail.intent.blocked_by, ["ATOM-2"]);
    assert!(detail.intent.blocked);
}

#[test]
fn an_intent_names_its_owner_and_who_recorded_its_changes() {
    // The assignee answers for the intent.
    let summary = &model(&[]).intents(None).unwrap()[0];
    assert_eq!(summary.owner.as_deref(), Some("dana"));
    // Of the linked changes only TURN names an author, and it carries AI
    // usage, so the author is listed with the tool.
    assert_eq!(
        summary.contributors,
        [Contributor {
            name: "Dana".into(),
            agent: Some("CLI: claude-code".into()),
            changes: 1,
        }]
    );

    // With no assignee it is whoever created the intent, without the address.
    let created = serde_json::json!({ "created_by": "Lee Faus <lee@example.test>" });
    let model = derive(&[], &linked(), &doc(created), &[], &BTreeMap::new()).unwrap();
    assert_eq!(
        model.intents(None).unwrap()[0].owner.as_deref(),
        Some("Lee Faus")
    );
}
