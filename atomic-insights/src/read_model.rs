//! A view's workflow built on demand: its intents, sessions, reviews and AI
//! usage, derived from what the repository already holds.
//!
//! A project's vault (`.vault/**/*.md`: intents, goals, memories, reviews)
//! is tracked content, so it is part of the view's files; session turns are
//! provenance graphs. Building a view's workflow is three steps, the same
//! for a repository someone works in and for a server's copy of one:
//!
//! 1. render the view's `.vault/` files from the graph (no working copy),
//! 2. derive the knowledge graph from those files in memory
//!    (`Repository::workflow_snapshot_of_vault_entries`), and
//! 3. read one consistent [`WorkflowSnapshot`] of it.
//!
//! Nothing is written: the vault tables and the stored graph are neither
//! read nor changed.
//!
//! Two things are read beside the graph: recorded publication reviews
//! ([`reviews`](super::reviews)), and the status each intent's file held
//! after the changes that wrote it ([`history`](super::history)).

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::pristine::VaultEntry;
use atomic_core::types::{Base32, Hash};
use atomic_repository::history::HistoryOptions;
use atomic_repository::{vault_entry_for_file, Repository, ViewEntryKind, WorkflowSnapshot};

use super::graph::{is_a, meta_str, Graph};
use super::history::StatusPoint;
use super::intents::ViewState;
use super::latest::{latest_vault_files, Latest};
use super::model::{FileNotes, InsightsModel, ModelError, ModelInputs, VaultDoc};
use super::outcomes::{conditions_of, ticked_since, ChecklistPoint, GoalDoc};
use super::reviews::split_reviews;
use super::vault_file::{scalar, split_front_matter};

/// Where goals live inside a vault, and the file each goal directory holds.
const GOALS_PREFIX: &str = "goals/";
const GOAL_FILE: &str = "/_goal.md";
/// Where signed intents live inside a vault.
const ATTESTATIONS_PREFIX: &str = "attestations/";
/// How a signed intent names itself.
const INTENT_URN: &str = "urn:atomic:intent:";

/// The front-matter key an intent keeps its status under.
const STATUS_KEY: &str = "status";

/// Where a project's vault lives inside a view.
pub const VAULT_PREFIX: &str = ".vault/";

/// One view's vault files, keyed by vault-relative path.
pub type VaultFiles = BTreeMap<String, String>;

/// The markdown files under `.vault/` as a checkout of `view` would write
/// them. Rendered from the graph; no working copy is touched.
pub fn view_vault_files(repo: &Repository, view: &str) -> Result<VaultFiles, String> {
    Ok(view_vault(repo, view)?.files)
}

/// A view's vault as a checkout of the view renders it.
#[derive(Debug, Clone, Default)]
pub struct RenderedVault {
    pub files: VaultFiles,
    /// The files the renderer reports as conflicted: changes in the view
    /// disagree about them and nobody has resolved it.
    pub conflicted: BTreeSet<String>,
}

/// The vault of `view` with what the renderer says about each file.
pub fn view_vault(repo: &Repository, view: &str) -> Result<RenderedVault, String> {
    let mut vault = RenderedVault::default();
    repo.materialize_view_entries::<()>(view, |entry| {
        if entry.kind == ViewEntryKind::File {
            if let Some(rel) = entry.path.strip_prefix(VAULT_PREFIX) {
                if rel.ends_with(".md") {
                    if entry.conflict_marker_line.is_some() {
                        vault.conflicted.insert(rel.to_string());
                    }
                    vault.files.insert(
                        rel.to_string(),
                        String::from_utf8_lossy(&entry.content).into_owned(),
                    );
                }
            }
        }
        Ok(())
    })
    .map_err(|e| format!("render view {view}: {e}"))?
    .map_err(|()| format!("render view {view}: interrupted"))?;
    Ok(vault)
}

/// Where intent files live inside a vault, and the file each intent has.
const INTENTS_PREFIX: &str = "intents/";
const INTENT_FILE: &str = "/intent.md";

/// Whether `path` (vault-relative) is an intent's own file.
fn is_intent_file(path: &str) -> bool {
    path.strip_prefix(INTENTS_PREFIX)
        .and_then(|rest| rest.strip_suffix(INTENT_FILE))
        .is_some_and(|uid| !uid.is_empty() && !uid.contains('/'))
}

