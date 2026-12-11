//! One view's workflow, derived from a [`WorkflowSnapshot`]: its changes'
//! AI usage, its intents, and what links them.
//!
//! Everything here is a pure function of the snapshot, the view's change
//! list and the intents' vault entries, so it is tested without a server.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use atomic_core::kg::ontology::Class;
use atomic_repository::WorkflowSnapshot;

use super::delivery::{delivery, Delivery};
use super::facts::{change_facts, intent_facts, ChangeFacts, IntentFacts, Link};
use super::graph::{meta_str, Graph};
use super::history::{since, StatusPoint};
use super::intents::{
    IntentChange, IntentDetail, IntentSession, IntentSummary, Progress, StatusChange,
    UnreadableIntent, ViewState,
};
use super::outcomes::GoalDoc;
use super::usage::{
    spend_of, usage_report, ChangeUsage, IntentLabel, UsageError, UsageRecord, UsageReport,
    UsageState, Window,
};

/// Status of an acceptance criterion that has been met.
const CRITERION_MET: &str = "met";
/// Status of a task that is finished.
const TASK_DONE: &str = "done";
/// Status of an intent (a review intent included) that is finished.
const INTENT_DONE: &str = "done";
/// Statuses in which an intent no longer holds up the intents waiting on it.
const FINISHED: [&str; 2] = ["done", "icebox"];
/// The kind of an intent that reviews another.
const REVIEW_KIND: &str = "review";
/// Statuses in which an intent's work is handed over or finished, so a
/// missing review is something to act on.
const AWAITS_REVIEW: [&str; 2] = ["needs-review", "done"];
/// The review state of an intent with a finished review.
const REVIEWED: &str = "reviewed";
/// An intent's vault entry: its front matter and markdown body.
#[derive(Debug, Clone, Default)]
pub struct VaultDoc {
    pub frontmatter: serde_json::Value,
    pub body: String,
}

/// Everything a view's workflow is derived from.
#[derive(Debug, Clone, Copy)]
pub struct ModelInputs<'a> {
    pub view: &'a str,
    /// The hashes the view's changelog lists.
    pub view_changes: &'a [String],
    pub snapshot: &'a WorkflowSnapshot,
    /// Each intent's vault entry, by vault-relative path.
    pub docs: &'a BTreeMap<String, VaultDoc>,
    /// Hashes of the changes a retained publication review was prepared for.
    pub reviewed: &'a BTreeSet<String>,
    /// The status each intent's file held after the changes that wrote it,
    /// by vault-relative path.
    pub status_points: &'a BTreeMap<String, Vec<StatusPoint>>,
    /// The view's goals, by goal id. Only those marked as business outcomes
    /// are kept.
    pub goals: &'a BTreeMap<String, GoalDoc>,
    /// The identity each attested intent is signed by, by intent uid.
    pub signers: &'a BTreeMap<String, String>,
    /// For a model built from the newest state across views: the view each
    /// intent's file was taken from when it is not `view`, by vault-relative
    /// path.
    pub state_views: &'a BTreeMap<String, String>,
    /// What the vault's files show beside their content.
    pub notes: &'a FileNotes,
}

/// What rendering a model's vault showed about its files, by vault-relative
/// path.
#[derive(Debug, Clone, Default)]
pub struct FileNotes {
    /// Every intent file the vault holds, readable as an intent or not.
    pub intent_files: BTreeSet<String>,
    /// The files the view's changes disagree about, unresolved.
    pub conflicted: BTreeSet<String>,
    /// What other views say an intent is, where they and the view whose
    /// state is shown do not have each other's change.
    pub concurrent: BTreeMap<String, Vec<ViewState>>,
}

static NO_NOTES: FileNotes = FileNotes {
    intent_files: BTreeSet::new(),
    conflicted: BTreeSet::new(),
    concurrent: BTreeMap::new(),
};

impl FileNotes {
    /// Nothing to note: for a model derived from a snapshot alone.
    pub fn none() -> &'static FileNotes {
        &NO_NOTES
    }
}

/// A view's workflow, ready to answer the read API.
#[derive(Debug, Clone)]
pub struct InsightsModel {
    view: String,
    /// Every change the project has pushed, by hash.
    changes: BTreeMap<String, ChangeFacts>,
    /// Hashes of the changes this view lists.
    in_view: BTreeSet<String>,
    /// By uid.
    intents: BTreeMap<String, IntentFacts>,
    /// The goals marked as business outcomes, by goal id.
    goals: BTreeMap<String, GoalDoc>,
    /// Intent files that did not read as an intent, by path.
    unreadable: Vec<UnreadableIntent>,
}

