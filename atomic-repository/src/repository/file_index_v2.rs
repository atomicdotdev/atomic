//! Repository-facing FILE_INDEX_V2 access and legacy backfill.

use super::*;

use atomic_core::output::project_inode_attributes;
use atomic_core::output::repo::OutputItem;
use atomic_core::pristine::{
    FileIndexTimestamp, FileIndexV2Entry, FileIndexV2Key, FileIndexV2MutTxnT, FileIndexV2TxnT,
    WorkingCopyTxnT,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Result of a legacy FILE_INDEX to FILE_INDEX_V2 backfill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileIndexV2BackfillOutcome {
    pub migrated: usize,
    pub missing_on_disk: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileIndexV2SeedOutcome {
    pub seeded: usize,
    /// Canonical files without a stable, clean filesystem observation.
    pub uncached: usize,
}

/// The graph state a publication was verified against. It is rechecked under
/// the publication transaction, so rows verified against one graph can never
/// be filed under a view that moved on meanwhile.
#[derive(Clone, Copy)]
struct FileIndexV2Identity {
    view: u64,
    state: Merkle,
    set_id: atomic_core::SetId,
}

/// One verified FILE_INDEX_V2 publication.
struct FileIndexV2Publication<'a> {
    /// Names the publishing boundary in error messages.
    label: &'static str,
    /// Paths whose on-disk bytes are compared with `expected`.
    tracked: Vec<crate::change_source::CanonicalTrackedPath>,
    /// The canonical content id of every tracked path, read from the graph.
    expected: &'a dyn Fn(&RepoPath) -> Result<Hash, crate::change_source::ChangeSourceError>,
    /// The tracked set whose `.gitattributes` ancestors define the conversion
    /// policy. Rows are only useful to an unfiltered status, so this is the
    /// whole canonical set even when `tracked` is a handful of paths.
    policy_paths: Vec<RepoPath>,
    /// Rows removed in the publication transaction.
    deletions: Vec<RepoPath>,
    /// Also remove every existing row that is not (re)published here.
    retire_unlisted: bool,
    identity: FileIndexV2Identity,
}

impl Repository {
    /// Establish V2 clean leases at the final verified import boundary.
    ///
    /// `project` must be the canonical projection just produced by this
    /// repository and compared to the imported Git tree. The proof is checked
    /// against that manifest, and its effective change identity is checked
    /// again under the index publication transaction. This is not a substitute
    /// for proving the graph/Git equivalence at the caller's import boundary.
    ///
    /// Filesystem bytes are independently cleaned and compared with the supplied
    /// canonical bytes, never used as canonical authority. Dirty, absent,
    /// replaced, racy or unstable entries lose any prior lease. No graph content
    /// is reconstructed and no working file is modified here.
    pub fn seed_verified_import_file_index_v2(
        &self,
        working_copy: WorkingCopyId,
        project: &ProjectTree,
        proof: &VerifiedProspectiveEquivalence,
    ) -> Result<FileIndexV2SeedOutcome, RepositoryError> {
        self.seed_verified_import_file_index_v2_with_provider(
            working_copy,
            project,
            proof,
            &crate::change_source::RealFilesystemProvider,
        )
    }

    fn seed_verified_import_file_index_v2_with_provider(
        &self,
        working_copy: WorkingCopyId,
        project: &ProjectTree,
        proof: &VerifiedProspectiveEquivalence,
        provider: &dyn crate::change_source::FilesystemProvider,
    ) -> Result<FileIndexV2SeedOutcome, RepositoryError> {
        use crate::change_source::CanonicalTrackedPath;
        let invalid = |message: &str| RepositoryError::InvalidOperation {
            message: message.into(),
        };
        self.validate_working_copy(working_copy)?;
        if proof.manifest_root() != &project.manifest.root()
            || proof.expected_git_tree() != &project.git.root
        {
            return Err(invalid(
                "V2 import seed manifest does not match verified import proof",
            ));
        }
        let baseline = self.working_copy_record(working_copy)?;
        let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
        let view = ViewTxnT::get_view_by_id(&txn, baseline.desired_view)?
            .ok_or_else(|| invalid("V2 import seed view disappeared"))?;
        if view.state != baseline.desired_state
            || effective_projection_identity(&txn, &view)?.set_id != project.manifest.set_id
        {
            return Err(invalid("V2 import seed projection is stale"));
        }
        drop(txn);

        let mut expected = std::collections::BTreeMap::new();
        let mut tracked = Vec::new();
        for entry in &project.manifest.entries {
            if entry.kind == atomic_core::change::InodeKind::Gitlink {
                continue; // Status does not verify submodule directories as file bytes.
            }
            // ProjectTree uses escaped canonical identities; V2 keys and the
            // filesystem verifier use raw paths, as ordinary status does.
            let identity = std::str::from_utf8(entry.path.as_bytes())
                .map_err(|_| invalid("V2 import seed has a noncanonical path identity"))?;
            let path = RepoPath::new(unescape_repo_path(identity).map_err(map_project_tree_error)?)
                .map_err(map_project_tree_error)?;
            if expected
                .insert(path.clone(), Hash::of(&entry.repository_bytes))
                .is_some()
            {
                return Err(invalid("V2 import seed has duplicate physical paths"));
            }
            // Include tracked private/excluded entries too: status checks them
            // even though they are omitted from the Git tree projection.
            tracked.push(CanonicalTrackedPath {
                path,
                canonical_mode: entry.mode,
                canonical_kind: entry.kind,
            });
        }
        tracked.sort_by(|a, b| a.path.cmp(&b.path));
        let policy_paths: Vec<_> = tracked.iter().map(|entry| entry.path.clone()).collect();
        self.publish_verified_file_index_v2(
            working_copy,
            FileIndexV2Publication {
                label: "V2 import seed",
                tracked,
                expected: &|path: &RepoPath| {
                    expected.get(path).copied().ok_or_else(|| {
                        crate::change_source::ChangeSourceError::CanonicalContent {
                            path: path.escaped(),
                            message: "path absent from verified import manifest".into(),
                        }
                    })
                },
                policy_paths,
                deletions: Vec::new(),
                // Every path of the canonical view is re-seeded here, so any
                // other row, including one for a path no longer in the view,
                // is stale.
                retire_unlisted: true,
                identity: FileIndexV2Identity {
                    view: baseline.desired_view,
                    state: baseline.desired_state,
                    set_id: project.manifest.set_id,
                },
            },
            provider,
        )
    }

    /// Publish clean leases for the files a record just landed on its view.
    ///
    /// `record` refreshes only the legacy index, so a file it recorded had no
    /// V2 row until a writable status happened to re-verify it. One missing row
    /// invalidates every lease, and a read-only status cannot repair that. This
    /// runs once the change is applied. Each recorded path's canonical bytes are
    /// rendered from the new graph and a fresh filesystem observation is verified
    /// against them by [`Self::publish_verified_file_index_v2`]. The leases the
    /// other canonical paths already hold are then measured against the
    /// conversion policy this record leaves behind, and the ones that no longer
    /// match are re-verified the same way: adding or removing the first file of
    /// a directory changes the policy fingerprint, and a stale lease would make
    /// the next status re-render every file again. Rows for recorded deletions
    /// and move sources are removed. Racy, unstable or dirty entries stay
    /// uncached for a later status to verify.
    pub(super) fn publish_recorded_file_index_v2(
        &self,
        working_copy: WorkingCopyId,
        view_name: &str,
        recorded_state: Merkle,
        recorded_paths: &[&str],
        removed_paths: &[&str],
    ) -> Result<FileIndexV2SeedOutcome, RepositoryError> {
        self.publish_recorded_file_index_v2_with_provider(
            working_copy,
            view_name,
            recorded_state,
            recorded_paths,
            removed_paths,
            &crate::change_source::RealFilesystemProvider,
        )
    }

    fn publish_recorded_file_index_v2_with_provider(
        &self,
        working_copy: WorkingCopyId,
        view_name: &str,
        recorded_state: Merkle,
        recorded_paths: &[&str],
        removed_paths: &[&str],
        provider: &dyn crate::change_source::FilesystemProvider,
    ) -> Result<FileIndexV2SeedOutcome, RepositoryError> {
        use crate::change_source::{conversion_policy_fingerprint, CanonicalTrackedPath};
        type CanonicalPath = (String, CanonicalTrackedPath, OutputItem);
        // Recorded directory entries carry a display suffix that is not part
        // of their path.
        fn clean(path: &str) -> &str {
            path.strip_suffix("/ (directory)").unwrap_or(path)
        }
        fn publication<'a>(
            paths: &[CanonicalPath],
            deletions: Vec<RepoPath>,
            policy_paths: &[RepoPath],
            expected: &'a dyn Fn(
                &RepoPath,
            )
                -> Result<Hash, crate::change_source::ChangeSourceError>,
            identity: FileIndexV2Identity,
        ) -> FileIndexV2Publication<'a> {
            FileIndexV2Publication {
                label: "recorded file index",
                tracked: paths.iter().map(|(_, entry, _)| entry.clone()).collect(),
                expected,
                policy_paths: policy_paths.to_vec(),
                deletions,
                // Other paths keep the leases a status already verified for
                // them: this record changed none of their bytes, and a lease
                // that no longer serves the next status is re-verified against
                // the graph rather than trusted.
                retire_unlisted: false,
                identity,
            }
        }
        let invalid = |message: &str| RepositoryError::InvalidOperation {
            message: message.into(),
        };
        if self.pristine.is_read_only() {
            return Ok(FileIndexV2SeedOutcome::default());
        }
        let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
        let deletions = removed_paths
            .iter()
            .map(|path| self.worktree_repo_path(&txn, clean(path)))
            .collect::<Result<Vec<_>, RepositoryError>>()?;
        let view = ViewTxnT::get_view(&txn, view_name)
            .map_err(map_file_index_error)?
            .ok_or_else(|| invalid("recorded file index view disappeared"))?;
        if view.state != recorded_state {
            return Err(invalid(
                "recorded file index view changed before its rows were published",
            ));
        }
        let visibility = graph_visibility_closure(&txn, &view)?;
        let canonical = self.canonical_tracked_paths(&txn, &visibility)?;
        let identity = FileIndexV2Identity {
            view: view.id,
            state: recorded_state,
            set_id: effective_projection_identity(&txn, &view)?.set_id,
        };
        let policy_paths: Vec<_> = canonical
            .iter()
            .map(|(_, entry, _)| entry.path.clone())
            .collect();
        let policy = conversion_policy_fingerprint(&self.root, &policy_paths)
            .map_err(|error| RepositoryError::Output(error.to_string()))?;
        // Paths this record made canonical, and the rest of the canonical set.
        // Directories, gitlinks and conflicted attributes are never
        // content-verified by status, so they are not in it.
        let recorded_keys: BTreeSet<&str> = recorded_paths.iter().map(|path| clean(path)).collect();
        let (recorded, retained): (Vec<CanonicalPath>, Vec<CanonicalPath>) = canonical
            .into_iter()
            .partition(|(key, _, _)| recorded_keys.contains(key.as_str()));

        // A lease status wrote under an older policy cannot serve the next
        // status, and a read-only status cannot replace it. Re-verify every
        // retained path whose row is missing, incomplete, or no longer matches
        // the policy or the attributes the graph now projects.
        let keys = retained
            .iter()
            .map(|(_, entry, _)| FileIndexV2Key::new(working_copy, entry.path.as_bytes().to_vec()))
            .collect::<Result<Vec<_>, atomic_core::pristine::PristineError>>()?;
        let mut stale = Vec::new();
        for ((key, entry, item), row) in retained.iter().zip(txn.get_file_index_v2_batch(&keys)?) {
            let serves = row.is_some_and(|row| {
                row.is_complete()
                    && row.conversion_policy == Some(policy)
                    && row.canonical_mode == Some(entry.canonical_mode)
                    && row.canonical_kind == Some(entry.canonical_kind)
            });
            if !serves {
                stale.push((key.clone(), entry.clone(), item.clone()));
            }
        }
        let mut expected = BTreeMap::new();
        if !recorded.is_empty() || !stale.is_empty() {
            let content = StatusCanonicalContent::new(&txn, &self.change_store, &visibility)?;
            for (_, entry, item) in recorded.iter().chain(stale.iter()) {
                expected.insert(entry.path.clone(), content.content_id(item)?);
            }
        }
        let lookup = |path: &RepoPath| {
            expected.get(path).copied().ok_or_else(|| {
                crate::change_source::ChangeSourceError::CanonicalContent {
                    path: path.escaped(),
                    message: "path absent from the recorded canonical projection".into(),
                }
            })
        };
        drop(txn);
        let published = self.publish_verified_file_index_v2(
            working_copy,
            publication(&recorded, deletions, &policy_paths, &lookup, identity),
            provider,
        )?;
        if stale.is_empty() {
            return Ok(published);
        }
        let reverified = self.publish_verified_file_index_v2(
            working_copy,
            publication(&stale, Vec::new(), &policy_paths, &lookup, identity),
            provider,
        )?;
        Ok(FileIndexV2SeedOutcome {
            seeded: published.seeded + reverified.seeded,
            uncached: published.uncached + reverified.uncached,
        })
    }

    /// Verify tracked paths against canonical bytes and publish clean leases.
    ///
    /// The verifier starts cold deliberately: an existing row may describe a
    /// different canonical state even when the current disk metadata is
    /// unchanged. Each observation is cleaned and compared with the canonical
    /// content id, never trusted as authority itself. Only a clean file whose
    /// metadata is unchanged by a second observation, and which is not racy,
    /// gets a row. The batch lands in one transaction that first rechecks the
    /// working copy and the view identity.
    fn publish_verified_file_index_v2(
        &self,
        working_copy: WorkingCopyId,
        publication: FileIndexV2Publication<'_>,
        provider: &dyn crate::change_source::FilesystemProvider,
    ) -> Result<FileIndexV2SeedOutcome, RepositoryError> {
        use crate::change_source::{
            conversion_policy_fingerprint, now_timestamp, verify_candidates_with_provider,
            ChangeSourceRequest, ScanChangeSource,
        };
        let invalid = |message: String| RepositoryError::InvalidOperation { message };
        let FileIndexV2Publication {
            label,
            tracked,
            expected,
            policy_paths,
            deletions,
            retire_unlisted,
            identity,
        } = publication;
        let paths: Vec<_> = tracked.iter().map(|entry| entry.path.clone()).collect();
        let fingerprint = || {
            conversion_policy_fingerprint(&self.root, &policy_paths)
                .map_err(|error| RepositoryError::Output(error.to_string()))
        };
        let policy = fingerprint()?;
        let request = || ChangeSourceRequest {
            root: &self.root,
            tracked_paths: &paths,
            previous_token: None,
        };
        let observed = ScanChangeSource
            .changes_with_provider(request(), provider)
            .map_err(|error| RepositoryError::Output(error.to_string()))?;
        let before: BTreeMap<_, _> = observed
            .candidates
            .iter()
            .map(|candidate| (candidate.path.clone(), candidate.observation.clone()))
            .collect();
        let filter = crate::content_filter::GitAttributesFilter::for_repository(&self.root);
        let verified = verify_candidates_with_provider(
            observed,
            &tracked,
            &BTreeMap::new(),
            policy,
            now_timestamp(),
            &filter,
            provider,
            expected,
        )
        .map_err(|error| RepositoryError::Output(error.to_string()))?;
        let after = ScanChangeSource
            .changes_with_provider(request(), provider)
            .map_err(|error| RepositoryError::Output(error.to_string()))?;
        let stable: BTreeSet<_> = after
            .candidates
            .iter()
            .filter(|candidate| before.get(&candidate.path) == Some(&candidate.observation))
            .map(|candidate| candidate.path.clone())
            .collect();
        if fingerprint()? != policy {
            return Err(invalid(format!(
                "{label} conversion policy changed during verification"
            )));
        }
        let now = now_timestamp();
        let updates: Vec<_> = verified
            .index_updates
            .into_iter()
            .filter(|(path, row)| stable.contains(path) && !row.is_racy(now))
            .collect();
        let seeded: BTreeSet<_> = updates.iter().map(|(path, _)| path.as_bytes()).collect();
        let mut txn = self.pristine.write_txn().map_err(map_file_index_error)?;
        let current = txn
            .get_working_copy(working_copy)?
            .ok_or_else(|| invalid(format!("{label} working copy disappeared")))?;
        if current.desired_view != identity.view || current.desired_state != identity.state {
            return Err(invalid(format!(
                "{label} working copy changed during verification"
            )));
        }
        let view = ViewTxnT::get_view_by_id(&txn, identity.view)
            .map_err(map_file_index_error)?
            .ok_or_else(|| invalid(format!("{label} view disappeared")))?;
        if view.state != identity.state
            || effective_projection_identity(&txn, &view)?.set_id != identity.set_id
        {
            return Err(invalid(format!(
                "{label} projection changed during verification"
            )));
        }
        let mut removed: BTreeSet<Vec<u8>> = deletions
            .iter()
            .map(|path| path.as_bytes().to_vec())
            .collect();
        if retire_unlisted {
            removed.extend(
                paths
                    .iter()
                    .filter(|path| !seeded.contains(path.as_bytes()))
                    .map(|path| path.as_bytes().to_vec()),
            );
            // Retire stale rows, including paths no longer in the canonical view.
            for (path, _) in txn.iter_file_index_v2(working_copy)? {
                if !seeded.contains(path.as_slice()) {
                    removed.insert(path);
                }
            }
        }
        // A path both deleted and re-added by one record keeps its fresh lease.
        removed.retain(|path| !seeded.contains(path.as_slice()));
        let updates = updates
            .iter()
            .map(|(path, row)| {
                Ok((
                    FileIndexV2Key::new(working_copy, path.as_bytes().to_vec())?,
                    row.clone(),
                ))
            })
            .collect::<Result<Vec<_>, atomic_core::pristine::PristineError>>()?;
        let removed = removed
            .into_iter()
            .map(|path| FileIndexV2Key::new(working_copy, path))
            .collect::<Result<Vec<_>, _>>()?;
        txn.put_file_index_v2_batch(&updates)?;
        txn.del_file_index_v2_batch(&removed)?;
        txn.commit()?;
        Ok(FileIndexV2SeedOutcome {
            seeded: updates.len(),
            uncached: paths.len() - updates.len(),
        })
    }

    /// The files the canonical scan in `status_inner` verifies by content,
    /// each with its stored TREE path: present in the projection, carrying
    /// graph content visible on this view, and neither a directory, a gitlink
    /// nor conflicted in its attributes. Membership must stay identical: it
    /// defines the conversion policy every lease is published under.
    fn canonical_tracked_paths(
        &self,
        txn: &atomic_core::pristine::ReadTxn,
        visibility: &GraphVisibilityClosure,
    ) -> Result<
        Vec<(
            String,
            crate::change_source::CanonicalTrackedPath,
            OutputItem,
        )>,
        RepositoryError,
    > {
        let cached =
            atomic_core::pristine::CachedGraphTxn::new(txn).map_err(map_file_index_error)?;
        let projection = self.project_tree_for_visibility(&cached, visibility)?;
        let mut canonical = Vec::new();
        for result in txn.iter_tree()? {
            let (path, inode) = result?;
            if txn.is_directory(inode).unwrap_or(false) {
                continue;
            }
            // Staged paths have no graph bytes yet; a position outside this
            // view's closure belongs to another view's file.
            let Some(position) = txn.inode_position(inode)? else {
                continue;
            };
            if !position.change.is_root() && !visibility.contains(position.change) {
                continue;
            }
            let normalized = super::status::normalize_tracked_path(&path, &self.root);
            let Some(item) = normalized
                .to_str()
                .and_then(|path| projection.present.get(path))
            else {
                continue;
            };
            let projected =
                project_inode_attributes(txn, position, visibility.attribute_visibility())?;
            if projected.is_conflicted()
                || projected.materialization.kind == atomic_core::change::InodeKind::Gitlink
            {
                continue;
            }
            canonical.push((
                normalized.to_string_lossy().into_owned(),
                crate::change_source::CanonicalTrackedPath {
                    path: self.worktree_repo_path(txn, &path)?,
                    canonical_mode: projected.materialization.mode,
                    canonical_kind: projected.materialization.kind,
                },
                item.clone(),
            ));
        }
        Ok(canonical)
    }

    /// The physical path status verifies for a stored TREE path. Imported Git
    /// identities are escaped in TREE and decoded only here, under the same
    /// condition as the canonical scan in `status_inner`.
    fn worktree_repo_path(
        &self,
        txn: &atomic_core::pristine::ReadTxn,
        path: &str,
    ) -> Result<RepoPath, RepositoryError> {
        use atomic_core::pristine::GitShaIndexTxnT;
        let decode = self.root.join(".git").symlink_metadata().is_ok()
            && (self.shim_workspace_active()? || !txn.list_git_shas()?.is_empty());
        let normalized = super::status::normalize_tracked_path(path, &self.root);
        let worktree = if decode {
            super::status::tracked_worktree_path(&normalized)
        } else {
            normalized
        };
        RepoPath::from_native(&worktree).map_err(|error| RepositoryError::Output(error.to_string()))
    }

    /// Read one V2 index row. `None` means the caller must rebuild or verify.
    pub fn file_index_v2(
        &self,
        working_copy: WorkingCopyId,
        path: &RepoPath,
    ) -> Result<Option<FileIndexV2Entry>, RepositoryError> {
        let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
        txn.get_file_index_v2(working_copy, path.as_bytes())
            .map_err(map_file_index_error)
    }

    /// Read multiple V2 rows in input order using one pristine table open.
    pub fn file_index_v2_batch(
        &self,
        working_copy: WorkingCopyId,
        paths: &[RepoPath],
    ) -> Result<Vec<Option<FileIndexV2Entry>>, RepositoryError> {
        let keys = paths
            .iter()
            .map(|path| FileIndexV2Key::new(working_copy, path.as_bytes().to_vec()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_file_index_error)?;
        let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
        txn.get_file_index_v2_batch(&keys)
            .map_err(map_file_index_error)
    }

    /// Iterate one working copy's V2 rows in raw path byte order.
    pub fn iter_file_index_v2(
        &self,
        working_copy: WorkingCopyId,
    ) -> Result<Vec<(RepoPath, FileIndexV2Entry)>, RepositoryError> {
        let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
        txn.iter_file_index_v2(working_copy)
            .map_err(map_file_index_error)?
            .into_iter()
            .map(|(path, entry)| {
                RepoPath::new(path)
                    .map(|path| (path, entry))
                    .map_err(map_project_tree_error)
            })
            .collect()
    }

    /// Insert or replace V2 rows in one write transaction.
    pub fn put_file_index_v2_batch(
        &self,
        working_copy: WorkingCopyId,
        entries: &[(RepoPath, FileIndexV2Entry)],
    ) -> Result<(), RepositoryError> {
        let entries = entries
            .iter()
            .map(|(path, entry)| {
                Ok((
                    FileIndexV2Key::new(working_copy, path.as_bytes().to_vec())?,
                    entry.clone(),
                ))
            })
            .collect::<Result<Vec<_>, atomic_core::pristine::PristineError>>()
            .map_err(map_file_index_error)?;
        let mut txn = self.pristine.write_txn().map_err(map_file_index_error)?;
        txn.put_file_index_v2_batch(&entries)
            .map_err(map_file_index_error)?;
        txn.commit().map_err(map_file_index_error)
    }

    /// Apply V2 clean-lease replacements and deletions atomically.
    pub(crate) fn update_file_index_v2_transaction(
        &self,
        working_copy: WorkingCopyId,
        updates: &[(RepoPath, FileIndexV2Entry)],
        deletions: &[RepoPath],
    ) -> Result<(), RepositoryError> {
        if updates.is_empty() && deletions.is_empty() {
            return Ok(());
        }
        // A read-only pristine cannot persist the derived index; the next
        // writable status recomputes it. Failing closed here would turn
        // ordinary read-only opens (status/log/diff) into hard errors.
        if self.pristine.is_read_only() {
            return Ok(());
        }
        let updates = updates
            .iter()
            .map(|(path, entry)| {
                Ok((
                    FileIndexV2Key::new(working_copy, path.as_bytes().to_vec())?,
                    entry.clone(),
                ))
            })
            .collect::<Result<Vec<_>, atomic_core::pristine::PristineError>>()
            .map_err(map_file_index_error)?;
        let deletions = deletions
            .iter()
            .map(|path| FileIndexV2Key::new(working_copy, path.as_bytes().to_vec()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_file_index_error)?;
        let mut txn = self.pristine.write_txn().map_err(map_file_index_error)?;
        txn.put_file_index_v2_batch(&updates)
            .map_err(map_file_index_error)?;
        txn.del_file_index_v2_batch(&deletions)
            .map_err(map_file_index_error)?;
        txn.commit().map_err(map_file_index_error)
    }

    /// Delete V2 rows in one write transaction.
    pub fn delete_file_index_v2_batch(
        &self,
        working_copy: WorkingCopyId,
        paths: &[RepoPath],
    ) -> Result<(), RepositoryError> {
        let keys = paths
            .iter()
            .map(|path| FileIndexV2Key::new(working_copy, path.as_bytes().to_vec()))
            .collect::<Result<Vec<_>, _>>()
            .map_err(map_file_index_error)?;
        self.delete_file_index_v2_keys(keys)
    }

    fn delete_file_index_v2_keys(&self, keys: Vec<FileIndexV2Key>) -> Result<(), RepositoryError> {
        if keys.is_empty() {
            return Ok(());
        }
        let mut txn = self.pristine.write_txn().map_err(map_file_index_error)?;
        txn.del_file_index_v2_batch(&keys)
            .map_err(map_file_index_error)?;
        txn.commit().map_err(map_file_index_error)
    }

    /// Drop the leases of stored `paths` in every working copy.
    ///
    /// Unrecording, reinserting or undoing a change rewrites those paths'
    /// canonical bytes without touching them on disk. A lease whose metadata
    /// still matches would let status report the retained bytes as clean, so
    /// the paths stay uncached until a status verifies them against the new
    /// graph. This mirrors the legacy `FILE_INDEX` cleanup at the same sites.
    pub(super) fn delete_file_index_v2_paths(&self, paths: &[&str]) -> Result<(), RepositoryError> {
        if paths.is_empty() {
            return Ok(());
        }
        let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
        let paths = paths
            .iter()
            .map(|path| self.worktree_repo_path(&txn, path))
            .collect::<Result<Vec<_>, RepositoryError>>()?;
        let keys = txn
            .list_working_copies()?
            .into_iter()
            .flat_map(|record| {
                paths
                    .iter()
                    .map(move |path| FileIndexV2Key::new(record.id, path.as_bytes().to_vec()))
            })
            .collect::<Result<Vec<_>, atomic_core::pristine::PristineError>>()?;
        drop(txn);
        self.delete_file_index_v2_keys(keys)
    }

    /// Backfill scoped legacy FILE_INDEX rows without modifying legacy storage.
    ///
    /// Legacy hashes remain the content identities. Filesystem identity and
    /// nanosecond timestamps are observed with `symlink_metadata`; canonical
    /// mode and kind come from the graph projection for the working copy's
    /// desired view. Missing files are skipped and reported. All graph/legacy
    /// reads finish before the single V2 write transaction begins.
    pub fn backfill_file_index_v2(
        &self,
        working_copy: WorkingCopyId,
        index_write_time: FileIndexTimestamp,
        conversion_policy: Hash,
    ) -> Result<FileIndexV2BackfillOutcome, RepositoryError> {
        let candidates = {
            let txn = self.pristine.read_txn().map_err(map_file_index_error)?;
            let record = txn
                .get_working_copy(working_copy)
                .map_err(map_file_index_error)?
                .ok_or_else(|| {
                    RepositoryError::Database(format!(
                        "working copy {working_copy} is not registered"
                    ))
                })?;
            let view = txn
                .get_view_by_id(record.desired_view)
                .map_err(map_file_index_error)?
                .ok_or_else(|| {
                    RepositoryError::Database(format!(
                        "working copy {working_copy} references missing view {}",
                        record.desired_view
                    ))
                })?;
            let visibility = graph_visibility_closure(&txn, &view)?;
            let legacy = txn.iter_file_index().map_err(map_file_index_error)?;
            let scoped_prefix = format!("{working_copy}\0");
            let mut legacy_by_path = std::collections::BTreeMap::new();
            for (key, seconds, nanoseconds, size, content_id) in &legacy {
                if !key.contains('\0') {
                    legacy_by_path
                        .insert(key.clone(), (*seconds, *nanoseconds, *size, *content_id));
                }
            }
            for (key, seconds, nanoseconds, size, content_id) in legacy {
                if let Some(path) = key.strip_prefix(&scoped_prefix) {
                    legacy_by_path
                        .insert(path.to_string(), (seconds, nanoseconds, size, content_id));
                }
            }
            let mut candidates = Vec::with_capacity(legacy_by_path.len());
            for (path, (_seconds, _nanoseconds, _size, content_id)) in legacy_by_path {
                let inode = txn
                    .get_inode(&path)
                    .map_err(map_file_index_error)?
                    .ok_or_else(|| {
                        RepositoryError::Database(format!(
                            "legacy FILE_INDEX path '{path}' has no graph inode"
                        ))
                    })?;
                let position = txn
                    .inode_position(inode)
                    .map_err(map_file_index_error)?
                    .ok_or_else(|| {
                        RepositoryError::Database(format!(
                            "legacy FILE_INDEX path '{path}' has no graph position"
                        ))
                    })?;
                let projection =
                    project_inode_attributes(&txn, position, visibility.attribute_visibility())
                        .map_err(map_file_index_error)?;
                if projection.is_conflicted() {
                    return Err(RepositoryError::Database(format!(
                        "legacy FILE_INDEX path '{path}' has conflicted canonical attributes"
                    )));
                }
                candidates.push((
                    RepoPath::from_bytes(path.as_bytes()).map_err(map_project_tree_error)?,
                    content_id,
                    projection.materialization,
                ));
            }
            candidates
        };

        let mut outcome = FileIndexV2BackfillOutcome::default();
        let mut entries = Vec::with_capacity(candidates.len());
        for (path, content_id, materialization) in candidates {
            let native_path = self
                .root
                .join(path.to_native().map_err(map_project_tree_error)?);
            let metadata = match std::fs::symlink_metadata(&native_path) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    outcome.missing_on_disk += 1;
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            entries.push((
                path,
                entry_from_metadata(
                    &metadata,
                    content_id,
                    materialization.mode,
                    materialization.kind,
                    index_write_time,
                    conversion_policy,
                )?,
            ));
        }
        outcome.migrated = entries.len();
        self.put_file_index_v2_batch(working_copy, &entries)?;
        Ok(outcome)
    }
}

/// Renders tracked files exactly as the canonical scan in `status_inner`
/// does, so a lease published here carries the content id status compares
/// against: a file's span rendering when it is span-rooted on this view,
/// otherwise its graph rendering.
struct StatusCanonicalContent<'a> {
    txn: &'a atomic_core::pristine::ReadTxn,
    store: &'a ChangeStore,
    visibility: &'a GraphVisibilityClosure,
    external_hashes: HashMap<NodeId, Hash>,
    spans: Option<
        atomic_core::pristine::span_patch_storage::SpanRenderContext<
            'a,
            atomic_core::pristine::ReadTxn,
        >,
    >,
}

