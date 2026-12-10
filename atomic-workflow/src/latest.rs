//! The newest state of each vault file across a project's views.
//!
//! An agent records its work — the code and the intent's new status — on its
//! own view, and a review happens before that view is merged. Read from the
//! default view alone, an intent an agent finished yesterday still says
//! "not started". So a caller can ask for each vault file as the view that
//! wrote it last has it.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::types::Base32;
use atomic_repository::history::HistoryOptions;
use atomic_repository::{Repository, WorkflowSnapshot};

use super::graph::{meta_str, Graph};
use super::read_model::{view_vault_files, VaultFiles, VAULT_PREFIX};

/// A view's vault files, with the files another view wrote more recently
/// taken from that view.
#[derive(Debug, Clone, Default)]
pub struct Latest {
    pub files: VaultFiles,
    /// Vault-relative path → the view its content came from, for the files
    /// that did not come from the requested view.
    pub sources: BTreeMap<String, String>,
}

/// When a change was recorded; a change with no timestamp is older than any
/// dated one.
type Recorded = (bool, Option<DateTime<Utc>>);

/// Every change that wrote each vault file (vault-relative path → hash →
/// when), read from the graph.
fn writers(snapshot: &WorkflowSnapshot) -> BTreeMap<String, BTreeMap<String, Recorded>> {
    let graph = Graph::new(&snapshot.nodes, &snapshot.edges);
    let mut by_path = BTreeMap::new();
    for file in graph.nodes_of(Class::File) {
        let Some(path) = file.path().and_then(|path| path.strip_prefix(VAULT_PREFIX)) else {
            continue;
        };
        let changes: BTreeMap<String, Recorded> = graph
            .sources(&file.id, Predicate::ModifiesFile)
            .iter()
            .filter_map(|change| graph.node(change))
            .filter_map(|change| {
                let at = meta_str(change, "created_at")
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| at.with_timezone(&Utc));
                Some((meta_str(change, "hash")?.to_string(), (at.is_some(), at)))
            })
            .collect();
        by_path.insert(path.to_string(), changes);
    }
    by_path
}

/// `base` (the vault files of `view`) with every file that a change outside
/// `view` wrote more recently replaced by the version of the view holding
/// that change. `snapshot` must come from a graph that covers the project's
/// changes; which vault it was built with does not matter.
pub fn latest_vault_files(
    repo: &Repository,
    view: &str,
    base: &VaultFiles,
    snapshot: &WorkflowSnapshot,
) -> Result<Latest, String> {
    let in_base: BTreeSet<String> = repo
        .effective_history(Some(view))
        .map_err(|e| format!("read effective history of {view}: {e}"))?
        .iter()
        .map(|entry| entry.hash.to_base32())
        .collect();
    let writers = writers(snapshot);

    // For each file: the view (other than `view`) whose own change wrote it
    // last, when that is later than anything `view` has.
    let mut newest: BTreeMap<&str, (Recorded, String)> = BTreeMap::new();
    let mut views = repo.list_views().map_err(|e| format!("list views: {e}"))?;
    views.sort();
    for other in views.iter().filter(|other| other.as_str() != view) {
        let own: BTreeSet<String> = repo
            .log(HistoryOptions::default().view(other.as_str()))
            .map_err(|e| format!("read history of {other}: {e}"))?
            .iter()
            .map(|entry| entry.hash.to_base32())
            .filter(|hash| !in_base.contains(hash))
            .collect();
        if own.is_empty() {
            continue;
        }
        for (path, changes) in &writers {
            let Some(written) = changes
                .iter()
                .filter(|(hash, _)| own.contains(*hash))
                .map(|(_, at)| *at)
                .max()
            else {
                continue;
            };
            let base_written = changes
                .iter()
                .filter(|(hash, _)| in_base.contains(*hash))
                .map(|(_, at)| *at)
                .max();
            let beats_base = base_written.is_none_or(|base| written > base);
            let beats_others = newest
                .get(path.as_str())
                .is_none_or(|(best, _)| written > *best);
            if beats_base && beats_others {
                newest.insert(path.as_str(), (written, other.clone()));
            }
        }
    }

    let mut latest = Latest {
        files: base.clone(),
        sources: BTreeMap::new(),
    };
    let mut rendered: BTreeMap<&str, VaultFiles> = BTreeMap::new();
    for (path, (_, other)) in &newest {
        if !rendered.contains_key(other.as_str()) {
            rendered.insert(other.as_str(), view_vault_files(repo, other)?);
        }
        match rendered[other.as_str()].get(*path) {
            Some(content) if base.get(*path) != Some(content) => {
                latest.files.insert(path.to_string(), content.clone());
                latest.sources.insert(path.to_string(), other.clone());
            }
            Some(_) => {}
            // The other view's last word on this file was to delete it.
            None => {
                if latest.files.remove(*path).is_some() {
                    latest.sources.insert(path.to_string(), other.clone());
                }
            }
        }
    }
    Ok(latest)
}