/// The snapshot does not have the shape this module reads.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ModelError {
    #[error("change {change} carries usage records this server cannot read: {reason}")]
    UsageRecords { change: String, reason: String },
    #[error(transparent)]
    Usage(#[from] UsageError),
}

/// The turns one session spent on one intent, as the view's graph has them:
/// the provenance graph of each, in the session's own turn order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionWork {
    /// Hashes of the graphs the repository holds.
    pub graphs: Vec<String>,
    /// Turns whose graph the repository does not hold.
    pub unavailable: u64,
}

impl InsightsModel {
    /// Derive the model of one view.
    pub fn derive(inputs: &ModelInputs<'_>) -> Result<Self, ModelError> {
        let graph = Graph::new(&inputs.snapshot.nodes, &inputs.snapshot.edges);
        let files: BTreeMap<&str, &str> = graph
            .nodes_of(Class::File)
            .filter_map(|node| Some((node.path()?, node.id.as_str())))
            .collect();

        let mut intents = BTreeMap::new();
        let mut serves: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut read: BTreeSet<&str> = BTreeSet::new();
        for node in graph.nodes_of(Class::WorkIntent) {
            read.extend(meta_str(node, "vault_path"));
            let facts = intent_facts(&graph, &files, node, inputs);
            for hash in facts.links.keys() {
                serves
                    .entry(hash.clone())
                    .or_default()
                    .insert(facts.uid.clone());
            }
            intents.insert(facts.uid.clone(), facts);
        }

        let mut changes = BTreeMap::new();
        for node in graph.nodes_of(Class::Change) {
            let Some(hash) = meta_str(node, "hash") else {
                continue;
            };
            let served = serves.remove(hash).unwrap_or_default();
            let reviewed = inputs.reviewed.contains(hash);
            changes.insert(
                hash.to_string(),
                change_facts(&graph, node, hash, served, reviewed)?,
            );
        }

        // An intent file that produced no intent is said, not dropped.
        let unreadable = inputs
            .notes
            .intent_files
            .iter()
            .filter(|path| !read.contains(path.as_str()))
            .map(|path| UnreadableIntent {
                uid: uid_of(path).to_string(),
                path: path.clone(),
                reason: if inputs.notes.conflicted.contains(path) {
                    UNREADABLE_CONFLICT
                } else {
                    UNREADABLE_OTHER
                }
                .to_string(),
            })
            .collect();

        Ok(Self {
            view: inputs.view.to_string(),
            unreadable,
            changes,
            in_view: inputs.view_changes.iter().cloned().collect(),
            intents,
            goals: inputs
                .goals
                .iter()
                .filter(|(_, goal)| goal.is_outcome())
                .map(|(id, goal)| (id.clone(), goal.clone()))
                .collect(),
        })
    }

    /// The outcomes `intent` names, in the order it names them. A goal that
    /// is not marked as an outcome (a work session) is passed over.
    fn outcomes_named<'a>(&'a self, intent: &'a IntentFacts) -> impl Iterator<Item = &'a str> {
        intent
            .goals
            .iter()
            .map(String::as_str)
            .filter(|id| self.goals.contains_key(*id))
    }

    /// The outcome `intent` counts under: the first one it names.
    fn outcome_of<'a>(&'a self, intent: &'a IntentFacts) -> Option<&'a str> {
        self.outcomes_named(intent).next()
    }

    /// The intent files of the view that did not read as an intent. They are
    /// in no list and no count; a caller shows them so the work is not lost
    /// from sight.
    pub fn unreadable_intents(&self) -> &[UnreadableIntent] {
        &self.unreadable
    }

    pub fn view(&self) -> &str {
        &self.view
    }

    /// AI usage of the view's changes inside `window`.
    pub fn usage(&self, window: Window) -> Result<UsageReport, UsageError> {
        let scope: Vec<ChangeUsage> = self
            .in_view
            .iter()
            .map(|hash| match self.changes.get(hash) {
                Some(facts) => facts.usage.clone(),
                // Listed by the view but absent from the graph: say so
                // instead of dropping it from the coverage numbers.
                None => ChangeUsage {
                    hash: hash.clone(),
                    at: None,
                    state: UsageState::Unavailable,
                    records: Vec::new(),
                    intents: BTreeSet::new(),
                },
            })
            .collect();
        usage_report(&self.view, &scope, &self.intent_labels(), window)
    }

    /// AI usage inside `window` of every change the project has pushed, on
    /// any view: the view's own usage plus work still on other views
    /// (drafts, agent sessions). Each record counts once.
    pub fn usage_all_views(&self, window: Window) -> Result<UsageReport, UsageError> {
        let scope: Vec<ChangeUsage> = self
            .changes
            .values()
            .map(|facts| facts.usage.clone())
            .collect();
        usage_report(&self.view, &scope, &self.intent_labels(), window)
    }