impl<'a> StatusCanonicalContent<'a> {
    fn new(
        txn: &'a atomic_core::pristine::ReadTxn,
        store: &'a ChangeStore,
        visibility: &'a GraphVisibilityClosure,
    ) -> Result<Self, RepositoryError> {
        use atomic_core::pristine::{CapabilityTxnT, SPAN_RANGE_CAPABILITY};
        let spans = if txn
            .required_capability_version(SPAN_RANGE_CAPABILITY.id())?
            .is_some()
        {
            Some(
                atomic_core::pristine::span_patch_storage::SpanRenderContext::new(
                    txn, store, visibility,
                )
                .map_err(|error| RepositoryError::Database(error.to_string()))?,
            )
        } else {
            None
        };
        let mut external_hashes = HashMap::new();
        for id in visibility
            .iter_dependency_first()
            .copied()
            .filter(|id| !id.is_root())
        {
            let hash = txn.get_external(id)?.ok_or_else(|| {
                RepositoryError::Database(format!("visible change {} has no hash", id.get()))
            })?;
            external_hashes.insert(id, hash);
        }
        Ok(Self {
            txn,
            store,
            visibility,
            external_hashes,
            spans,
        })
    }

    fn content_id(&self, item: &OutputItem) -> Result<Hash, RepositoryError> {
        if let Some(context) = &self.spans {
            match context.render_if_visible(item.inode) {
                Ok(Some(bytes)) => return Ok(Hash::of(&bytes)),
                Ok(None) => {}
                Err(error) => return Err(RepositoryError::Database(error.to_string())),
            }
        }
        let inode_graph_table = self.txn.open_inode_graph_table()?;
        super::materialize::render_name_conflict_side(
            self.txn,
            self.store,
            &inode_graph_table,
            self.visibility,
            &self.external_hashes,
            None,
            &item.path,
            item.inode,
            item.position,
        )
        .map(|bytes| Hash::of(&bytes))
        .map_err(RepositoryError::Database)
    }
}