/// The status a vault file's front matter states, if any.
fn stated_status(content: &str) -> Option<String> {
    let (front_matter, _) = split_front_matter(content);
    scalar(front_matter, STATUS_KEY).map(str::to_string)
}

/// What the files of a model's vault show beside their content.
fn file_notes(latest: &Latest) -> FileNotes {
    FileNotes {
        intent_files: latest
            .files
            .keys()
            .filter(|path| is_intent_file(path))
            .cloned()
            .collect(),
        conflicted: latest.conflicted.clone(),
        concurrent: latest
            .concurrent
            .iter()
            .map(|(path, views)| {
                let states = views
                    .iter()
                    .map(|beside| ViewState {
                        view: beside.view.clone(),
                        status: beside.content.as_deref().and_then(stated_status),
                        ahead: beside.ahead,
                    })
                    .collect();
                (path.clone(), states)
            })
            .collect(),
    }
}

/// One view's vault as the library reads it: each file's entry, by
/// vault-relative path.
pub type Vault = BTreeMap<String, VaultEntry>;

/// Parse `files` the way recording them into a vault would. Nothing is
/// stored: the server keeps no vault of its own, so none of a working vault's
/// edit rules run and no text is indexed or embedded.
pub fn vault_of(files: &VaultFiles) -> Vault {
    // Entries carry a stamp; the files do not say when they were written
    // (the changes that wrote them do), so one stamp serves the whole build.
    let at = Utc::now().to_rfc3339();
    files
        .iter()
        .map(|(path, content)| (path.clone(), vault_entry_for_file(path, content, &at)))
        .collect()
}

/// The workflow snapshot of `vault`, derived in memory from it: the graph is
/// derived and read back, and nothing in the repository is written. Safe
/// behind a read-only request, on a server's read-model and on a repository
/// someone is working in alike.
pub fn rebuild_snapshot(repo: &Repository, vault: &Vault) -> Result<WorkflowSnapshot, String> {
    let entries: Vec<(String, VaultEntry)> = vault
        .iter()
        .map(|(path, entry)| (path.clone(), entry.clone()))
        .collect();
    repo.workflow_snapshot_of_vault_entries(&entries)
        .map_err(|e| format!("derive graph: {e}"))
}

/// The status each intent's file held after every change of `view` that
/// wrote it, by vault-relative path, in the order the view applies those
/// changes (its parents' first).
///
/// An intent whose file one change wrote needs no look back: that change
/// left it in the status `docs` shows. Otherwise the file is rendered as of
/// each change. An intent whose past cannot be rendered (a path that was in
/// conflict at some point, say) gets no history rather than a partial one.
pub fn status_points(
    repo: &Repository,
    view: &str,
    snapshot: &WorkflowSnapshot,
    docs: &BTreeMap<String, VaultDoc>,
    sources: &BTreeMap<String, String>,
) -> Result<BTreeMap<String, Vec<StatusPoint>>, String> {
    // A file taken from another view has its history on that view.
    let mut applied_on: BTreeMap<&str, BTreeMap<String, usize>> = BTreeMap::new();
    for on in sources.values().map(String::as_str).chain([view]) {
        if applied_on.contains_key(on) {
            continue;
        }
        let applied = repo
            .effective_history(Some(on))
            .map_err(|e| format!("read effective history of {on}: {e}"))?
            .iter()
            .enumerate()
            .map(|(position, entry)| (entry.hash.to_base32(), position))
            .collect();
        applied_on.insert(on, applied);
    }
    let graph = Graph::new(&snapshot.nodes, &snapshot.edges);
    let files: BTreeMap<&str, &str> = graph
        .nodes_of(Class::File)
        .filter_map(|node| Some((node.path()?, node.id.as_str())))
        .collect();

    let mut by_intent = BTreeMap::new();
    for (path, doc) in docs {
        let view = sources.get(path).map_or(view, String::as_str);
        let applied = &applied_on[view];
        let file_path = format!("{VAULT_PREFIX}{path}");
        let Some(file) = files.get(file_path.as_str()) else {
            continue;
        };
        let writers = writers(&graph, file, applied);

        let current = doc.frontmatter.get(STATUS_KEY).and_then(|v| v.as_str());
        let points: Result<Vec<Option<StatusPoint>>, String> = writers
            .iter()
            .map(|writer| {
                let status = match (writers.len(), current) {
                    (1, Some(current)) => Some(current.to_string()),
                    _ => status_after(repo, view, &file_path, writer.hash)?,
                };
                Ok(status.map(|status| StatusPoint {
                    change: writer.hash.to_string(),
                    at: writer.at,
                    status,
                }))
            })
            .collect();
        match points {
            Ok(points) => {
                by_intent.insert(path.clone(), points.into_iter().flatten().collect());
            }
            Err(reason) => {
                tracing::warn!(view, path, reason, "no status history for an intent");
            }
        }
    }
    Ok(by_intent)
}