    fn intent_labels(&self) -> BTreeMap<String, IntentLabel> {
        self.intents
            .values()
            .map(|intent| {
                (
                    intent.uid.clone(),
                    IntentLabel {
                        key: intent.key.clone(),
                        title: intent.title.clone(),
                    },
                )
            })
            .collect()
    }

    /// What was finished inside `period`, and how many intents were waiting
    /// for review when it began. Reviews are not counted as work.
    pub fn delivery(&self, period: Window) -> Delivery {
        delivery(
            self.intents
                .values()
                .filter(|intent| intent.kind != REVIEW_KIND)
                .map(|intent| (intent.status.as_str(), intent.history.as_slice())),
            period,
        )
    }

    /// The view's intents, by display key. `status` keeps one status only.
    pub fn intents(&self, status: Option<&str>) -> Result<Vec<IntentSummary>, UsageError> {
        self.intents_where(status, None, Window::default())
    }

    /// The view's intents, by display key, keeping one status and/or the
    /// intents that count under one outcome.
    pub fn intents_where(
        &self,
        status: Option<&str>,
        outcome: Option<&str>,
        period: Window,
    ) -> Result<Vec<IntentSummary>, UsageError> {
        let mut rows = self
            .intents
            .values()
            .filter(|intent| status.is_none_or(|wanted| intent.status == wanted))
            .filter(|intent| outcome.is_none_or(|wanted| self.outcome_of(intent) == Some(wanted)))
            .map(|intent| self.summary(intent, period))
            .collect::<Result<Vec<_>, _>>()?;
        rows.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.uid.cmp(&b.uid)));
        Ok(rows)
    }

    /// One session's work on an intent (named by uid or display key): the
    /// provenance graphs of the turns [`IntentSession::turns`] counts, in the
    /// session's own turn order. `None` when the view has no such intent, or
    /// the intent no such session.
    pub fn session_work(&self, intent: &str, session: &str) -> Option<SessionWork> {
        let intent = self
            .intents
            .get(intent)
            .or_else(|| self.intents.values().find(|known| known.key == intent))?;
        intent
            .sessions
            .iter()
            .find(|known| known.id == session)
            .map(|known| SessionWork {
                graphs: known.turn_graphs.values().flatten().cloned().collect(),
                unavailable: known
                    .turn_graphs
                    .values()
                    .filter(|graph| graph.is_none())
                    .count() as u64,
            })
    }

    /// One intent, by uid or display key.
    pub fn intent(&self, id: &str) -> Result<Option<IntentDetail>, UsageError> {
        self.intent_in(id, Window::default())
    }

    /// One intent, with its spend inside `period` as well.
    pub fn intent_in(&self, id: &str, period: Window) -> Result<Option<IntentDetail>, UsageError> {
        let Some(intent) = self
            .intents
            .get(id)
            .or_else(|| self.intents.values().find(|intent| intent.key == id))
        else {
            return Ok(None);
        };

        let mut changes: Vec<IntentChange> = Vec::new();
        for (hash, links) in &intent.links {
            let facts = self.changes.get(hash);
            changes.push(IntentChange {
                hash: hash.clone(),
                message: facts.map(|f| f.message.clone()).unwrap_or_default(),
                recorded_at: facts.and_then(|f| f.usage.at),
                authors: facts.map(|f| f.authors.clone()).unwrap_or_default(),
                links: links.iter().map(|link| link.as_str().to_string()).collect(),
                in_view: self.in_view.contains(hash),
                reviewed: facts.is_some_and(|f| f.reviewed),
                usage: spend_of(facts.map(|f| &f.usage))?,
            });
        }
        // Newest first; a change with no timestamp sorts last.
        changes.sort_by(|a, b| {
            b.recorded_at
                .cmp(&a.recorded_at)
                .then_with(|| a.hash.cmp(&b.hash))
        });

        let sessions = intent
            .sessions
            .iter()
            .map(|session| {
                let dated: Vec<DateTime<Utc>> = session.turns.iter().flatten().copied().collect();
                let made: Vec<&ChangeFacts> = session
                    .changes
                    .iter()
                    .filter_map(|hash| self.changes.get(hash))
                    .collect();
                // Each name once, in name order, whatever order the changes came in.
                let named = |name: fn(&UsageRecord) -> &str| -> Vec<String> {
                    made.iter()
                        .flat_map(|facts| &facts.usage.records)
                        .map(name)
                        .filter(|name| !name.is_empty())
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .map(str::to_string)
                        .collect()
                };
                Ok(IntentSession {
                    id: session.id.clone(),
                    status: session.status.clone(),
                    turns: session.turns.len() as u64,
                    first_turn_at: dated.iter().min().copied(),
                    last_turn_at: dated.iter().max().copied(),
                    changes: session.changes.len() as u64,
                    tools: named(|record| &record.tool),
                    models: named(|record| &record.model),
                    authors: made
                        .iter()
                        .flat_map(|facts| &facts.authors)
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .cloned()
                        .collect(),
                    usage: spend_of(made.iter().map(|facts| &facts.usage))?,
                })
            })
            .collect::<Result<Vec<_>, UsageError>>()?;

        Ok(Some(IntentDetail {
            intent: self.summary(intent, period)?,
            body: intent.body.clone(),
            goals: intent.goals.clone(),
            criteria: intent.criteria.clone(),
            tasks: intent.tasks.clone(),
            status_history: intent
                .history
                .iter()
                .map(|point| StatusChange {
                    status: point.status.clone(),
                    at: point.at,
                    change: point.change.clone(),
                })
                .collect(),
            changes,
            sessions,
        }))
    }

    fn summary(&self, intent: &IntentFacts, period: Window) -> Result<IntentSummary, UsageError> {
        let linked = || {
            intent
                .links
                .keys()
                .filter_map(|hash| self.changes.get(hash))
        };
        let recorded: Vec<DateTime<Utc>> = intent
            .links
            .iter()
            .filter(|(_, links)| links.contains(&Link::Recorded))
            .filter_map(|(hash, _)| self.changes.get(hash)?.usage.at)
            .collect();
        let reviews = self.reviews_of(intent);
        Ok(IntentSummary {
            uid: intent.uid.clone(),
            key: intent.key.clone(),
            title: intent.title.clone(),
            status: intent.status.clone(),
            kind: intent.kind.clone(),
            priority: intent.priority.clone(),
            assignee: intent.assignee.clone(),
            created_by: intent.created_by.clone(),
            owner: intent
                .assignee
                .as_deref()
                .or(intent.created_by.as_deref())
                .map(display_name),
            contributors: self.contributors_of(intent),
            labels: intent.labels.clone(),
            blocked_by: intent.blocked_by.clone(),
            blocked: intent.blocked_by.iter().any(|key| {
                self.intents
                    .values()
                    .find(|other| &other.key == key || &other.uid == key)
                    .is_none_or(|other| !FINISHED.contains(&other.status.as_str()))
            }),
            outcome: self.outcome_of(intent).map(str::to_string),
            signed_by: intent.signed_by.clone(),
            state_from_view: intent.state_view.clone(),
            concurrent_states: intent.concurrent.clone(),
            conflicted: intent.conflicted,
            review: review_state(&reviews).to_string(),
            reviews,
            view: intent.view.clone(),
            first_recorded_at: recorded.iter().min().copied(),
            last_recorded_at: recorded.iter().max().copied(),
            status_since: since(&intent.history, &intent.status),
            criteria: Progress {
                total: intent.criteria.len() as u64,
                done: count(&intent.criteria, |c| {
                    c.status.as_deref() == Some(CRITERION_MET)
                }),
            },
            tasks: Progress {
                total: intent.tasks.len() as u64,
                done: count(&intent.tasks, |t| t.status.as_deref() == Some(TASK_DONE)),
            },
            changes: intent.links.len() as u64,
            reviewed_changes: linked().filter(|facts| facts.reviewed).count() as u64,
            sessions: intent.sessions.len() as u64,
            usage: spend_of(linked().map(|facts| &facts.usage))?,
            usage_in_period: self.spend_of_intents(&[intent], period)?,
        })
    }
}

const UNREADABLE_CONFLICT: &str = "conflict";
const UNREADABLE_OTHER: &str = "unreadable";

/// The uid an intent file's path names (`intents/<uid>/intent.md`).
fn uid_of(path: &str) -> &str {
    path.strip_prefix("intents/")
        .and_then(|rest| rest.strip_suffix("/intent.md"))
        .unwrap_or(path)
}

/// A person's name without the address that may follow it (`Dana <d@x>`).
fn display_name(who: &str) -> String {
    who.split('<').next().unwrap_or(who).trim().to_string()
}

fn count<T>(items: &[T], keep: impl Fn(&T) -> bool) -> u64 {
    items.iter().filter(|item| keep(item)).count() as u64
}

#[path = "model_outcomes.rs"]
mod outcomes_impl;
use outcomes_impl::review_state;

#[cfg(test)]
#[path = "model_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "model_outcome_tests.rs"]
mod outcome_tests;

#[cfg(test)]
#[path = "model_partition_tests.rs"]
mod partition_tests;
