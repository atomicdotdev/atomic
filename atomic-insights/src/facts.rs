//! What one snapshot says about each change and each intent, before it is
//! shaped into a response.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use atomic_core::kg::iri;
use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::KgNode;

use super::graph::{is_a, meta_str, Graph};
use super::history::{transitions, StatusPoint};
use super::intents::{Criterion, Task, ViewState};
use super::model::{ModelError, ModelInputs};
use super::usage::{ChangeUsage, UsageRecord, UsageState};

/// The kind an intent has when its front matter names none.
const DEFAULT_KIND: &str = "feature";

/// Why a change counts as evidence for an intent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Link {
    /// A session turn planned against the intent produced the change.
    Session,
    /// The intent's front matter declares the change as its implementation.
    Declared,
    /// The change edits the intent's own file.
    Recorded,
}

impl Link {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Link::Session => "session",
            Link::Declared => "declared",
            Link::Recorded => "recorded",
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct ChangeFacts {
    pub(super) usage: ChangeUsage,
    pub(super) message: String,
    pub(super) authors: Vec<String>,
    pub(super) reviewed: bool,
}

/// What a provenance graph's name in the knowledge graph opens with; its
/// hash follows.
const PROVENANCE_IRI_PREFIX: &str = "urn:atomic:provenance:blake3-256:";

#[derive(Debug, Clone)]
pub(super) struct SessionFacts {
    pub(super) id: String,
    pub(super) status: Option<String>,
    pub(super) turns: Vec<Option<DateTime<Utc>>>,
    pub(super) changes: BTreeSet<String>,
    /// The provenance graph each of those turns was recorded as, in the
    /// session's own turn order (a turn's number, then its id): the graph's
    /// hash, or `None` for a turn whose graph the repository does not hold.
    pub(super) turn_graphs: BTreeMap<(u64, String), Option<String>>,
}

#[derive(Debug, Clone)]
pub(super) struct IntentFacts {
    pub(super) uid: String,
    pub(super) key: String,
    pub(super) title: String,
    pub(super) status: String,
    pub(super) kind: String,
    pub(super) priority: Option<String>,
    pub(super) assignee: Option<String>,
    pub(super) created_by: Option<String>,
    pub(super) labels: Vec<String>,
    pub(super) blocked_by: Vec<String>,
    pub(super) goals: Vec<String>,
    pub(super) view: Option<String>,
    pub(super) body: String,
    pub(super) criteria: Vec<Criterion>,
    pub(super) tasks: Vec<Task>,
    /// Change hash → why it is evidence for this intent.
    pub(super) links: BTreeMap<String, BTreeSet<Link>>,
    pub(super) sessions: Vec<SessionFacts>,
    /// Each time the status became something else, oldest first.
    pub(super) history: Vec<StatusPoint>,
    /// Uids of the review intents that review this one.
    pub(super) reviewed_by: Vec<String>,
    /// The identity that signed the intent, when it is attested.
    pub(super) signed_by: Option<String>,
    /// The view the intent's shown state was read from, when it is not the
    /// requested one.
    pub(super) state_view: Option<String>,
    /// What other views say the intent is; see `FileNotes::concurrent`.
    pub(super) concurrent: Vec<ViewState>,
    /// Whether the view's changes disagree about the intent's file.
    pub(super) conflicted: bool,
}

pub(super) fn change_facts(
    graph: &Graph<'_>,
    node: &KgNode,
    hash: &str,
    intents: BTreeSet<String>,
    reviewed: bool,
) -> Result<ChangeFacts, ModelError> {
    let metadata = node.metadata.as_ref();
    let state = match meta_str(node, "ai_usage_state") {
        Some("recorded") => UsageState::Recorded,
        Some("not_recorded") => UsageState::NotRecorded,
        _ => UsageState::Unavailable,
    };
    let records: Vec<UsageRecord> = match metadata.and_then(|m| m.get("ai_usage_records")) {
        Some(value) if !value.is_null() => {
            serde_json::from_value(value.clone()).map_err(|error| ModelError::UsageRecords {
                change: hash.to_string(),
                reason: error.to_string(),
            })?
        }
        _ => Vec::new(),
    };
    Ok(ChangeFacts {
        usage: ChangeUsage {
            hash: hash.to_string(),
            at: meta_str(node, "created_at").and_then(parse_time),
            state,
            records,
            intents,
        },
        message: node.summary.clone().unwrap_or_default(),
        authors: labels(graph, graph.targets(&node.id, Predicate::AuthoredBy)),
        reviewed,
    })
}

pub(super) fn intent_facts<'a>(
    graph: &Graph<'a>,
    files: &BTreeMap<&str, &str>,
    node: &KgNode,
    inputs: &ModelInputs<'_>,
) -> IntentFacts {
    let id = node.id.as_str();
    let vault_path = meta_str(node, "vault_path").unwrap_or_default();
    let doc = inputs.docs.get(vault_path).cloned().unwrap_or_default();
    let front = |key: &str| {
        doc.frontmatter
            .get(key)
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    // A list is written as a YAML list or as one comma-separated string.
    let front_list = |key: &str| -> Vec<String> {
        match doc.frontmatter.get(key) {
            Some(serde_json::Value::Array(items)) => items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
            Some(serde_json::Value::String(items)) => items
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    };

    let uid = meta_str(node, "uid")
        .map(str::to_string)
        .or_else(|| iri::parse_intent(id).ok().map(|(_, uid)| uid))
        .unwrap_or_else(|| id.to_string());

    // The turns planned against this intent, from either side of the edge.
    let turns: BTreeSet<&str> = graph
        .sources(id, Predicate::HasPlan)
        .iter()
        .chain(graph.targets(id, Predicate::GovernsTurn))
        .copied()
        .collect();

    let mut links: BTreeMap<String, BTreeSet<Link>> = BTreeMap::new();
    let mut linked_changes: BTreeSet<&str> = BTreeSet::new();
    let mut link = |change_id: &'a str, why: Link| {
        if let Some(hash) = graph.node(change_id).and_then(|n| meta_str(n, "hash")) {
            links.entry(hash.to_string()).or_default().insert(why);
            linked_changes.insert(change_id);
        }
    };
    for change in graph.sources(id, Predicate::Implements) {
        link(change, Link::Session);
    }
    for turn in &turns {
        for change in graph.targets(turn, Predicate::GeneratedChange) {
            link(change, Link::Session);
        }
    }
    for change in graph.targets(id, Predicate::DeclaresImplementation) {
        link(change, Link::Declared);
    }
    if let Some(file) = files.get(format!(".vault/{vault_path}").as_str()) {
        for change in graph.sources(file, Predicate::ModifiesFile) {
            link(change, Link::Recorded);
        }
    }

    // The sessions that worked on the intent: those with a turn planned
    // against it, and those whose turn produced a change linked to it (an
    // agent that edits the intent's file without declaring a plan).
    let working_turns: BTreeSet<&str> = turns
        .iter()
        .copied()
        .chain(
            linked_changes
                .iter()
                .flat_map(|change| graph.sources(change, Predicate::GeneratedChange))
                .copied(),
        )
        .collect();
    let mut sessions: BTreeMap<String, SessionFacts> = BTreeMap::new();
    for turn in &working_turns {
        let Some(session) = graph
            .sources(turn, Predicate::HasTurn)
            .first()
            .and_then(|session| graph.node(session))
        else {
            continue;
        };
        let facts = sessions
            .entry(session.id.clone())
            .or_insert_with(|| SessionFacts {
                id: session.label.clone(),
                status: meta_str(session, "status").map(str::to_string),
                turns: Vec::new(),
                changes: BTreeSet::new(),
                turn_graphs: BTreeMap::new(),
            });
        // The ledger numbers a session's turns in its canonical order (a turn
        // after the one it continues); a turn is explained by its graph only
        // when the repository holds that graph.
        let number = iri::parse_turn(turn).map_or(u64::MAX, |(_, _, number)| u64::from(number));
        let explained_by = graph
            .targets(turn, Predicate::TurnExplainedBy)
            .first()
            .and_then(|id| id.strip_prefix(PROVENANCE_IRI_PREFIX))
            .map(str::to_string);
        facts
            .turn_graphs
            .insert((number, (*turn).to_string()), explained_by);
        facts.turns.push(
            graph
                .node(turn)
                .and_then(|n| meta_str(n, "created_at"))
                .and_then(parse_time),
        );
        for change in graph.targets(turn, Predicate::GeneratedChange) {
            if let Some(hash) = graph.node(change).and_then(|n| meta_str(n, "hash")) {
                facts.changes.insert(hash.to_string());
            }
        }
    }

    let kind = front("kind").unwrap_or_else(|| {
        if is_a(node, Class::BugIntent) {
            "bug".to_string()
        } else if is_a(node, Class::ReviewIntent) {
            "review".to_string()
        } else {
            DEFAULT_KIND.to_string()
        }
    });

    let signed_by = inputs.signers.get(&uid).cloned();

    IntentFacts {
        key: meta_str(node, "human_key")
            .map(str::to_string)
            .or_else(|| front("id"))
            .unwrap_or_else(|| uid.clone()),
        uid,
        title: front("title").unwrap_or_else(|| node.label.clone()),
        status: front("status")
            .or_else(|| meta_str(node, "status").map(str::to_string))
            .unwrap_or_default(),
        kind,
        priority: front("priority").or_else(|| meta_str(node, "priority").map(str::to_string)),
        assignee: front("assignee"),
        created_by: front("created_by"),
        labels: labels(graph, graph.targets(id, Predicate::HasLabel)),
        blocked_by: front_list("blocked_by")
            .into_iter()
            .chain(
                graph
                    .targets(id, Predicate::BlockedBy)
                    .iter()
                    .filter_map(|blocker| graph.node(blocker))
                    .filter_map(|blocker| {
                        meta_str(blocker, "human_key")
                            .or_else(|| meta_str(blocker, "uid"))
                            .map(str::to_string)
                    }),
            )
            .collect::<BTreeSet<String>>()
            .into_iter()
            .collect(),
        goals: front_list("goals"),
        view: front("view"),
        body: doc.body,
        criteria: graph
            .targets(id, Predicate::HasAcceptanceCriterion)
            .iter()
            .filter_map(|child| graph.node(child))
            .map(|child| Criterion {
                id: child_id(child),
                text: child.label.clone(),
                status: meta_str(child, "status").map(str::to_string),
                verified_by: meta_str(child, "verifiedBy").map(str::to_string),
                evidence: meta_str(child, "evidence").map(str::to_string),
            })
            .collect(),
        tasks: graph
            .targets(id, Predicate::HasTask)
            .iter()
            .filter_map(|child| graph.node(child))
            .map(|child| Task {
                id: child_id(child),
                text: child.label.clone(),
                status: meta_str(child, "status").map(str::to_string),
            })
            .collect(),
        links,
        sessions: sessions.into_values().collect(),
        signed_by,
        state_view: inputs.state_views.get(vault_path).cloned(),
        concurrent: inputs
            .notes
            .concurrent
            .get(vault_path)
            .cloned()
            .unwrap_or_default(),
        conflicted: inputs.notes.conflicted.contains(vault_path),
        reviewed_by: graph
            .sources(id, Predicate::Reviews)
            .iter()
            .filter_map(|review| graph.node(review))
            .filter_map(|review| {
                meta_str(review, "uid")
                    .map(str::to_string)
                    .or_else(|| iri::parse_intent(&review.id).ok().map(|(_, uid)| uid))
            })
            .collect(),
        history: inputs
            .status_points
            .get(vault_path)
            .map(|points| transitions(points))
            .unwrap_or_default(),
    }
}

/// The short id of a criterion or task (`AC-1`), not its full IRI.
fn child_id(node: &KgNode) -> String {
    iri::parse_child(&node.id)
        .map(|(_, _, _, child)| child)
        .unwrap_or_else(|_| node.id.clone())
}

/// Labels of the nodes `ids` name, sorted and without repeats.
fn labels(graph: &Graph<'_>, ids: &[&str]) -> Vec<String> {
    let found: BTreeSet<String> = ids
        .iter()
        .filter_map(|id| graph.node(id))
        .map(|node| node.label.clone())
        .collect();
    found.into_iter().collect()
}

fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|at| at.with_timezone(&Utc))
}
