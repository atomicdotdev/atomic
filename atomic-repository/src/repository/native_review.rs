//! Simple native insertion acceptance: explicit signed approval of content.
//! Agent capture and remote/server authorization are separate concerns.

use atomic_core::types::Hash;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use super::{Repository, RepositoryError};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NativeReviewEvidence {
    pub approval: String,
    pub review: String,
    /// Verified resulting application content, including untouched target files.
    pub content_hash: String,
    pub signer: String,
}

pub(super) struct NativeInsertAdmission {
    pub configured: bool,
    pub approval: Option<NativeReviewEvidence>,
}

fn refused(message: impl std::fmt::Display) -> RepositoryError {
    RepositoryError::InvalidOperation {
        message: format!("native review: {message}"),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileContent {
    kind: u8,
    mode: u16,
    hash: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ContentTransition {
    path: Vec<u8>,
    before: Option<FileContent>,
    after: Option<FileContent>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ContentAcceptance {
    schema: String,
    approved_source_hash: String,
    changes: Vec<ContentTransition>,
}

impl ContentAcceptance {
    pub(super) fn matches_source(
        &self,
        source_hash: &str,
        tree: &super::ProjectTree,
    ) -> Result<bool, RepositoryError> {
        if self.schema != "atomic.review-content.v1" || self.approved_source_hash != source_hash {
            return Err(refused("approval content and retained report disagree"));
        }
        let mut seen = std::collections::BTreeSet::new();
        if self.changes.iter().any(|change| !seen.insert(&change.path)) {
            return Err(refused("duplicate approved content path"));
        }
        let current = files(tree);
        Ok(!self.changes.is_empty()
            && self
                .changes
                .iter()
                .all(|change| current.get(&change.path) == change.after.as_ref()))
    }
}

fn files(tree: &super::ProjectTree) -> BTreeMap<Vec<u8>, FileContent> {
    tree.manifest
        .entries
        .iter()
        .filter(|entry| {
            !entry
                .path
                .as_bytes()
                .split(|b| *b == b'/')
                .any(|part| part == b".vault")
        })
        .map(|entry| {
            (
                entry.path.as_bytes().to_vec(),
                FileContent {
                    kind: entry.kind.as_byte(),
                    mode: entry.mode,
                    hash: entry.content_identity.to_string(),
                },
            )
        })
        .collect()
}

fn vault_file_hashes(tree: &super::ProjectTree) -> BTreeMap<String, String> {
    tree.manifest
        .entries
        .iter()
        .filter(|entry| {
            entry
                .path
                .as_bytes()
                .split(|b| *b == b'/')
                .any(|part| part == b".vault")
        })
        .map(|entry| {
            let path = String::from_utf8_lossy(entry.path.as_bytes());
            (
                path.trim_start_matches("./").to_string(),
                entry.content_identity.to_string(),
            )
        })
        .collect()
}

fn changed_paths(
    before: &BTreeMap<Vec<u8>, FileContent>,
    after: &BTreeMap<Vec<u8>, FileContent>,
) -> std::collections::BTreeSet<Vec<u8>> {
    before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .cloned()
        .collect()
}

impl Repository {
    /// Pair reviews approve file transitions, allowing unrelated target content
    /// to advance without turning a history/metadata change into a review gate.
    pub(super) fn review_content_acceptance(
        &self,
        subject: &super::review_workflow::ReviewSubject,
    ) -> Result<Option<ContentAcceptance>, RepositoryError> {
        let Some((target, _, _)) = &subject.target else {
            return Ok(None);
        };
        let policy = super::ConversionPolicy::new(atomic_core::operation::GitHashAlgorithm::Sha1);
        let before = files(&self.project_tree(target, &policy).map_err(refused)?);
        let after = files(
            &self
                .project_tree(&subject.scope.view, &policy)
                .map_err(refused)?,
        );
        let changes = changed_paths(&before, &after)
            .into_iter()
            .map(|path| ContentTransition {
                before: before.get(&path).cloned(),
                after: after.get(&path).cloned(),
                path,
            })
            .collect();
        Ok(Some(ContentAcceptance {
            schema: "atomic.review-content.v1".into(),
            approved_source_hash: subject.source_files_hash.clone(),
            changes,
        }))
    }

    /// Validate the actual prospective target content, not the source label,
    /// change hashes, session lifecycle, or mutable intent completion metadata.
    /// Called inside the existing common insertion/evidence lock before writes.
    pub(super) fn native_review_for_insert(
        &self,
        target: &str,
        selected: &[Hash],
    ) -> Result<NativeInsertAdmission, RepositoryError> {
        let approvals = self.review_workflow_approvals()?;
        let published = !approvals.is_empty()
            || self
                .vault_list(super::review_workflow::PREFIX, None)?
                .iter()
                .any(|entry| entry.path.ends_with("/subject.md"));
        // Ordinary native VCS use does not require opting into a review workflow
        // or creating an agent session. A published workflow requires approval.
        if !published {
            return Ok(NativeInsertAdmission {
                configured: false,
                approval: None,
            });
        }
        let mut roots: Vec<_> = self
            .effective_history(Some(target))?
            .into_iter()
            .map(|entry| entry.hash)
            .collect();
        let present: std::collections::BTreeSet<_> = roots.iter().copied().collect();
        if selected.iter().all(|hash| present.contains(hash)) {
            return Ok(NativeInsertAdmission {
                configured: true,
                approval: None,
            });
        }
        roots.extend(super::provenance_gate::reachable_closure(self, selected)?);
        roots.sort();
        roots.dedup();
        let policy = super::ConversionPolicy::new(atomic_core::operation::GitHashAlgorithm::Sha1);
        let tree = self
            .project_tree_for_change_closure(target, &roots, &policy)
            .map_err(|error| refused(format!("cannot verify the prospective content: {error}")))?;
        let content_hash = super::review_workflow::application_content_hash(&tree)?;
        let target_tree = self.project_tree(target, &policy).map_err(refused)?;
        let before = files(&target_tree);
        let after = files(&tree);
        let target_vault_files = vault_file_hashes(&target_tree);
        let prospective_vault_files = vault_file_hashes(&tree);
        let changed = changed_paths(&before, &after);
        if changed.is_empty() {
            return Ok(NativeInsertAdmission {
                configured: true,
                approval: None,
            });
        }
        if approvals.is_empty() {
            let hint = self.unsigned_done_recovery_hint()?;
            return Err(refused(format!(
                "review is not approved; approve the review intent before insertion. \
                 No agent session or session-end attestation is required{hint}"
            )));
        }
        let project = self.project_id()?.to_urn();
        let mut accepted = Vec::new();
        let mut covered_views = BTreeMap::new();
        let mut uncovered_unsigned_done = Vec::new();
        for approval in approvals {
            if approval["schema"] == "atomic.review-approval.v2"
                && approval["coverageComplete"] != true
            {
                continue;
            }
            let reference = approval["subject"]
                .as_str()
                .ok_or_else(|| refused("approval subject missing"))?;
            let subject = self.retained_review_subject(reference)?;
            subject.validate_card_approval(&approval)?;
            if subject.scope.project != project || approval["reportHash"] != subject.report_hash {
                return Err(refused(
                    "approval and retained report belong to different projects or reports",
                ));
            }
            let covers = if approval["content_acceptance"].is_null() {
                subject.source_files_hash == content_hash
            } else {
                let content: ContentAcceptance =
                    serde_json::from_value(approval["content_acceptance"].clone())
                        .map_err(refused)?;
                if content.schema != "atomic.review-content.v1"
                    || content.approved_source_hash != subject.source_files_hash
                {
                    return Err(refused("approval content and retained report disagree"));
                }
                let mut allowed = BTreeMap::new();
                for change in &content.changes {
                    if allowed.insert(&change.path, change).is_some() {
                        return Err(refused("duplicate approved content path"));
                    }
                }
                content
                    .changes
                    .iter()
                    .all(|change| after.get(&change.path) == change.after.as_ref())
                    && changed.iter().all(|path| {
                        allowed.get(path).is_some_and(|change| {
                            before.get(path) == change.before.as_ref()
                                && after.get(path) == change.after.as_ref()
                        })
                    })
            };
            if !covers {
                continue;
            }
            // New source-intent reviews do not approve their neighbours merely
            // because their evidence snapshot contains the same view's bytes.
            // Reuse existing signed coverage; never demand a spanning approval.
            if subject.schema == "atomic.review-workflow.v3" {
                let covered = if let Some(covered) = covered_views.get(&subject.scope.view) {
                    *covered
                } else {
                    let mut intents = Vec::new();
                    let mut unsigned_done_by_id = BTreeMap::new();
                    for source in
                        crate::intent_bridge::view_intent_sources(self, &subject.scope.view)?
                            .entries
                    {
                        let node = crate::intent_bridge::lift(&source.inputs)?;
                        if node.kind != "review" && node.status != "icebox" {
                            // Historical signed-approved `done` intents already present
                            // verbatim in `target` were admitted by an earlier insertion.
                            // Re-checking their old file-transition approvals against a
                            // later intent's modified files would falsely block any
                            // follow-up change touching the same files.
                            let signed_done = node.status == "done"
                                && self.has_signed_review_approval(
                                    &source.key,
                                    &node,
                                    Some(&source.hash),
                                )?;
                            let unchanged_in_target = target_vault_files
                                .get(&source.path)
                                .is_some_and(|hash| {
                                    prospective_vault_files.get(&source.path) == Some(hash)
                                });
                            if signed_done && unchanged_in_target {
                                continue;
                            }
                            if node.status == "done" && !signed_done {
                                unsigned_done_by_id.insert(node.id.clone(), source.key.clone());
                            }
                            intents.push(node.id);
                        }
                    }
                    let coverage = self.review_coverage(&subject.scope.view, &intents)?;
                    for (id, reviews) in &coverage {
                        if reviews.is_empty() {
                            if let Some(key) = unsigned_done_by_id.get(id) {
                                if !uncovered_unsigned_done.contains(key) {
                                    uncovered_unsigned_done.push(key.clone());
                                }
                            }
                        }
                    }
                    let covered = !coverage.values().any(Vec::is_empty);
                    covered_views.insert(subject.scope.view.clone(), covered);
                    covered
                };
                if !covered {
                    continue;
                }
            }
            accepted.push(NativeReviewEvidence {
                approval: super::review_workflow::approval_hash(&approval)?,
                review: approval["review"]
                    .as_str()
                    .ok_or_else(|| refused("approval review intent missing"))?
                    .into(),
                content_hash: content_hash.clone(),
                signer: approval["approvedBy"]
                    .as_str()
                    .ok_or_else(|| refused("approval signer missing"))?
                    .into(),
            });
        }
        accepted.sort_by(|a, b| a.approval.cmp(&b.approval));
        if let Some(approval) = accepted.into_iter().next() {
            return Ok(NativeInsertAdmission {
                configured: true,
                approval: Some(approval),
            });
        }
        let hint = if uncovered_unsigned_done.is_empty() {
            self.unsigned_done_recovery_hint()?
        } else {
            uncovered_unsigned_done.sort();
            format_unsigned_done_hint(&uncovered_unsigned_done)
        };
        Err(refused(format!(
            "approved content does not match the content this insertion would produce, or included source intents lack signed review coverage. \
             Review and approve the changed content and uncovered source intents; do not create a spanning approval, restructure changes, create a session, or modify trust settings{hint}"
        )))
    }

    fn unsigned_done_recovery_hint(&self) -> Result<String, RepositoryError> {
        let mut unsigned_done = Vec::new();
        for (key, summary) in self.vault_manifest()?.intents {
            if summary.status != "done" {
                continue;
            }
            let Ok(inputs) = crate::intent_bridge::read_intent(self, &key) else {
                continue;
            };
            let Ok(node) = crate::intent_bridge::lift(&inputs) else {
                continue;
            };
            let hash = crate::intent_bridge::source_content_hash(&inputs);
            if !self.has_signed_review_approval(&key, &node, Some(&hash))? {
                unsigned_done.push(key);
            }
        }
        unsigned_done.sort();
        Ok(format_unsigned_done_hint(&unsigned_done))
    }
}

fn format_unsigned_done_hint(keys: &[String]) -> String {
    if keys.is_empty() {
        return String::new();
    }
    let cmds = keys
        .iter()
        .map(|k| format!("atomic review publish --reopen {k}"))
        .collect::<Vec<_>>()
        .join("; ");
    format!(
        ". Unsigned done intent(s) detected: [{}]. Recover with: {cmds}",
        keys.join(", ")
    )
}