/// One change that wrote a file.
struct Writer<'a> {
    /// The change's node in the graph.
    id: &'a str,
    hash: &'a str,
    /// When the change was recorded (its header timestamp).
    at: Option<DateTime<Utc>>,
}

/// The changes that wrote `file`, in the order the view applied them. A
/// change the view does not show is left out.
fn writers<'a>(
    graph: &Graph<'a>,
    file: &str,
    applied: &BTreeMap<String, usize>,
) -> Vec<Writer<'a>> {
    let mut found: Vec<(usize, Writer<'a>)> = graph
        .sources(file, Predicate::ModifiesFile)
        .iter()
        .filter_map(|change| graph.node(change))
        .filter_map(|change| {
            let hash = meta_str(change, "hash")?;
            let at = meta_str(change, "created_at")
                .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                .map(|at| at.with_timezone(&Utc));
            let id = change.id.as_str();
            Some((*applied.get(hash)?, Writer { id, hash, at }))
        })
        .collect();
    found.sort_by(|a, b| (a.0, a.1.hash).cmp(&(b.0, b.1.hash)));
    found.into_iter().map(|(_, writer)| writer).collect()
}

/// What `file` held on `view` once `change` had been applied; `None` when
/// the view does not show that change or the file was not there then.
fn content_after(
    repo: &Repository,
    view: &str,
    file: &str,
    change: &str,
) -> Result<Option<String>, String> {
    let hash = Hash::from_base32(change.as_bytes())
        .ok_or_else(|| format!("change {change} is not a valid hash"))?;
    let bytes = repo
        .get_file_content_after_change_on_view(file, &hash, view)
        .map_err(|e| format!("read {file} as of {change}: {e}"))?;
    Ok(bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
}

/// The status `file` held on `view` once `change` had been applied; `None`
/// when the view does not show that change or the file had no status then.
fn status_after(
    repo: &Repository,
    view: &str,
    file: &str,
    change: &str,
) -> Result<Option<String>, String> {
    Ok(
        content_after(repo, view, file, change)?.and_then(|content| {
            let (front_matter, _) = split_front_matter(&content);
            scalar(front_matter, STATUS_KEY).map(str::to_string)
        }),
    )
}

/// `goals` with each outcome's ticked conditions dated from the changes
/// that wrote the outcome's file: when the tick was recorded, and by whom.
///
/// An outcome whose past cannot be read keeps its conditions undated rather
/// than half-dated.
fn dated_goals(
    repo: &Repository,
    view: &str,
    snapshot: &WorkflowSnapshot,
    goals: BTreeMap<String, GoalDoc>,
) -> Result<BTreeMap<String, GoalDoc>, String> {
    let ticked = |goal: &GoalDoc| goal.is_outcome() && goal.conditions.iter().any(|c| c.met);
    if !goals.values().any(ticked) {
        return Ok(goals);
    }
    let applied: BTreeMap<String, usize> = repo
        .effective_history(Some(view))
        .map_err(|e| format!("read effective history of {view}: {e}"))?
        .iter()
        .enumerate()
        .map(|(position, entry)| (entry.hash.to_base32(), position))
        .collect();
    let graph = Graph::new(&snapshot.nodes, &snapshot.edges);
    let files: BTreeMap<&str, &str> = graph
        .nodes_of(Class::File)
        .filter_map(|node| Some((node.path()?, node.id.as_str())))
        .collect();

    Ok(goals
        .into_iter()
        .map(|(id, goal)| {
            let file_path = format!("{VAULT_PREFIX}{GOALS_PREFIX}{id}{GOAL_FILE}");
            let Some(file) = files.get(file_path.as_str()).filter(|_| ticked(&goal)) else {
                return (id, goal);
            };
            let points: Result<Vec<ChecklistPoint>, String> = writers(&graph, file, &applied)
                .iter()
                .map(|writer| {
                    let content = content_after(repo, view, &file_path, writer.hash)?;
                    let conditions = content
                        .map(|content| conditions_of(split_front_matter(&content).1))
                        .unwrap_or_default();
                    let by = graph
                        .targets(writer.id, Predicate::AuthoredBy)
                        .iter()
                        .filter_map(|author| graph.node(author))
                        .map(|author| author.label.clone())
                        .min();
                    Ok(ChecklistPoint {
                        at: writer.at,
                        by,
                        conditions,
                    })
                })
                .collect();
            match points {
                Ok(points) => {
                    let conditions = ticked_since(&goal.conditions, &points);
                    (id, GoalDoc { conditions, ..goal })
                }
                Err(reason) => {
                    tracing::warn!(view, outcome = id, reason, "no history for an outcome");
                    (id, goal)
                }
            }
        })
        .collect())
}

/// The vault's goals (`goals/<id>/_goal.md`), by goal id.
fn goal_docs(vault: &Vault) -> BTreeMap<String, GoalDoc> {
    let mut goals = BTreeMap::new();
    for (path, entry) in vault {
        let Some(id) = path
            .strip_prefix(GOALS_PREFIX)
            .and_then(|rest| rest.strip_suffix(GOAL_FILE))
            .filter(|id| !id.is_empty() && !id.contains('/'))
        else {
            continue;
        };
        let frontmatter =
            serde_json::from_str(&entry.frontmatter_json).unwrap_or(serde_json::Value::Null);
        goals.insert(
            id.to_string(),
            GoalDoc::read(&frontmatter, &String::from_utf8_lossy(&entry.content_bytes)),
        );
    }
    goals
}

/// Who signed each attested intent, by intent uid.
///
/// `atomic intent attest` stores the signed intent as
/// `attestations/<key>/attested.md`: front matter naming the intent, and a
/// JSON body whose `attributedTo` is the signer's DID. The server reads the
/// claim; it has no keys to verify the signature with.
fn intent_signers(vault: &Vault) -> BTreeMap<String, String> {
    let mut signers = BTreeMap::new();
    for (_, entry) in vault
        .iter()
        .filter(|(path, _)| path.starts_with(ATTESTATIONS_PREFIX))
    {
        let field = |json: &[u8], key: &str| {
            serde_json::from_slice::<serde_json::Value>(json)
                .ok()?
                .get(key)?
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let Some(signer) = field(&entry.content_bytes, "attributedTo") else {
            continue;
        };
        // The front matter names the intent as the signer typed it (a uid or
        // a display key); the signed body always carries the uid.
        let named = field(entry.frontmatter_json.as_bytes(), "intentId");
        let uid = field(&entry.content_bytes, "@id")
            .and_then(|id| id.strip_prefix(INTENT_URN).map(str::to_string));
        for intent in named.into_iter().chain(uid) {
            signers.insert(intent, signer.clone());
        }
    }
    signers
}

/// Why a view's workflow could not be built.
#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("view not found: {0}")]
    ViewNotFound(String),
    #[error("{0}")]
    Repository(String),
    #[error(transparent)]
    Model(#[from] ModelError),
}

/// A stable identity for everything a view's workflow is derived from: each
/// view's change set and the provenance graphs the project has pushed. Equal
/// stamps mean an already-built model is still current.
pub fn stamp(repo: &Repository, provenance_keys: &[String]) -> Result<String, BuildError> {
    let mut views = repo
        .list_views()
        .map_err(|e| BuildError::Repository(format!("list views: {e}")))?;
    views.sort();
    let mut bytes = Vec::new();
    for view in &views {
        let set_id = repo
            .view_set_id(view)
            .map_err(|e| BuildError::Repository(format!("view identity {view}: {e}")))?;
        bytes.extend_from_slice(view.as_bytes());
        bytes.push(0);
        bytes.extend_from_slice(set_id.to_base32().as_bytes());
        bytes.push(0);
    }
    let mut keys: Vec<&String> = provenance_keys.iter().collect();
    keys.sort();
    for key in keys {
        bytes.extend_from_slice(key.as_bytes());
        bytes.push(0);
    }
    Ok(Hash::of(&bytes).to_base32())
}

/// Build the workflow of `view` from a materialized repository.
///
/// Reads only: the view's graph is derived in memory and nothing is written.
/// `include_inherited` widens a draft view's change list to the changes it
/// inherits from its parents.
pub fn build_model(
    repo: &Repository,
    view: &str,
    include_inherited: bool,
) -> Result<InsightsModel, BuildError> {
    build(repo, view, include_inherited, false)
}

/// Like [`build_model`], but each vault file — an intent, a goal, a review —
/// is read as the view that wrote it last has it (see [`latest`]), so work
/// that is not merged into `view` yet shows its real state.
///
/// [`latest`]: super::latest
pub fn build_model_all_views(repo: &Repository, view: &str) -> Result<InsightsModel, BuildError> {
    build(repo, view, false, true)
}

fn build(
    repo: &Repository,
    view: &str,
    include_inherited: bool,
    all_views: bool,
) -> Result<InsightsModel, BuildError> {
    let exists = repo
        .view_exists(view)
        .map_err(|e| BuildError::Repository(format!("look up view {view}: {e}")))?;
    if !exists {
        return Err(BuildError::ViewNotFound(view.to_string()));
    }

    let started = std::time::Instant::now();
    let base = view_vault(repo, view).map_err(BuildError::Repository)?;
    let (files, reviews) = split_reviews(base.files.clone());
    let rendered = started.elapsed();
    for (path, reason) in &reviews.unreadable {
        tracing::warn!(
            view,
            path,
            reason,
            "skipping a publication review that cannot be read"
        );
    }
    let vault = vault_of(&files);
    let parsed = started.elapsed();
    let snapshot = rebuild_snapshot(repo, &vault).map_err(BuildError::Repository)?;

    // The first graph says which change wrote which file; with that, take
    // the files other views hold a newer version of and derive the graph
    // again.
    let latest = if all_views {
        latest_vault_files(repo, view, &base, &snapshot).map_err(BuildError::Repository)?
    } else {
        Latest::of_view(base)
    };
    let notes = file_notes(&latest);
    let (snapshot, reviews, vault) = if latest.sources.is_empty() {
        (snapshot, reviews, vault)
    } else {
        let (files, reviews) = split_reviews(latest.files.clone());
        let vault = vault_of(&files);
        (
            rebuild_snapshot(repo, &vault).map_err(BuildError::Repository)?,
            reviews,
            vault,
        )
    };
    let rebuilt = started.elapsed();

    let view_changes: Vec<String> = repo
        .log(
            HistoryOptions::default()
                .view(view)
                .include_inherited(include_inherited),
        )
        .map_err(|e| BuildError::Repository(format!("read history of {view}: {e}")))?
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();

    let mut docs = BTreeMap::new();
    for node in snapshot
        .nodes
        .iter()
        .filter(|node| is_a(node, Class::WorkIntent))
    {
        let Some(path) = meta_str(node, "vault_path") else {
            continue;
        };
        if let Some(entry) = vault.get(path) {
            docs.insert(
                path.to_string(),
                VaultDoc {
                    frontmatter: serde_json::from_str(&entry.frontmatter_json)
                        .unwrap_or(serde_json::Value::Null),
                    body: String::from_utf8_lossy(&entry.content_bytes).into_owned(),
                },
            );
        }
    }

    let status_points = status_points(repo, view, &snapshot, &docs, &latest.sources)
        .map_err(BuildError::Repository)?;
    tracing::debug!(
        view,
        vault_files = files.len(),
        render_ms = rendered.as_millis() as u64,
        parse_ms = (parsed - rendered).as_millis() as u64,
        graph_ms = (rebuilt - parsed).as_millis() as u64,
        history_ms = (started.elapsed() - rebuilt).as_millis() as u64,
        "built a view's workflow"
    );

    let goals =
        dated_goals(repo, view, &snapshot, goal_docs(&vault)).map_err(BuildError::Repository)?;
    let signers = intent_signers(&vault);

    Ok(InsightsModel::derive(&ModelInputs {
        view,
        view_changes: &view_changes,
        snapshot: &snapshot,
        docs: &docs,
        reviewed: &reviews.changes,
        status_points: &status_points,
        goals: &goals,
        signers: &signers,
        state_views: &latest.sources,
        notes: &notes,
    })?)
}