#[cfg(unix)]
fn entry_from_metadata(
    metadata: &std::fs::Metadata,
    content_id: Hash,
    canonical_mode: u16,
    canonical_kind: atomic_core::change::InodeKind,
    racy_after: FileIndexTimestamp,
    conversion_policy: Hash,
) -> Result<FileIndexV2Entry, RepositoryError> {
    use std::os::unix::fs::MetadataExt;

    FileIndexV2Entry::complete(
        metadata.dev(),
        metadata.ino(),
        FileIndexTimestamp::new(metadata.mtime(), metadata.mtime_nsec() as u32)
            .map_err(map_file_index_error)?,
        FileIndexTimestamp::new(metadata.ctime(), metadata.ctime_nsec() as u32)
            .map_err(map_file_index_error)?,
        metadata.size(),
        content_id,
        canonical_mode,
        canonical_kind,
        racy_after,
        conversion_policy,
    )
    .map_err(map_file_index_error)
}

#[cfg(not(unix))]
fn entry_from_metadata(
    _metadata: &std::fs::Metadata,
    _content_id: Hash,
    _canonical_mode: u16,
    _canonical_kind: atomic_core::change::InodeKind,
    _racy_after: FileIndexTimestamp,
    _conversion_policy: Hash,
) -> Result<FileIndexV2Entry, RepositoryError> {
    Err(RepositoryError::Database(
        "FILE_INDEX_V2 filesystem identity backfill is unsupported on this platform".into(),
    ))
}

