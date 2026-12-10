//! The newest state of each vault file across a project's views.
//!
//! An agent records its work — the code and the intent's new status — on its
//! own view, and a review happens before that view is merged. Read from the
//! default view alone, an intent an agent finished yesterday still says
//! "not started". So a caller can ask for each vault file as the view that
//! holds its newest version has it.
//!
//! Which version is newest is read from the views' closures, never from a
//! clock: a view that has every change another view wrote the file with
//! built its version on that view's, and supersedes it. Where two views
//! each have a change the other lacks, nobody has decided between them yet.
//! Then no version is preferred for being recorded later: the requested
//! view's version stands, and what the other views hold is reported beside
//! it ([`Latest::concurrent`]). The answer depends only on which changes
//! each view has, so it is the same whatever order they arrived in.

use std::collections::{BTreeMap, BTreeSet};

use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::types::Base32;
use atomic_repository::{Repository, WorkflowSnapshot};

use super::graph::{meta_str, Graph};
use super::read_model::{view_vault, RenderedVault, VaultFiles, VAULT_PREFIX};

/// A view's vault files, with the files another view holds a newer version
/// of taken from that view.
#[derive(Debug, Clone, Default)]
pub struct Latest {
    pub files: VaultFiles,
    /// Vault-relative path → the view its content came from, for the files
    /// that did not come from the requested view.
    pub sources: BTreeMap<String, String>,
    /// Vault-relative path → the other views holding a version nobody has
    /// decided on and that says something else than the one shown, by view
    /// name.
    pub concurrent: BTreeMap<String, Vec<Beside>>,
    /// The files, as shown, that the renderer reports as conflicted.
    pub conflicted: BTreeSet<String>,
}

/// A view's undecided version of a file, beside the one shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Beside {
    pub view: String,
    /// The version's content; `None` when that view deleted the file.
    pub content: Option<String>,
    /// Whether that view has every change the shown version was written
    /// with: its version continues the one shown (a proposal on top of it)
    /// rather than diverging from it.
    pub ahead: bool,
}

impl Latest {
    /// A view's own vault, with nothing taken from any other view.
    pub fn of_view(vault: RenderedVault) -> Self {
        Self {
            files: vault.files,
            conflicted: vault.conflicted,
            ..Self::default()
        }
    }
}

/// Every change that wrote each vault file (vault-relative path → hashes),
/// read from the graph.
fn writers(snapshot: &WorkflowSnapshot) -> BTreeMap<String, BTreeSet<String>> {
    let graph = Graph::new(&snapshot.nodes, &snapshot.edges);
    let mut by_path = BTreeMap::new();
    for file in graph.nodes_of(Class::File) {
        let Some(path) = file.path().and_then(|path| path.strip_prefix(VAULT_PREFIX)) else {
            continue;
        };
        let changes: BTreeSet<String> = graph
            .sources(&file.id, Predicate::ModifiesFile)
            .iter()
            .filter_map(|change| graph.node(change))
            .filter_map(|change| Some(meta_str(change, "hash")?.to_string()))
            .collect();
        by_path.insert(path.to_string(), changes);
    }
    by_path
}

/// One view's version of a file: the changes in the view's closure that
/// wrote it.
struct Claim<'a> {
    view: &'a str,
    closure: &'a BTreeSet<String>,
    writers: Vec<&'a String>,
}

impl Claim<'_> {
    /// Whether this view has every change `other`'s version was written
    /// with: its own version was then built on `other`'s.
    fn builds_on(&self, other: &Claim<'_>) -> bool {
        other
            .writers
            .iter()
            .all(|hash| self.closure.contains(*hash))
    }
}

/// The versions no other version was built on. Views that build on each
/// other hold the same version; the first of them stands for all.
fn heads<'a, 'c>(claims: &'c [Claim<'a>]) -> Vec<&'c Claim<'a>> {
    claims
        .iter()
        .enumerate()
        .filter(|(index, claim)| {
            !claims.iter().enumerate().any(|(other_index, other)| {
                other_index != *index
                    && other.builds_on(claim)
                    && (!claim.builds_on(other) || other_index < *index)
            })
        })
        .map(|(_, claim)| claim)
        .collect()
}

/// The version to show among `claims` (the requested view's first, then the
/// other views by name) and the versions that stand beside it undecided,
/// each with whether it was built on the one shown.
///
/// - One head: every other version was built on, so it is the newest.
/// - Several heads and the requested view's version is one of them: it
///   stands; the others diverged from it.
/// - Several heads, the requested view's version superseded: if exactly one
///   head was built on it, that head is the requested view's own line moved
///   on, and it is shown; if several were, they are rival continuations and
///   the requested view's version stands until one of them lands.
/// - The requested view never had the file: the first head by view name.
///
/// Nothing here compares when a change was recorded.
fn choose<'a, 'c>(
    claims: &'c [Claim<'a>],
    view: &str,
) -> Option<(&'c Claim<'a>, Vec<(&'c Claim<'a>, bool)>)> {
    let heads = heads(claims);
    let own = claims.first().filter(|claim| claim.view == view);
    let shown = match (heads.as_slice(), own) {
        ([], _) => return None,
        ([only], _) => *only,
        (several, Some(own)) => {
            if several.iter().any(|head| head.view == own.view) {
                own
            } else {
                let mut continuing = several.iter().filter(|head| head.builds_on(own));
                match (continuing.next(), continuing.next()) {
                    (Some(only), None) => *only,
                    _ => own,
                }
            }
        }
        (several, None) => several[0],
    };
    let beside = heads
        .into_iter()
        .filter(|head| head.view != shown.view)
        .map(|head| (head, head.builds_on(shown)))
        .collect();
    Some((shown, beside))
}

/// `base` (the vault of `view`) with every file another view holds a newer
/// version of replaced by that view's version. `snapshot` must come from a
/// graph that covers the project's changes; which vault it was built with
/// does not matter.
pub fn latest_vault_files(
    repo: &Repository,
    view: &str,
    base: &RenderedVault,
    snapshot: &WorkflowSnapshot,
) -> Result<Latest, String> {
    // The validated effective closure (membership, ancestors and every
    // transitive dependency), not the membership list alone: a view that
    // depends on a change has it, whether or not it was inserted by name.
    let closure = |name: &str| -> Result<BTreeSet<String>, String> {
        Ok(repo
            .effective_closure_hashes(Some(name))
            .map_err(|e| format!("read the closure of {name}: {e}"))?
            .iter()
            .map(|hash| hash.to_base32())
            .collect())
    };
    let in_base = closure(view)?;
    let writers = writers(snapshot);

    // The other views that have a change the requested view lacks, by name.
    // A view with nothing of its own holds no version the requested view
    // does not already build on.
    let mut views = repo.list_views().map_err(|e| format!("list views: {e}"))?;
    views.sort();
    let mut others: Vec<(String, BTreeSet<String>)> = Vec::new();
    for other in views.into_iter().filter(|other| other != view) {
        let effective = closure(&other)?;
        if effective.iter().any(|hash| !in_base.contains(hash)) {
            others.push((other, effective));
        }
    }

    let mut latest = Latest::of_view(base.clone());
    let mut rendered: BTreeMap<String, RenderedVault> = BTreeMap::new();
    for (path, changes) in &writers {
        // The requested view first, so it stands for a view that equals it.
        let mut claims: Vec<Claim<'_>> = Vec::new();
        let base_writers: Vec<&String> = changes
            .iter()
            .filter(|hash| in_base.contains(*hash))
            .collect();
        if !base_writers.is_empty() || base.files.contains_key(path) {
            claims.push(Claim {
                view,
                closure: &in_base,
                writers: base_writers,
            });
        }
        for (other, effective) in &others {
            // Only a view with a writer the requested view lacks holds a
            // version of its own.
            if !changes
                .iter()
                .any(|hash| effective.contains(hash) && !in_base.contains(hash))
            {
                continue;
            }
            claims.push(Claim {
                view: other,
                closure: effective,
                writers: changes
                    .iter()
                    .filter(|hash| effective.contains(*hash))
                    .collect(),
            });
        }
        let Some((shown, beside)) = choose(&claims, view) else {
            continue;
        };

        let mut version_in = |name: &str| -> Result<(Option<String>, bool), String> {
            if name == view {
                return Ok((
                    base.files.get(path).cloned(),
                    base.conflicted.contains(path),
                ));
            }
            if !rendered.contains_key(name) {
                rendered.insert(name.to_string(), view_vault(repo, name)?);
            }
            let vault = &rendered[name];
            Ok((
                vault.files.get(path).cloned(),
                vault.conflicted.contains(path),
            ))
        };
        if shown.view != view {
            let (content, conflicted) = version_in(shown.view)?;
            match content {
                Some(content) if base.files.get(path) != Some(&content) => {
                    latest.files.insert(path.clone(), content);
                    latest.sources.insert(path.clone(), shown.view.to_string());
                    if conflicted {
                        latest.conflicted.insert(path.clone());
                    } else {
                        latest.conflicted.remove(path);
                    }
                }
                Some(_) => {}
                // That view's last word on the file was to delete it.
                None => {
                    if latest.files.remove(path).is_some() {
                        latest.sources.insert(path.clone(), shown.view.to_string());
                        latest.conflicted.remove(path);
                    }
                }
            }
        }
        let mut concurrent = Vec::new();
        for (head, ahead) in beside {
            let (content, _) = version_in(head.view)?;
            // A view that says the same thing is not a second opinion.
            if content.as_ref() != latest.files.get(path) {
                concurrent.push(Beside {
                    view: head.view.to_string(),
                    content,
                    ahead,
                });
            }
        }
        if !concurrent.is_empty() {
            latest.concurrent.insert(path.clone(), concurrent);
        }
    }
    Ok(latest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(hashes: &[&str]) -> BTreeSet<String> {
        hashes.iter().map(|hash| hash.to_string()).collect()
    }

    /// Claims over `writers` for `(view, closure)` pairs, as the reader builds them.
    fn decide<'a>(
        views: &'a [(&'a str, BTreeSet<String>)],
        writers: &'a BTreeSet<String>,
    ) -> (String, Vec<String>) {
        let claims: Vec<Claim<'a>> = views
            .iter()
            .map(|(view, closure)| Claim {
                view,
                closure,
                writers: writers.iter().filter(|h| closure.contains(*h)).collect(),
            })
            .collect();
        let (shown, beside) = choose(&claims, views[0].0).unwrap();
        (
            shown.view.to_string(),
            beside
                .iter()
                .map(|(claim, ahead)| format!("{}{}", claim.view, if *ahead { "+" } else { "" }))
                .collect(),
        )
    }

    #[test]
    fn a_view_that_has_the_other_s_changes_holds_the_newer_version() {
        let writers = set(&["c1", "c2", "c3"]);
        let views = [
            ("dev", set(&["c1"])),
            ("agent", set(&["c1", "c2"])),
            ("review", set(&["c1", "c2", "c3"])),
        ];
        assert_eq!(decide(&views, &writers), ("review".to_string(), vec![]));
    }

    #[test]
    fn views_that_lack_each_other_s_change_are_both_kept_and_the_requested_one_stands() {
        let writers = set(&["c1", "c2", "c3"]);
        let views = [
            ("dev", set(&["c1"])),
            ("agent-a", set(&["c1", "c2"])),
            ("agent-b", set(&["c1", "c3"])),
        ];
        assert_eq!(
            decide(&views, &writers),
            (
                "dev".to_string(),
                // Both continue what dev has; neither has the other's change.
                vec!["agent-a+".to_string(), "agent-b+".to_string()]
            )
        );
    }

    #[test]
    fn the_requested_view_s_own_line_moves_on_past_a_fork_that_left_it_behind() {
        // agent continues dev (has c1, c2); stale forked before c2 and wrote c4.
        let writers = set(&["c1", "c2", "c3", "c4"]);
        let views = [
            ("dev", set(&["c1", "c2"])),
            ("agent", set(&["c1", "c2", "c3"])),
            ("stale", set(&["c1", "c4"])),
        ];
        assert_eq!(
            decide(&views, &writers),
            ("agent".to_string(), vec!["stale".to_string()])
        );
    }

    #[test]
    fn a_fork_that_diverged_from_the_requested_view_stands_beside_it() {
        let writers = set(&["c1", "c2", "c4"]);
        let views = [("dev", set(&["c1", "c2"])), ("stale", set(&["c1", "c4"]))];
        assert_eq!(
            decide(&views, &writers),
            ("dev".to_string(), vec!["stale".to_string()])
        );
    }

    #[test]
    fn the_answer_does_not_depend_on_the_order_views_are_listed_in() {
        let writers = set(&["c1", "c2", "c3", "c4"]);
        let others = [
            ("agent", set(&["c1", "c2", "c3"])),
            ("stale", set(&["c1", "c4"])),
            ("twin", set(&["c1", "c2", "c3"])),
        ];
        let mut answers = Vec::new();
        for order in [[0, 1, 2], [2, 1, 0], [1, 0, 2]] {
            // The reader always lists the other views by name.
            let mut listed: Vec<_> = order.iter().map(|i| others[*i].clone()).collect();
            listed.sort_by(|a, b| a.0.cmp(b.0));
            let mut views = vec![("dev", set(&["c1", "c2"]))];
            views.extend(listed);
            answers.push(decide(&views, &writers));
        }
        assert!(answers.windows(2).all(|pair| pair[0] == pair[1]));
        assert_eq!(answers[0].0, "agent");
    }

    #[test]
    fn views_holding_the_same_changes_count_once() {
        let writers = set(&["c1", "c2"]);
        let views = [
            ("dev", set(&["c1"])),
            ("agent", set(&["c1", "c2"])),
            ("agent-session", set(&["c1", "c2"])),
        ];
        assert_eq!(decide(&views, &writers), ("agent".to_string(), vec![]));
    }

    #[test]
    fn a_file_the_requested_view_never_had_is_shown_from_the_first_view_by_name() {
        let writers = set(&["c2", "c3"]);
        let claims_of = |views: &[(&str, BTreeSet<String>)]| {
            let claims: Vec<Claim<'_>> = views
                .iter()
                .map(|(view, closure)| Claim {
                    view,
                    closure,
                    writers: writers.iter().filter(|h| closure.contains(*h)).collect(),
                })
                .collect();
            let (shown, beside) = choose(&claims, "dev").unwrap();
            (
                shown.view.to_string(),
                beside
                    .iter()
                    .map(|(claim, _)| claim.view.to_string())
                    .collect::<Vec<_>>(),
            )
        };
        let views = [("agent-a", set(&["c2"])), ("agent-b", set(&["c3"]))];
        assert_eq!(
            claims_of(&views),
            ("agent-a".to_string(), vec!["agent-b".to_string()])
        );
    }
}