fn map_file_index_error(error: atomic_core::pristine::PristineError) -> RepositoryError {
    RepositoryError::Database(error.to_string())
}

fn map_project_tree_error(error: ProjectTreeError) -> RepositoryError {
    RepositoryError::Database(error.to_string())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::record::RecordOptions;
    use crate::status::{FileStatus, StatusOptions};
    use atomic_core::change::ChangeHeader;
    use atomic_core::pristine::TreeTxnT;
    use tempfile::tempdir;

    fn seed_fixture(
        files: &[(&str, &[u8])],
    ) -> (
        tempfile::TempDir,
        Repository,
        ProjectTree,
        VerifiedProspectiveEquivalence,
    ) {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        for (path, bytes) in files {
            std::fs::write(dir.path().join(path), bytes).unwrap();
            repo.add(wc, path, TrackingOptions::default()).unwrap();
        }
        repo.record(
            wc,
            ChangeHeader::new("seed canonical files"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap();
        let keys: Vec<_> = repo
            .iter_file_index_v2(wc)
            .unwrap()
            .into_iter()
            .map(|(path, _)| path)
            .collect();
        repo.delete_file_index_v2_batch(wc, &keys).unwrap();
        let project = repo
            .project_tree(
                repo.current_view(),
                &ConversionPolicy::new(atomic_core::operation::GitHashAlgorithm::Sha1),
            )
            .unwrap();
        let proof = verify_prospective_equivalence(&project, &project.git.root).unwrap();
        (dir, repo, project, proof)
    }

    #[test]
    fn verified_import_seed_populates_v2_before_first_status_including_private_paths() {
        let (_dir, repo, project, proof) = seed_fixture(&[
            ("clean.txt", b"canonical\n"),
            ("100%.txt", b"literal percent\n"),
            (".atomicignore", b".atomic\n.git\n"),
            ("empty", b""),
            ("binary", b"\0\xff\0"),
        ]);
        let wc = repo.require_working_copy_id().unwrap();
        assert!(repo.iter_file_index_v2(wc).unwrap().is_empty());
        let outcome = repo
            .seed_verified_import_file_index_v2(wc, &project, &proof)
            .unwrap();
        assert_eq!(
            outcome,
            FileIndexV2SeedOutcome {
                seeded: 5,
                uncached: 0
            }
        );
        assert_eq!(repo.iter_file_index_v2(wc).unwrap().len(), 5);
        let status = repo.status(wc, StatusOptions::default()).unwrap();
        assert!(status.is_clean());
        assert_eq!(status.change_source_metrics().unwrap().content_reads, 0);
        assert_eq!(status.change_source_metrics().unwrap().valid_lease_hits, 5);
    }

    #[test]
    fn verified_import_seed_never_blesses_dirty_missing_mode_or_type_changes() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, repo, project, proof) = seed_fixture(&[
            ("clean", b"canonical"),
            ("dirty", b"canonical"),
            ("missing", b"canonical"),
            ("mode", b"canonical"),
            ("kind", b"canonical"),
        ]);
        let wc = repo.require_working_copy_id().unwrap();
        repo.seed_verified_import_file_index_v2(wc, &project, &proof)
            .unwrap();
        std::fs::write(dir.path().join("dirty"), b"dirty now").unwrap();
        std::fs::remove_file(dir.path().join("missing")).unwrap();
        std::fs::set_permissions(
            dir.path().join("mode"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::remove_file(dir.path().join("kind")).unwrap();
        std::os::unix::fs::symlink("clean", dir.path().join("kind")).unwrap();
        let result = repo
            .seed_verified_import_file_index_v2(wc, &project, &proof)
            .unwrap();
        assert_eq!(
            result,
            FileIndexV2SeedOutcome {
                seeded: 1,
                uncached: 4
            }
        );
        let rows = repo.iter_file_index_v2(wc).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0.as_bytes(), b"clean");
        let status = repo.status(wc, StatusOptions::default()).unwrap();
        for (path, expected) in [
            ("dirty", FileStatus::Modified),
            ("missing", FileStatus::Deleted),
            ("mode", FileStatus::PermissionsChanged),
            ("kind", FileStatus::TypeChanged),
        ] {
            assert_eq!(
                status.get(std::path::Path::new(path)).unwrap().status(),
                expected
            );
        }
    }

    struct MutatingSeedProvider {
        mutate: std::path::PathBuf,
        policy: bool,
        replace: bool,
        advance: Option<(
            std::sync::Arc<atomic_core::pristine::Pristine>,
            String,
            Hash,
        )>,
        done: std::sync::atomic::AtomicBool,
    }

    impl crate::change_source::FilesystemProvider for MutatingSeedProvider {
        fn observe(
            &self,
            root: &Path,
            path: &RepoPath,
            reason: crate::change_source::ChangeCandidateReason,
        ) -> Result<crate::change_source::ChangeCandidate, crate::change_source::ChangeSourceError>
        {
            crate::change_source::FilesystemProvider::observe(
                &crate::change_source::RealFilesystemProvider,
                root,
                path,
                reason,
            )
        }
        fn canonical_content_id(
            &self,
            file: &crate::change_source::ObservedFile,
            path: &RepoPath,
            filter: &dyn crate::ContentFilter,
        ) -> Result<crate::change_source::CanonicalContentId, crate::change_source::ChangeSourceError>
        {
            let result = crate::change_source::FilesystemProvider::canonical_content_id(
                &crate::change_source::RealFilesystemProvider,
                file,
                path,
                filter,
            )?;
            if !self.done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                if let Some((pristine, parent, hash)) = &self.advance {
                    let mut txn = pristine.write_txn().unwrap();
                    let id = txn.register_change(hash).unwrap();
                    txn.put_change_deps(id, &[]).unwrap();
                    let mut view = txn.get_view(parent).unwrap().unwrap();
                    txn.put_change(&mut view, id, hash).unwrap();
                    txn.update_view(&view).unwrap();
                    txn.commit().unwrap();
                } else if self.policy {
                    let mut bytes = std::fs::read(&self.mutate).unwrap();
                    bytes.extend_from_slice(b"\n# changed during seed\n");
                    std::fs::write(&self.mutate, bytes).unwrap();
                } else if self.replace {
                    let replacement = self.mutate.with_extension("replacement");
                    std::fs::write(&replacement, b"canonical").unwrap();
                    std::fs::rename(replacement, &self.mutate).unwrap();
                } else {
                    std::fs::write(&self.mutate, b"changed during seed").unwrap();
                }
            }
            Ok(result)
        }
    }

    #[test]
    fn verified_import_seed_detects_worktree_and_policy_mutation_during_hashing() {
        for (policy, replace) in [(false, false), (false, true), (true, false)] {
            let (dir, repo, project, proof) = seed_fixture(&[("clean", b"canonical")]);
            let wc = repo.require_working_copy_id().unwrap();
            let provider = MutatingSeedProvider {
                mutate: if policy {
                    repo.config_path()
                } else {
                    dir.path().join("clean")
                },
                policy,
                replace,
                advance: None,
                done: std::sync::atomic::AtomicBool::new(false),
            };
            let result = repo
                .seed_verified_import_file_index_v2_with_provider(wc, &project, &proof, &provider);
            if policy {
                assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("conversion policy changed"));
            } else {
                assert_eq!(
                    result.unwrap(),
                    FileIndexV2SeedOutcome {
                        seeded: 0,
                        uncached: 1
                    }
                );
            }
            assert!(repo.iter_file_index_v2(wc).unwrap().is_empty());
        }
    }

    #[test]
    fn verified_import_seed_rejects_mismatched_proof_and_stale_graph_projection() {
        let (dir, repo, project, proof) = seed_fixture(&[("clean", b"canonical")]);
        let wc = repo.require_working_copy_id().unwrap();
        let mut other = project.clone();
        other.manifest.entries[0].repository_bytes = b"forged".to_vec().into();
        assert!(repo
            .seed_verified_import_file_index_v2(wc, &other, &proof)
            .is_err());
        assert!(repo.iter_file_index_v2(wc).unwrap().is_empty());
        std::fs::write(dir.path().join("clean"), b"new canonical").unwrap();
        repo.record(
            wc,
            ChangeHeader::new("advance"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap();
        let rows = repo.iter_file_index_v2(wc).unwrap();
        assert!(repo
            .seed_verified_import_file_index_v2(wc, &project, &proof)
            .unwrap_err()
            .to_string()
            .contains("stale"));
        assert_eq!(repo.iter_file_index_v2(wc).unwrap(), rows);
    }

    #[test]
    fn verified_import_seed_rejects_parent_change_with_unchanged_child_merkle() {
        use atomic_core::change::Change;
        let (_dir, mut repo, _, _) = seed_fixture(&[("clean", b"canonical")]);
        let wc = repo.require_working_copy_id().unwrap();
        let parent_name = repo.current_view().to_string();
        repo.create_draft_view("child", &parent_name).unwrap();
        repo.set_current_view(wc, "child").unwrap();
        let policy = ConversionPolicy::new(atomic_core::operation::GitHashAlgorithm::Sha1);
        let project = repo.project_tree("child", &policy).unwrap();
        let proof = verify_prospective_equivalence(&project, &project.git.root).unwrap();
        let before = repo.view_identity("child").unwrap();
        // A metadata-only ancestor change changes effective identity without
        // altering either the child's own Merkle or the physical file bytes.
        let hash = repo
            .save_change(&Change::empty(ChangeHeader::new("parent advance")))
            .unwrap();
        let provider = MutatingSeedProvider {
            mutate: repo.root().join("clean"),
            policy: false,
            replace: false,
            advance: Some((repo.pristine.clone(), parent_name, hash)),
            done: std::sync::atomic::AtomicBool::new(false),
        };
        let result =
            repo.seed_verified_import_file_index_v2_with_provider(wc, &project, &proof, &provider);
        let after = repo.view_identity("child").unwrap();
        assert_eq!(before.merkle, after.merkle);
        assert_ne!(before.set_id, after.set_id);
        assert!(result
            .unwrap_err()
            .to_string()
            .contains("projection changed during verification"));
        assert!(repo.iter_file_index_v2(wc).unwrap().is_empty());
    }

    #[test]
    fn verified_import_seed_leaves_future_mtime_uncached() {
        let (dir, repo, project, proof) = seed_fixture(&[("clean", b"canonical")]);
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("clean"))
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(120)),
        )
        .unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        assert_eq!(
            repo.seed_verified_import_file_index_v2(wc, &project, &proof)
                .unwrap(),
            FileIndexV2SeedOutcome {
                seeded: 0,
                uncached: 1
            }
        );
        assert!(repo.iter_file_index_v2(wc).unwrap().is_empty());
    }

    fn record_all(repo: &Repository, working_copy: WorkingCopyId, message: &str) -> RecordOutcome {
        repo.record(
            working_copy,
            ChangeHeader::new(message),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap()
    }

    /// The first status after a record must find every canonical file leased.
    fn assert_fully_leased(repo: &Repository, working_copy: WorkingCopyId, tracked: usize) {
        let status = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert!(status.entries().is_empty(), "{:?}", status.entries());
        let metrics = status.change_source_metrics().unwrap();
        assert_eq!(
            metrics.content_reads, 0,
            "the first status after a record must not read unchanged files"
        );
        assert_eq!(metrics.valid_lease_hits, tracked);
    }

    #[test]
    fn record_publishes_clean_leases_for_the_files_it_records() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        for (path, bytes) in [
            ("a.txt", &b"alpha\n"[..]),
            ("src/b.txt", &b"beta\n"[..]),
            ("src/c.txt", &b"gamma\n"[..]),
        ] {
            std::fs::write(dir.path().join(path), bytes).unwrap();
            repo.add(working_copy, path, TrackingOptions::default())
                .unwrap();
        }

        // A record is the first writable command after `init`; nothing else
        // has had a chance to seed V2 rows for these files.
        record_all(&repo, working_copy, "seed");
        assert_eq!(repo.iter_file_index_v2(working_copy).unwrap().len(), 3);
        assert_fully_leased(&repo, working_copy, 3);

        // A newly recorded file had no row, and one missing row invalidates
        // every lease until a writable status happens to run.
        std::fs::write(dir.path().join("src/new.txt"), b"new\n").unwrap();
        repo.add(working_copy, "src/new.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "add new.txt");
        let added = RepoPath::from_bytes(b"src/new.txt").unwrap();
        assert!(
            repo.file_index_v2(working_copy, &added).unwrap().is_some(),
            "record must publish the added file's row itself"
        );
        assert_fully_leased(&repo, working_copy, 4);

        // An edited file's row described the pre-record bytes; the record
        // that made it clean must replace it.
        std::fs::write(dir.path().join("a.txt"), b"alpha edited\n").unwrap();
        record_all(&repo, working_copy, "edit a.txt");
        assert_fully_leased(&repo, working_copy, 4);
    }

    /// Every lease `record` publishes must be the row status itself would
    /// write: the same canonical content id, attributes and policy. Perturb
    /// the file's metadata so the next status re-verifies it, then compare.
    #[test]
    fn record_publishes_the_rows_status_verifies() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/kept.txt"), b"kept\n").unwrap();
        repo.add(working_copy, "src/kept.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "seed");
        std::fs::write(dir.path().join("src/added.txt"), b"added\n").unwrap();
        repo.add(working_copy, "src/added.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "add");
        let path = RepoPath::from_bytes(b"src/added.txt").unwrap();
        let published = repo.file_index_v2(working_copy, &path).unwrap().unwrap();

        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(dir.path().join("src/added.txt"))
            .unwrap();
        file.set_times(
            std::fs::FileTimes::new()
                .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(3600)),
        )
        .unwrap();
        let status = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert!(status.entries().is_empty());
        assert_eq!(status.change_source_metrics().unwrap().content_reads, 1);
        let verified = repo.file_index_v2(working_copy, &path).unwrap().unwrap();
        assert_eq!(verified.content_id, published.content_id);
        assert_eq!(verified.canonical_mode, published.canonical_mode);
        assert_eq!(verified.canonical_kind, published.canonical_kind);
        assert_eq!(verified.conversion_policy, published.conversion_policy);
    }

    /// A lease may only cover bytes that match the recorded content.
    #[test]
    fn record_never_publishes_a_lease_for_dirty_or_unstable_bytes() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        let native = dir.path().join("tracked.txt");
        std::fs::write(&native, b"canonical").unwrap();
        repo.add(working_copy, "tracked.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "seed");
        let path = RepoPath::from_bytes(b"tracked.txt").unwrap();
        let state = repo.view_identity(repo.current_view()).unwrap().merkle;
        let publish = |provider: &dyn crate::change_source::FilesystemProvider| {
            repo.delete_file_index_v2_batch(working_copy, std::slice::from_ref(&path))
                .unwrap();
            repo.publish_recorded_file_index_v2_with_provider(
                working_copy,
                repo.current_view(),
                state,
                &["tracked.txt"],
                &[],
                provider,
            )
            .unwrap()
        };

        // Edited after the record: the bytes no longer match the graph.
        std::fs::write(&native, b"edited after record").unwrap();
        assert_eq!(
            publish(&crate::change_source::RealFilesystemProvider),
            FileIndexV2SeedOutcome {
                seeded: 0,
                uncached: 1
            }
        );
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_none());
        let status = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert_eq!(
            status
                .get(std::path::Path::new("tracked.txt"))
                .unwrap()
                .status(),
            FileStatus::Modified
        );

        // Replaced while being hashed: the bytes are canonical again, but the
        // observation is unstable, so it stays uncached.
        std::fs::write(&native, b"canonical").unwrap();
        let provider = MutatingSeedProvider {
            mutate: native,
            policy: false,
            replace: true,
            advance: None,
            done: std::sync::atomic::AtomicBool::new(false),
        };
        assert_eq!(
            publish(&provider),
            FileIndexV2SeedOutcome {
                seeded: 0,
                uncached: 1
            }
        );
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_none());
        let status = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert!(status.entries().is_empty());
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_some());
    }

    #[test]
    fn recorded_deletion_removes_the_file_lease() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(dir.path().join("gone.txt"), b"gone\n").unwrap();
        repo.add(working_copy, "gone.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "seed");
        let path = RepoPath::from_bytes(b"gone.txt").unwrap();
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_some());

        std::fs::remove_file(dir.path().join("gone.txt")).unwrap();
        record_all(&repo, working_copy, "delete");
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_none());
        assert_fully_leased(&repo, working_copy, 0);
    }

    /// The first file of a new directory adds a `.gitattributes` input to the
    /// conversion policy, so every lease written before it no longer matches
    /// the fingerprint the next status computes.
    #[test]
    fn record_reverifies_leases_the_new_conversion_policy_invalidates() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(dir.path().join("kept.txt"), b"kept\n").unwrap();
        repo.add(working_copy, "kept.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "seed");
        assert_fully_leased(&repo, working_copy, 1);

        std::fs::create_dir(dir.path().join("new")).unwrap();
        std::fs::write(dir.path().join("new/added.txt"), b"added\n").unwrap();
        repo.add(working_copy, "new/added.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "add in a new directory");
        assert_eq!(repo.iter_file_index_v2(working_copy).unwrap().len(), 2);
        assert_fully_leased(&repo, working_copy, 2);
    }

    /// Unrecording or undoing a record changes canonical bytes without touching
    /// the file, which keeps holding the edit: its fresh lease must not survive.
    #[test]
    fn unrecord_and_undo_drop_the_lease_of_retained_bytes() {
        let dir = tempdir().unwrap();
        let mut repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(dir.path().join("tracked.txt"), b"one\n").unwrap();
        repo.add(working_copy, "tracked.txt", TrackingOptions::default())
            .unwrap();
        record_all(&repo, working_copy, "seed");
        let path = RepoPath::from_bytes(b"tracked.txt").unwrap();

        for (message, undo) in [("edit a", false), ("edit b", true)] {
            std::fs::write(dir.path().join("tracked.txt"), b"one\ntwo\n").unwrap();
            let outcome = record_all(&repo, working_copy, message);
            assert!(repo.file_index_v2(working_copy, &path).unwrap().is_some());
            if undo {
                repo.undo_operation(working_copy, None).unwrap();
            } else {
                repo.unrecord(outcome.hash(), UnrecordOptions::default())
                    .unwrap();
            }
            assert!(
                repo.file_index_v2(working_copy, &path).unwrap().is_none(),
                "the retained edit must not keep a clean lease (undo={undo})"
            );
            let status = repo
                .status(working_copy, StatusOptions::tracked_only())
                .unwrap();
            assert_eq!(
                status
                    .get(std::path::Path::new("tracked.txt"))
                    .unwrap()
                    .status(),
                FileStatus::Modified
            );
        }
    }

    #[test]
    fn status_cold_backfills_v2_and_warm_status_stays_clean() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(dir.path().join("tracked.txt"), b"canonical").unwrap();
        repo.add(working_copy, "tracked.txt", TrackingOptions::default())
            .unwrap();
        repo.record(
            working_copy,
            ChangeHeader::new("seed"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap();

        let path = RepoPath::from_bytes(b"tracked.txt").unwrap();
        // The record above published this file's lease itself; remove it to
        // exercise status's own cold backfill, which older repositories and
        // leases a record could not verify still rely on.
        repo.delete_file_index_v2_batch(working_copy, std::slice::from_ref(&path))
            .unwrap();
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_none());
        let cold = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert!(cold.entries().is_empty());
        assert!(repo.file_index_v2(working_copy, &path).unwrap().is_some());
        let warm = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert!(warm.entries().is_empty());
        let metrics = warm.change_source_metrics().unwrap();
        assert_eq!(
            metrics.content_reads, 0,
            "warm status must not re-read clean content when watchers fall back to a scan"
        );
        assert_eq!(metrics.valid_lease_hits, 1);
    }

    #[test]
    fn status_rehashes_same_size_content_with_restored_mtime() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        let native = dir.path().join("tracked.txt");
        std::fs::write(&native, b"abcdefgh").unwrap();
        repo.add(working_copy, "tracked.txt", TrackingOptions::default())
            .unwrap();
        repo.record(
            working_copy,
            ChangeHeader::new("seed"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap();
        repo.status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        let original_mtime = std::fs::metadata(&native).unwrap().modified().unwrap();

        std::fs::write(&native, b"ABCDEFGH").unwrap();
        let file = std::fs::OpenOptions::new()
            .write(true)
            .open(&native)
            .unwrap();
        file.set_times(std::fs::FileTimes::new().set_modified(original_mtime))
            .unwrap();

        let status = repo
            .status(working_copy, StatusOptions::tracked_only())
            .unwrap();
        assert_eq!(
            status
                .get(std::path::Path::new("tracked.txt"))
                .unwrap()
                .status(),
            FileStatus::Modified
        );
    }

    #[test]
    fn legacy_backfill_observes_disk_reopens_and_preserves_legacy_row() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(dir.path().join("tracked.txt"), b"same-size").unwrap();
        repo.add(working_copy, "tracked.txt", TrackingOptions::default())
            .unwrap();
        repo.record(
            working_copy,
            ChangeHeader::new("seed"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap();

        {
            let mut txn = repo.pristine.write_txn().unwrap();
            let scoped = txn
                .get_working_copy_file_index(working_copy, "tracked.txt")
                .unwrap()
                .unwrap();
            txn.put_file_index("tracked.txt", scoped.0, scoped.1, scoped.2, &scoped.3)
                .unwrap();
            txn.del_working_copy_file_index(working_copy, "tracked.txt")
                .unwrap();
            txn.commit().unwrap();
        }
        let legacy_before = {
            let txn = repo.pristine.read_txn().unwrap();
            txn.get_file_index("tracked.txt").unwrap().unwrap()
        };
        let boundary = FileIndexTimestamp::new(i64::MAX - 1, 999_999_999).unwrap();
        let policy = Hash::of(b"conversion policy");
        let outcome = repo
            .backfill_file_index_v2(working_copy, boundary, policy)
            .unwrap();
        assert_eq!(outcome.migrated, 1);
        assert_eq!(outcome.missing_on_disk, 0);

        let path = RepoPath::from_bytes(b"tracked.txt").unwrap();
        let row = repo.file_index_v2(working_copy, &path).unwrap().unwrap();
        assert!(row.is_complete());
        assert_eq!(row.content_id, Some(legacy_before.3));
        assert_eq!(row.size, Some(9));
        assert_eq!(row.conversion_policy, Some(policy));
        assert_eq!(
            row.canonical_kind,
            Some(atomic_core::change::InodeKind::Regular)
        );
        assert_eq!(row.canonical_mode, Some(0o644));

        let legacy_after = {
            let txn = repo.pristine.read_txn().unwrap();
            txn.get_file_index("tracked.txt").unwrap().unwrap()
        };
        assert_eq!(legacy_after, legacy_before);

        drop(repo);
        let reopened = Repository::open(dir.path()).unwrap();
        assert_eq!(
            reopened.file_index_v2(working_copy, &path).unwrap(),
            Some(row)
        );
    }
}
