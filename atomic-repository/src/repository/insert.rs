use super::*;
use atomic_core::operation::{
    ActorRef, MetadataTarget, MetadataTransition, MetadataValue, OperationKind, OperationScope,
    RepoStateRef, ViewStateRef,
};

pub(super) fn validate_import_deleted_paths(
    change: &Change,
    deleted_paths: &[String],
) -> Result<(), RepositoryError> {
    for path in deleted_paths {
        let structural_delete = change.hunks().iter().any(|operation| {
            matches!(
                operation,
                GraphOp::FileDel { path: deleted, .. } | GraphOp::DirDel { path: deleted, .. }
                    if deleted == path
            )
        });
        if !structural_delete {
            return Err(RepositoryError::InvalidOperation {
                message: format!(
                    "imported deletion '{path}' must be encoded as a canonical FileDel or DirDel before persistence"
                ),
            });
        }
    }
    Ok(())
}

use crate::apply::{
    filter_missing_in_view, get_missing_changes, get_view_changes as get_view_changes_fn,
    write_change_to_graph, CrossViewInsertOptions, CrossViewInsertOutcome, InsertOptions,
    InsertOutcome, InsertStats,
};

use atomic_core::change::{ChangeHeader, Insertion};
use atomic_core::pristine::InodeGraphOps;
use atomic_core::types::{ChangePosition, EdgeFlags, GraphNode, SerializedGraphEdge};
use std::collections::{HashMap, HashSet};

impl Repository {
    // Inspect the complete closure before acquiring a reentrant operation lock.
    fn span_in_closure(&self, roots: &[Hash]) -> Result<bool, RepositoryError> {
        let mut pending = roots.to_vec();
        let mut seen = HashSet::new();
        let mut has_spans = false;
        while let Some(hash) = pending.pop() {
            if !seen.insert(hash) {
                continue;
            }
            let change = self.load_change(&hash)?;
            has_spans |= change.hashed.span.is_some();
            pending.extend_from_slice(change.dependencies());
        }
        Ok(has_spans)
    }

    // Simulate the entire closure in an aborted transaction before preparing
    // any operation. This validates incoming indexes and the prospective
    // render without publishing a partial multi-change insertion.
    fn preflight_span_references(
        &self,
        view_name: &str,
        roots: &[Hash],
        require_existing_dependencies: bool,
    ) -> Result<(), RepositoryError> {
        use atomic_core::change::span_patch::{ExternalFile, SpanOp};
        use atomic_core::pristine::span_patch_storage::{SpanPatchReadTxn, SpanRenderContext};
        use atomic_core::pristine::{CapabilityTxnT, PathClaimMutTxnT, SPAN_RANGE_CAPABILITY};

        // Observe-mode callers hold a shared read-only database lock, which
        // excludes writers for the lifetime of this simulation. Preserve the
        // complete preflight (including unapplied dependencies) on a private
        // snapshot instead of making Observe writable or skipping validation.
        // A reflink is cheap where supported; the portable fallback copies the
        // database. The tuple order closes redb before deleting its directory,
        // including on errors and on Windows.
        let scratch = if self.pristine.is_read_only() {
            let directory = tempfile::Builder::new()
                .prefix("atomic-span-preview-")
                .tempdir()?;
            let path = directory.path().join(super::DATABASE_FILE);
            reflink_copy::reflink_or_copy(self.database_path(), &path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            }
            #[cfg(windows)]
            {
                let mut permissions = std::fs::metadata(&path)?.permissions();
                permissions.set_readonly(false);
                std::fs::set_permissions(&path, permissions)?;
            }
            let pristine = atomic_core::pristine::Pristine::open_existing(&path)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            Some((pristine, directory))
        } else {
            None
        };
        let pristine = scratch
            .as_ref()
            .map(|(pristine, _directory)| pristine)
            .unwrap_or(&self.pristine);
        let mut txn = pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.enable_abort_only_allocations()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.get_view(view_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: view_name.to_string(),
            })?;
        if require_existing_dependencies {
            for hash in roots {
                let change = self.load_change(hash)?;
                for dep in change.dependencies() {
                    let id = txn
                        .get_internal(dep)
                        .map_err(|e| RepositoryError::Database(e.to_string()))?;
                    if !matches!(id, Some(id) if txn.was_change_applied(id).map_err(|e| RepositoryError::Database(e.to_string()))?)
                    {
                        return Err(RepositoryError::Apply(format!(
                            "missing applied dependency {}",
                            dep.to_base32()
                        )));
                    }
                }
            }
        }
        let mut stack: Vec<_> = roots.iter().rev().map(|hash| (*hash, false)).collect();
        let mut active = HashSet::new();
        let mut done = HashSet::new();
        let mut ordered = Vec::new();
        while let Some((hash, expanded)) = stack.pop() {
            if expanded {
                active.remove(&hash);
                if done.insert(hash) {
                    ordered.push(hash);
                }
                continue;
            }
            if done.contains(&hash) {
                continue;
            }
            if !active.insert(hash) {
                return Err(RepositoryError::Apply("cyclic change dependency".into()));
            }
            // A change's identity is the hash of its stored encoding. One
            // recorded before file-header version 2 gets a different hash when
            // the current writer re-encodes it, so the stored bytes are what
            // is checked against the requested hash.
            let verified = self
                .change_store
                .load_verified_change(&hash, None)
                .map_err(|e| match e {
                    ChangeStoreError::NotFound { hash } => RepositoryError::ChangeNotFound { hash },
                    ChangeStoreError::HashMismatch { .. } => {
                        RepositoryError::Apply("change hash mismatch".into())
                    }
                    other => RepositoryError::Database(other.to_string()),
                })?;
            let change = verified.change();
            stack.push((hash, true));
            for dep in change.dependencies().iter().rev() {
                stack.push((*dep, false));
            }
        }
        let mut inodes = HashSet::new();
        let preserve = view_name != self.current_view;
        let options = InsertOptions::default().view(view_name);
        for hash in ordered {
            let change = self.load_change(&hash)?;
            let existing = txn
                .get_internal(&hash)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let applied = match existing {
                Some(id) => txn
                    .was_change_applied(id)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?,
                None => false,
            };
            if let Some(patch) = &change.hashed.span {
                let capability = txn
                    .required_capability_version(SPAN_RANGE_CAPABILITY.id())
                    .map_err(|e| RepositoryError::Database(e.to_string()))?;
                let indexed = match existing {
                    Some(id) => txn
                        .span_change_indexed(id)
                        .map_err(|e| RepositoryError::Database(e.to_string()))?,
                    None => false,
                };
                if applied != indexed {
                    return Err(RepositoryError::Apply(
                        "Invalid change: span changes require a span-aware repository writer"
                            .into(),
                    ));
                }
                if capability != Some(SPAN_RANGE_CAPABILITY.minimum_version())
                    && !(capability == Some(2) && patch.version == 1 && applied && indexed)
                {
                    return Err(RepositoryError::Apply(
                        "span index has no matching repository capability".into(),
                    ));
                }
            }
            let id = txn
                .register_change(&hash)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.put_change_deps(id, change.dependencies())
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            if applied && is_graph_only_git_span(&change) {
                index_replayed_git_span(&mut txn, id, hash, &change, false)?;
            }
            let view = txn
                .get_view(view_name)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .unwrap();
            let membership = txn
                .view_membership_set(&view)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            if !membership.contains(id) {
                self.ensure_change_allowed_in_view(&txn, view_name, &change)?;
                let projected_change = if applied {
                    Change::empty(ChangeHeader::new("insert replay (no tree ops)"))
                } else {
                    change.clone()
                };
                let projection = self.plan_tree_projection(
                    &mut txn,
                    id,
                    hash,
                    &projected_change,
                    &[],
                    preserve,
                )?;
                projection.apply_prerequisites(&mut txn)?;
                if change.hashed.span.is_some() && !applied {
                    write_recorded_graph_and_spans(
                        self, &mut txn, view_name, id, &hash, &change, &options,
                    )?;
                } else if change.hashed.span.is_some() {
                    crate::apply::write_span_hunks_with_index(
                        &mut txn, view_name, id, &hash, &change, &options, true,
                    )
                    .map_err(|e| RepositoryError::Apply(e.to_string()))?;
                } else {
                    write_change_to_graph(
                        &mut txn, view_name, id, &hash, &change, &options, applied,
                    )
                    .map_err(|e| RepositoryError::Apply(e.to_string()))?;
                }
                // apply_tree_projection persists a filesystem journal; preview
                // only records the equivalent immutable claim events in redb.
                for entry in super::name_resolution::path_claim_events_for_change(
                    &txn,
                    id,
                    &projected_change,
                )? {
                    txn.put_path_claim(&entry.path, &entry.event)
                        .map_err(|e| RepositoryError::Database(e.to_string()))?;
                }
            } else if !applied {
                return Err(RepositoryError::Apply(
                    "visible change is not in the ambient graph".into(),
                ));
            }
            if let Some(patch) = &change.hashed.span {
                for op in &patch.ops {
                    let file = match op {
                        SpanOp::Root { ordinal, .. } => ExternalFile {
                            owner: hash,
                            ordinal: *ordinal,
                        },
                        SpanOp::Edit { file, .. } => file.clone(),
                    };
                    let inode = txn
                        .span_file_inode(&file)
                        .map_err(|e| RepositoryError::Database(e.to_string()))?
                        .ok_or_else(|| {
                            RepositoryError::Apply("span file mapping missing".into())
                        })?;
                    inodes.insert(inode);
                }
            }
        }
        if !inodes.is_empty() {
            let view = txn
                .get_view(view_name)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .unwrap();
            let visibility = graph_visibility_closure(&txn, &view)?;
            let projection = self.project_tree_for_visibility(&txn, &visibility)?;
            for (path, conflict) in &projection.name_conflicts {
                for side in &conflict.sides {
                    if txn
                        .span_root(side.inode)
                        .map_err(|e| RepositoryError::Database(e.to_string()))?
                        .is_some_and(|root| visibility.contains(NodeId::new(root[0])))
                    {
                        return Err(RepositoryError::Apply(format!(
                            "cannot materialize span-backed name conflict at '{path}'"
                        )));
                    }
                }
            }
            let context = SpanRenderContext::new(&txn, &self.change_store, &visibility)
                .map_err(|e| RepositoryError::Apply(e.to_string()))?;
            let live: HashSet<_> = projection
                .present_metadata
                .values()
                .map(|claim| claim.inode)
                .collect();
            let mut deleted: HashMap<Inode, Vec<Hash>> = HashMap::new();
            for absent in projection.absent_metadata.values() {
                if !absent.directory && !absent.deleted_by.is_empty() {
                    deleted
                        .entry(absent.inode)
                        .or_default()
                        .extend(&absent.deleted_by);
                }
            }
            let mut historical_groups: std::collections::BTreeMap<Vec<Hash>, Vec<Inode>> =
                std::collections::BTreeMap::new();
            for inode in inodes {
                // Earlier span edits need not remain renderable after a later
                // whole-file deletion. Only a graph-proven final tombstone can
                // move validation to the deletion's prerequisite state. Missing
                // names and live files still undergo final-state validation.
                if !live.contains(&inode) {
                    if let Some(mut deletions) = deleted.remove(&inode) {
                        deletions.sort();
                        deletions.dedup();
                        historical_groups.entry(deletions).or_default().push(inode);
                        continue;
                    }
                }
                context
                    .render(inode)
                    .map_err(|e| RepositoryError::Apply(e.to_string()))?;
            }
            // Files deleted by the same patch share one validated historical
            // context; do not rebuild the whole closure separately per file.
            for (deletions, inodes) in historical_groups {
                let baseline = super::record::visibility_before_deletions(&txn, &deletions)
                    .map_err(|e| RepositoryError::Apply(e.to_string()))?;
                let historical = SpanRenderContext::new(&txn, &self.change_store, &baseline)
                    .map_err(|e| RepositoryError::Apply(e.to_string()))?;
                for inode in inodes {
                    historical
                        .render(inode)
                        .map_err(|e| RepositoryError::Apply(e.to_string()))?;
                }
            }
        }
        txn.abort()
            .map_err(|e| RepositoryError::Database(e.to_string()))
    }
}

pub(super) fn write_recorded_graph_and_spans(
    repository: &Repository,
    txn: &mut atomic_core::pristine::WriteTxn<'_>,
    view_name: &str,
    change_id: NodeId,
    hash: &Hash,
    change: &Change,
    options: &InsertOptions,
) -> Result<InsertOutcome, RepositoryError> {
    let Some(patch) = &change.hashed.span else {
        return write_change_to_graph(txn, view_name, change_id, hash, change, options, false)
            .map_err(|error| RepositoryError::Apply(error.to_string()));
    };
    if change.file_ops().iter().any(|ops| {
        matches!(
            ops.trunk_op(),
            Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { .. })
        )
    }) {
        use atomic_core::pristine::{CapabilityMutTxnT, SPAN_PROJECTED_SEMANTICS_CAPABILITY};
        txn.put_required_capability(SPAN_PROJECTED_SEMANTICS_CAPABILITY)?;
    }
    use atomic_core::change::span_patch::SpanOp;
    use atomic_core::pristine::{span_patch_storage::SpanPatchReadTxn, CrdtTxnT};
    atomic_core::pristine::span_patch_storage::prepare_legacy_files(
        txn,
        &repository.change_store,
        change,
    )
    .map_err(|e| RepositoryError::Apply(e.to_string()))?;
    let semantic = atomic_core::change::span_patch::localize_file_ops(txn, change)
        .map_err(|error| RepositoryError::Apply(error.to_string()))?;
    let graph_only_git = is_graph_only_git_span(change);
    let projected: Vec<_> = semantic
        .iter()
        .filter_map(|ops| match ops.trunk_op() {
            Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { file, .. }) => Some((ops, file)),
            _ => None,
        })
        .collect();
    if !projected.is_empty() {
        let mut ids = Vec::new();
        for hash in change.dependencies() {
            ids.push(txn.get_internal(hash)?.ok_or_else(|| {
                RepositoryError::Apply("projected semantic dependency missing".into())
            })?);
        }
        let membership = atomic_core::pristine::ViewMembershipSet::from_ordered(ids);
        let visibility = super::filter::graph_visibility_from_membership(txn, &membership)?;
        for (ops, file) in &projected {
            let inode = txn
                .span_file_inode(file)
                .map_err(|error| RepositoryError::Apply(error.to_string()))?
                .ok_or_else(|| {
                    RepositoryError::Apply("projected semantic file mapping missing".into())
                })?;
            if txn.get_crdt_inode_trunk(inode.get())?.is_some()
                && patch.version != atomic_core::change::span_patch::LEGACY_SOURCE_VERSION
            {
                return Err(RepositoryError::Apply(
                    "projected semantic edit cannot replace an existing CRDT trunk".into(),
                ));
            }
            let binding = repository
                .projected_path_binding_for_visibility(txn, &visibility, ops.path())?
                .ok_or_else(|| {
                    RepositoryError::Apply("projected semantic path is absent or conflicted".into())
                })?;
            if binding.directory || binding.inode != inode {
                return Err(RepositoryError::Apply(
                    "projected semantic path names a different file".into(),
                ));
            }
        }
    }
    // The portable mapping is author-supplied. A hash in the dependency
    // closure is not by itself proof that its semantic branch belongs to the
    // file named by a span edit.
    for op in &patch.ops {
        let SpanOp::Edit { file, .. } = op else {
            continue;
        };
        let inode = txn
            .span_file_inode(file)
            .map_err(|e| RepositoryError::Apply(e.to_string()))?
            .ok_or_else(|| RepositoryError::Apply("span file mapping missing".into()))?;
        if graph_only_git {
            continue;
        }
        if semantic.iter().any(|ops| matches!(ops.trunk_op(), Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { file: projected, .. }) if projected == file)) {
            continue;
        }
        let trunk_key = txn
            .get_crdt_inode_trunk(inode.get())
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::Apply("span file has no semantic trunk".into()))?;
        let trunk = atomic_core::crdt::TrunkId::from_bytes(&trunk_key);
        let matches: Vec<_> = semantic
            .iter()
            .filter(|ops| ops.trunk_id() == trunk)
            .collect();
        if matches.is_empty() {
            return Err(RepositoryError::Apply(
                "span edit has no matching semantic trunk".into(),
            ));
        }
        let check_branch = |id: atomic_core::crdt::BranchId| -> Result<(), RepositoryError> {
            if id.change_id().is_root() {
                return Ok(());
            }
            let branch = txn
                .get_crdt_branch(&id.to_bytes())
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .ok_or_else(|| RepositoryError::Apply("span semantic branch missing".into()))?;
            if branch.trunk_id != trunk {
                return Err(RepositoryError::Apply(
                    "span semantic branch belongs to another file".into(),
                ));
            }
            Ok(())
        };
        for line in matches.iter().flat_map(|ops| ops.line_ops()) {
            check_branch(line.branch_id())?;
            use atomic_core::crdt::BranchOp;
            match line.operation() {
                BranchOp::Insert {
                    after: Some(id), ..
                } => check_branch(*id)?,
                BranchOp::Delete { branch, .. }
                | BranchOp::Modify { branch, .. }
                | BranchOp::Restore { branch } => {
                    check_branch(*branch)?;
                    if *branch != line.branch_id() {
                        return Err(RepositoryError::Apply(
                            "span semantic branch identity mismatch".into(),
                        ));
                    }
                }
                BranchOp::Reparent { branch, new_after } => {
                    check_branch(*branch)?;
                    if *branch != line.branch_id() {
                        return Err(RepositoryError::Apply(
                            "span semantic branch identity mismatch".into(),
                        ));
                    }
                    if let Some(id) = new_after {
                        check_branch(*id)?;
                    }
                }
                BranchOp::Insert { after: None, .. } => {}
            }
            let leaf_ops: Vec<&atomic_core::crdt::LeafOp> = match line.operation() {
                BranchOp::Insert { content, .. } | BranchOp::Delete { content, .. } => {
                    content.iter().collect()
                }
                BranchOp::Modify {
                    old_content,
                    new_content,
                    ..
                } => old_content.iter().chain(new_content).collect(),
                BranchOp::Restore { .. } | BranchOp::Reparent { .. } => Vec::new(),
            };
            for op in leaf_ops {
                use atomic_core::crdt::LeafOp;
                let id = match op {
                    LeafOp::Insert { after, .. } => *after,
                    LeafOp::Delete { leaf }
                    | LeafOp::Replace { leaf, .. }
                    | LeafOp::Restore { leaf } => Some(*leaf),
                };
                let Some(id) = id.filter(|id| !id.change_id().is_root()) else {
                    continue;
                };
                let leaf = txn
                    .get_crdt_leaf(&id.to_bytes())
                    .map_err(|e| RepositoryError::Database(e.to_string()))?
                    .ok_or_else(|| RepositoryError::Apply("span semantic token missing".into()))?;
                if leaf.branch_id != line.branch_id() {
                    return Err(RepositoryError::Apply(
                        "span semantic token belongs to another line".into(),
                    ));
                }
            }
        }
    }
    let inserted = crate::apply::write_span_hunks_with_index(
        txn, view_name, change_id, hash, change, options, false,
    )
    .map_err(|error| RepositoryError::Apply(error.to_string()))?;
    let mut roots = std::collections::BTreeMap::new();
    for op in &patch.ops {
        if let SpanOp::Root { path, ordinal, .. } = op {
            let positions: Vec<_> = change
                .hunks()
                .iter()
                .filter_map(|hunk| {
                    if let GraphOp::FileAdd {
                        path: added,
                        add_inode,
                        contents: None,
                        ..
                    } = hunk
                    {
                        (added == path).then_some(add_inode.start)
                    } else {
                        None
                    }
                })
                .collect();
            if positions.len() != 1 {
                return Err(RepositoryError::InvalidOperation {
                    message: format!("span root '{path}' has no unique namespace creation"),
                });
            }
            let creators: Vec<_> = semantic
                .iter()
                .filter(|ops| ops.path() == path && ops.is_create())
                .collect();
            if !graph_only_git
                && (creators.len() != 1
                    || !creators[0].trunk_id().change_id().is_root()
                    || !matches!(creators[0].trunk_op(), Some(atomic_core::crdt::TrunkOp::Create { path: created, .. }) if created == path))
            {
                return Err(RepositoryError::InvalidOperation {
                    message: format!("span root '{path}' has no unique semantic creation"),
                });
            }
            let position = Position::new(change_id, positions[0]);
            let inode = txn
                .position_inode(position)
                .map_err(|error| RepositoryError::Database(error.to_string()))?
                .ok_or_else(|| RepositoryError::InvalidOperation {
                    message: format!("span root '{path}' has no inode binding"),
                })?;
            if roots.insert(*ordinal, inode).is_some() {
                return Err(RepositoryError::InvalidOperation {
                    message: "duplicate span root ordinal".into(),
                });
            }
        }
    }
    let additions = change
        .hunks()
        .iter()
        .filter(|op| matches!(op, GraphOp::FileAdd { .. }))
        .count();
    if additions != roots.len() {
        return Err(RepositoryError::InvalidOperation {
            message: "span change must bind every file addition to one span root".into(),
        });
    }
    atomic_core::pristine::span_patch_storage::index_change(
        txn,
        &repository.change_store,
        view_name,
        *hash,
        change,
        &roots,
    )
    .map_err(|error| RepositoryError::Apply(error.to_string()))?;
    if graph_only_git {
        index_replayed_git_span(txn, change_id, *hash, change, true)?;
    }
    Ok(inserted)
}

fn is_graph_only_git_span(change: &Change) -> bool {
    change.hashed.span.is_some()
        && matches!(
            change.origin(),
            atomic_core::change::ChangeOrigin::GitSynthesized { .. }
        )
        && change.file_ops().is_empty()
}

fn index_replayed_git_span(
    txn: &mut atomic_core::pristine::WriteTxn<'_>,
    change_id: NodeId,
    hash: Hash,
    change: &Change,
    allow_create: bool,
) -> Result<(), RepositoryError> {
    use atomic_core::pristine::{
        EffectiveProjectionClosure, GitCommitClosureMutTxnT, GitCommitClosureTxnT,
        GitShaIndexMutTxnT, GitShaIndexTxnT, ViewMembershipSet,
    };
    let atomic_core::change::ChangeOrigin::GitSynthesized {
        commit, parents, ..
    } = change.origin()
    else {
        return Err(RepositoryError::Apply(
            "replayed Git span has no Git origin".into(),
        ));
    };
    let sha = super::synthesis::git_oid_hex(commit);
    match txn.get_by_git_sha(&sha)? {
        Some(existing) if existing != change_id => {
            return Err(RepositoryError::Apply(format!(
                "Git commit {sha} already has a different repository identity"
            )))
        }
        None if !allow_create => {
            return Err(RepositoryError::Apply(format!(
                "Git commit {sha} identity is missing"
            )))
        }
        _ => {}
    }
    let mut closure = if let Some(parent) = parents.first() {
        let parent_sha = super::synthesis::git_oid_hex(parent);
        let parent_id = txn.get_by_git_sha(&parent_sha)?.ok_or_else(|| {
            RepositoryError::Apply(format!("Git parent {parent_sha} is not indexed"))
        })?;
        let dependency_ids = change
            .dependencies()
            .iter()
            .map(|dependency| {
                txn.get_internal(dependency)?
                    .ok_or_else(|| RepositoryError::Apply("Git replay dependency missing".into()))
            })
            .collect::<Result<Vec<_>, RepositoryError>>()?;
        let visible = EffectiveProjectionClosure::try_from_membership(
            txn,
            &ViewMembershipSet::from_ordered(dependency_ids),
        )?;
        if !visible.contains(parent_id) {
            return Err(RepositoryError::Apply(
                "Git first parent is outside the change dependency closure".into(),
            ));
        }
        let parent_hash = txn
            .get_external(parent_id)?
            .ok_or_else(|| RepositoryError::Apply("Git parent hash missing".into()))?;
        let closure = txn.get_git_commit_closure(&parent_sha)?.ok_or_else(|| {
            RepositoryError::Apply(format!(
                "Git parent {parent_sha} interpretation closure is missing"
            ))
        })?;
        if !closure.contains(&parent_hash) || closure.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(RepositoryError::Apply(
                "Git parent interpretation closure is not canonical".into(),
            ));
        }
        for member in &closure {
            let id = txn.get_internal(member)?.ok_or_else(|| {
                RepositoryError::Apply("Git interpretation closure member missing".into())
            })?;
            if !visible.contains(id) {
                return Err(RepositoryError::Apply(
                    "Git interpretation closure exceeds the change dependency closure".into(),
                ));
            }
        }
        closure
    } else {
        Vec::new()
    };
    closure.push(hash);
    closure.sort();
    closure.dedup();
    match txn.get_git_commit_closure(&sha)? {
        Some(existing) if existing != closure => {
            return Err(RepositoryError::Apply(format!(
                "Git commit {sha} has a different interpretation closure"
            )))
        }
        None if !allow_create => {
            return Err(RepositoryError::Apply(format!(
                "Git commit {sha} interpretation closure is missing"
            )))
        }
        _ => {}
    }
    if allow_create {
        txn.put_git_sha(&sha, change_id)?;
        txn.put_git_commit_closure(&sha, &closure)?;
    }
    Ok(())
}

fn write_recorded_in_txn(
    repository: &Repository,
    txn: &mut atomic_core::pristine::WriteTxn<'_>,
    outcome: &RecordOutcome,
    view_name: &str,
) -> Result<InsertOutcome, RepositoryError> {
    let change = outcome.change();
    let hash = outcome.hash();
    repository.ensure_change_allowed_in_view(txn, view_name, change)?;
    let change_id = txn
        .register_change(hash)
        .map_err(|error| RepositoryError::Database(error.to_string()))?;
    txn.put_change_deps(change_id, change.dependencies())
        .map_err(|error| RepositoryError::Database(error.to_string()))?;
    let preserve_existing_tree_paths = view_name != repository.current_view;
    let tree_projection = repository.plan_tree_projection(
        txn,
        change_id,
        *hash,
        change,
        outcome.deleted_files(),
        preserve_existing_tree_paths,
    )?;
    tree_projection.apply_prerequisites(txn)?;
    let mut options = InsertOptions::default().view(view_name);
    options.track_conflicts = false;
    let inserted = write_recorded_graph_and_spans(
        repository, txn, view_name, change_id, hash, change, &options,
    )?;
    validate_recorded_span_projection(repository, txn, view_name, *hash, change)?;
    repository.apply_tree_projection(
        txn,
        &tree_projection,
        view_name,
        preserve_existing_tree_paths,
    )?;
    Ok(inserted)
}

fn validate_recorded_span_projection(
    repository: &Repository,
    txn: &atomic_core::pristine::WriteTxn<'_>,
    view_name: &str,
    hash: Hash,
    change: &Change,
) -> Result<(), RepositoryError> {
    use atomic_core::change::span_patch::{ExternalFile, SpanOp};
    use atomic_core::pristine::span_patch_storage::{SpanPatchReadTxn, SpanRenderContext};
    let Some(patch) = &change.hashed.span else {
        return Ok(());
    };
    let view = txn
        .get_view(view_name)?
        .ok_or_else(|| RepositoryError::ViewNotFound {
            name: view_name.to_string(),
        })?;
    let visibility = graph_visibility_closure(txn, &view)?;
    let context = SpanRenderContext::new(txn, &repository.change_store, &visibility)
        .map_err(|error| RepositoryError::Apply(error.to_string()))?;
    let mut inodes = HashSet::new();
    for op in &patch.ops {
        let file = match op {
            SpanOp::Root { ordinal, .. } => ExternalFile {
                owner: hash,
                ordinal: *ordinal,
            },
            SpanOp::Edit { file, .. } => file.clone(),
        };
        let inode = txn
            .span_file_inode(&file)
            .map_err(|error| RepositoryError::Apply(error.to_string()))?
            .ok_or_else(|| {
                RepositoryError::Apply("span file mapping missing after record".into())
            })?;
        if inodes.insert(inode) {
            context
                .render(inode)
                .map_err(|error| RepositoryError::Apply(error.to_string()))?;
        }
    }
    Ok(())
}

/// Timing details for the git-import fresh-write path.
#[derive(Debug, Clone, Copy, Default)]
pub struct ImportWriteTimings {
    pub assemble_ms: u128,
    pub save_ms: u128,
    pub apply_ms: u128,
    pub commit_ms: u128,
    pub direct_graph_ms: u128,
    pub direct_crdt_ms: u128,
}

/// Outcome from writing an already-recorded git-import commit.
#[derive(Debug, Clone)]
pub struct ImportWriteOutcome {
    pub hash: Hash,
    pub timings: ImportWriteTimings,
    pub insert: InsertOutcome,
}

/// Existing graph line metadata used by git import to lazily rebuild its
/// in-memory line index after a prior fallback or interrupted fast path.
#[derive(Debug, Clone)]
pub struct ImportLineIndexSeed {
    pub inode_pos: Position<Hash>,
    pub lines: Vec<ImportLineIndexSeedLine>,
}

#[derive(Debug, Clone)]
pub struct ImportLineIndexSeedLine {
    pub change: Hash,
    pub start: ChangePosition,
    pub end: ChangePosition,
    pub incoming_by: Hash,
}

#[derive(Default)]
struct ImportGraphFirstVertexCache {
    by_inode: HashMap<Inode, ImportGraphFirstInodeCache>,
    by_end_pos: HashMap<(Inode, Position<NodeId>), GraphNode<NodeId>>,
    by_start_pos: HashMap<(Inode, Position<NodeId>), GraphNode<NodeId>>,
}

#[derive(Default)]
struct ImportGraphFirstInodeCache {
    by_end: HashMap<Position<NodeId>, GraphNode<NodeId>>,
    by_start: HashMap<Position<NodeId>, GraphNode<NodeId>>,
}

impl ImportGraphFirstVertexCache {
    fn find_end<T>(
        &mut self,
        txn: &T,
        inode: Inode,
        pos: Position<NodeId>,
    ) -> Result<Option<GraphNode<NodeId>>, RepositoryError>
    where
        T: GraphTxnT + InodeGraphOps,
    {
        if let Some(node) = self.by_end_pos.get(&(inode, pos)) {
            return Ok(Some(*node));
        }
        let Some(node) = txn
            .find_block_end_in_inode(inode, pos)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        else {
            return Ok(None);
        };
        self.by_end_pos.insert((inode, pos), node);
        Ok(Some(node))
    }

    fn find_start<T>(
        &mut self,
        txn: &T,
        inode: Inode,
        pos: Position<NodeId>,
    ) -> Result<Option<GraphNode<NodeId>>, RepositoryError>
    where
        T: GraphTxnT + InodeGraphOps,
    {
        if let Some(node) = self.by_start_pos.get(&(inode, pos)) {
            return Ok(Some(*node));
        }
        let Some(node) = txn
            .find_block_in_inode(inode, pos)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        else {
            return Ok(None);
        };
        self.by_start_pos.insert((inode, pos), node);
        Ok(Some(node))
    }

    fn load<T>(
        &mut self,
        txn: &T,
        inode: Inode,
    ) -> Result<&ImportGraphFirstInodeCache, RepositoryError>
    where
        T: TreeTxnT,
    {
        if let std::collections::hash_map::Entry::Vacant(entry) = self.by_inode.entry(inode) {
            let mut inode_cache = ImportGraphFirstInodeCache::default();
            let vertices = txn
                .iter_inode_vertices(inode)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            for result in vertices {
                let (node, _edge) = result.map_err(|e| RepositoryError::Database(e.to_string()))?;
                inode_cache.by_end.entry(node.end_pos()).or_insert(node);
                inode_cache
                    .by_start
                    .entry(node.start_pos())
                    .and_modify(|existing| {
                        if existing.start == existing.end && node.start != node.end {
                            *existing = node;
                        }
                    })
                    .or_insert(node);
            }
            entry.insert(inode_cache);
        }

        self.by_inode.get(&inode).ok_or_else(|| {
            RepositoryError::Apply(format!(
                "missing import vertex cache for inode {}",
                inode.get()
            ))
        })
    }
}

type PendingImportEdge = (
    Option<Inode>,
    EdgeFlags,
    GraphNode<NodeId>,
    GraphNode<NodeId>,
);

fn import_direct_source(
    pos: &Position<Option<Hash>>,
    by_end: &HashMap<ChangePosition, GraphNode<NodeId>>,
) -> Option<GraphNode<NodeId>> {
    match pos.change {
        Some(hash) if hash == Hash::NONE => Some(GraphNode::root()),
        None => by_end.get(&pos.pos).copied(),
        _ => None,
    }
}

fn import_direct_inode(
    pos: &Position<Option<Hash>>,
    inode_by_pos: &HashMap<ChangePosition, Inode>,
) -> Option<Inode> {
    match pos.change {
        None => inode_by_pos.get(&pos.pos).copied(),
        _ => None,
    }
}

fn import_direct_can_apply(change: &Change) -> bool {
    if change.hunks().is_empty() {
        return true;
    }

    change.hunks().iter().all(|op| match op {
        GraphOp::FileAdd {
            add_name,
            add_inode,
            contents,
            ..
        } => {
            add_name.successors.is_empty()
                && add_inode.successors.is_empty()
                && contents
                    .as_ref()
                    .map(|c| c.successors.is_empty())
                    .unwrap_or(true)
        }
        GraphOp::Edit {
            change: atomic_core::change::Atom::Insertion(insertion),
            ..
        } => {
            insertion.successors.is_empty()
                && insertion.predecessors.len() == 1
                && insertion.predecessors[0].change.is_none()
                && insertion.inode.change.is_none()
        }
        _ => false,
    })
}

fn import_seed_edge_visible(
    edge: &SerializedGraphEdge,
    visibility: &GraphVisibilityClosure,
) -> bool {
    let change = edge.introduced_by();
    change.is_root() || visibility.contains(change)
}

fn import_seed_node_visible(node: GraphNode<NodeId>, visibility: &GraphVisibilityClosure) -> bool {
    node.change.is_root() || visibility.contains(node.change)
}

fn import_seed_is_dead<T>(
    txn: &T,
    inode: Inode,
    node: GraphNode<NodeId>,
    visibility: &GraphVisibilityClosure,
) -> bool
where
    T: GraphTxnT + InodeGraphOps,
{
    let mut parents = match txn.init_inode_adj(inode, node, EdgeFlags::PARENT, EdgeFlags::all()) {
        Ok(adj) => adj,
        Err(_) => return false,
    };
    while let Some(edge) = txn.next_inode_adj(&mut parents) {
        let Ok(edge) = edge else {
            continue;
        };
        let flags = edge.flag();
        if flags.contains(EdgeFlags::PARENT)
            && flags.contains(EdgeFlags::DELETED)
            && import_seed_edge_visible(&edge, visibility)
        {
            return true;
        }
    }
    false
}

fn import_seed_alive_reaches<T>(
    txn: &T,
    inode: Inode,
    start: GraphNode<NodeId>,
    target: GraphNode<NodeId>,
    visibility: &GraphVisibilityClosure,
) -> bool
where
    T: GraphTxnT + InodeGraphOps,
{
    if start == target {
        return true;
    }

    let mut stack = vec![start];
    let mut seen = HashSet::new();

    while let Some(current) = stack.pop() {
        if !seen.insert(current) {
            continue;
        }

        let mut adj = match txn.init_inode_adj(inode, current, EdgeFlags::BLOCK, EdgeFlags::all()) {
            Ok(adj) => adj,
            Err(_) => continue,
        };

        while let Some(edge) = txn.next_inode_adj(&mut adj) {
            let Ok(edge) = edge else {
                continue;
            };
            let flags = edge.flag();
            if flags.contains(EdgeFlags::PARENT)
                || flags.contains(EdgeFlags::DELETED)
                || flags.contains(EdgeFlags::PSEUDO)
                || !import_seed_edge_visible(&edge, visibility)
            {
                continue;
            }

            let Some(dest) = txn
                .find_block_in_inode(inode, edge.dest())
                .ok()
                .flatten()
                .or_else(|| txn.find_block(edge.dest()).ok())
            else {
                continue;
            };
            if !import_seed_node_visible(dest, visibility)
                || import_seed_is_dead(txn, inode, dest, visibility)
            {
                continue;
            }
            if dest == target {
                return true;
            }
            stack.push(dest);
        }
    }

    false
}

fn import_graph_first_can_apply(change: &Change) -> bool {
    !change.hunks().is_empty()
        && change.hunks().iter().all(|op| match op {
            GraphOp::FileAdd { .. } | GraphOp::DirAdd { .. } => true,
            GraphOp::FileMove { add, .. } => {
                !add.predecessors.is_empty() && add.predecessors.len() == 1
            }
            GraphOp::Replacement { replacement, .. } => {
                !replacement.predecessors.is_empty() && replacement.predecessors.len() == 1
            }
            GraphOp::Edit {
                change: atomic_core::change::Atom::Insertion(insertion),
                ..
            } => !insertion.predecessors.is_empty() && insertion.predecessors.len() == 1,
            GraphOp::Edit {
                change: atomic_core::change::Atom::EdgeUpdate(_),
                ..
            } => true,
            _ => false,
        })
}

fn import_graph_first_position<T: GraphTxnT>(
    txn: &T,
    pos: &Position<Option<Hash>>,
    change_id: NodeId,
) -> Result<Position<NodeId>, RepositoryError> {
    let resolved_change = match pos.change {
        Some(hash) if hash == Hash::NONE => NodeId::ROOT,
        Some(hash) => txn
            .get_internal(&hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::Apply(format!("missing dependency {}", hash)))?,
        None => change_id,
    };

    Ok(Position::new(resolved_change, pos.pos))
}

fn import_graph_first_node<T: GraphTxnT>(
    txn: &T,
    node: GraphNode<Option<Hash>>,
    change_id: NodeId,
) -> Result<GraphNode<NodeId>, RepositoryError> {
    let pos = Position::new(node.change, node.start);
    let resolved = import_graph_first_position(txn, &pos, change_id)?;
    Ok(GraphNode {
        change: resolved.change,
        start: node.start,
        end: node.end,
    })
}

fn import_graph_first_resolved_inode<T: GraphTxnT + TreeTxnT>(
    txn: &T,
    inode_pos: &Position<Option<Hash>>,
    change_id: NodeId,
) -> Result<Option<Inode>, RepositoryError> {
    let resolved = import_graph_first_position(txn, inode_pos, change_id)?;
    if resolved.change.is_root() {
        return Ok(None);
    }
    let inode = txn
        .position_inode(resolved)
        .map_err(|e| RepositoryError::Database(e.to_string()))?
        .ok_or_else(|| {
            RepositoryError::Apply(format!("inode anchor {:?} has no inode mapping", resolved))
        })?;
    Ok(Some(inode))
}

#[allow(clippy::too_many_arguments)]
fn import_graph_first_source<T>(
    txn: &T,
    pos: &Position<Option<Hash>>,
    inode_pos: &Position<Option<Hash>>,
    resolved_inode: Option<Inode>,
    old_by_end: &HashMap<Position<NodeId>, GraphNode<NodeId>>,
    current_by_end: &HashMap<Position<NodeId>, GraphNode<NodeId>>,
    vertex_cache: &mut ImportGraphFirstVertexCache,
    change_id: NodeId,
) -> Result<GraphNode<NodeId>, RepositoryError>
where
    T: GraphTxnT + TreeTxnT + InodeGraphOps,
{
    let resolved = import_graph_first_position(txn, pos, change_id)?;

    if resolved.change == change_id {
        if let Some(node) = current_by_end.get(&resolved) {
            return Ok(*node);
        }
    }

    if let Some(node) = old_by_end.get(&resolved) {
        return Ok(*node);
    }

    let resolved_inode_pos = import_graph_first_position(txn, inode_pos, change_id)?;
    if resolved == resolved_inode_pos {
        return Ok(GraphNode {
            change: resolved.change,
            start: resolved.pos,
            end: resolved.pos,
        });
    }

    if let Some(inode) = resolved_inode {
        if let Some(node) = vertex_cache.find_end(txn, inode, resolved)? {
            return Ok(node);
        }
        if let Some(node) = vertex_cache.load(txn, inode)?.by_end.get(&resolved) {
            return Ok(*node);
        }
    }

    txn.find_block_end(resolved)
        .map_err(|e| RepositoryError::Apply(e.to_string()))
}

fn import_graph_first_successor<T>(
    txn: &T,
    pos: &Position<Option<Hash>>,
    resolved_inode: Option<Inode>,
    current_by_start: &HashMap<Position<NodeId>, GraphNode<NodeId>>,
    vertex_cache: &mut ImportGraphFirstVertexCache,
    change_id: NodeId,
) -> Result<GraphNode<NodeId>, RepositoryError>
where
    T: GraphTxnT + TreeTxnT + InodeGraphOps,
{
    let resolved = import_graph_first_position(txn, pos, change_id)?;
    if resolved.change == change_id {
        if let Some(node) = current_by_start.get(&resolved) {
            return Ok(*node);
        }
    }

    if let Some(inode) = resolved_inode {
        if let Some(node) = vertex_cache.find_start(txn, inode, resolved)? {
            return Ok(node);
        }
        if let Some(node) = vertex_cache.load(txn, inode)?.by_start.get(&resolved) {
            return Ok(*node);
        }
    }

    txn.find_block(resolved)
        .map_err(|e| RepositoryError::Apply(e.to_string()))
}

fn import_direct_write_insertion(
    batch: &mut atomic_core::apply::CachedWriteGraphTxn<'_, '_>,
    change_id: NodeId,
    insertion: &Insertion<Option<Hash>>,
    by_end: &mut HashMap<ChangePosition, GraphNode<NodeId>>,
    inode_by_pos: &HashMap<ChangePosition, Inode>,
    inode_sources: &mut HashSet<(u64, GraphNode<NodeId>)>,
    inode_terminal_candidates: &mut Vec<(Inode, GraphNode<NodeId>, SerializedGraphEdge)>,
) -> Result<(), RepositoryError> {
    if !insertion.successors.is_empty() || insertion.predecessors.len() != 1 {
        return Err(RepositoryError::Apply(
            "direct import insertion requires one predecessor and no successors".to_string(),
        ));
    }

    let source = import_direct_source(&insertion.predecessors[0], by_end).ok_or_else(|| {
        RepositoryError::Apply(format!(
            "direct import missing predecessor at {:?}",
            insertion.predecessors[0]
        ))
    })?;
    let dest = GraphNode {
        change: change_id,
        start: insertion.start,
        end: insertion.end,
    };
    let inode = import_direct_inode(&insertion.inode, inode_by_pos);
    let flag = insertion.flag | EdgeFlags::BLOCK;

    batch
        .add_edge_with_reverse_inode_forward_only(inode, flag, source, dest, change_id)
        .map_err(|e| RepositoryError::Database(e.to_string()))?;
    if let Some(inode_val) = inode {
        inode_sources.insert((inode_val.get(), source));
        let reverse_edge =
            SerializedGraphEdge::new(flag | EdgeFlags::PARENT, source.end_pos(), change_id);
        inode_terminal_candidates.push((inode_val, dest, reverse_edge));
    }
    by_end.insert(dest.end, dest);
    Ok(())
}

impl Repository {
    // Change Insertion Methods

    /// Resolve visible persisted directory anchors for Git import.
    ///
    /// Missing paths and sibling-only paths are omitted so the importer can
    /// synthesize view-local directory anchors. Partially present or malformed
    /// metadata is an integrity error and never degrades to `ROOT`.
    pub fn import_directory_anchor_seeds(
        &self,
        paths: &[String],
    ) -> Result<HashMap<String, Position<Hash>>, RepositoryError> {
        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let view = txn
            .get_view(&self.current_view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: self.current_view.clone(),
            })?;
        let visibility = graph_visibility_closure(&txn, &view)?;
        let mut anchors = HashMap::new();

        for path in paths {
            let normalized = path.replace('\\', "/");
            let Some(inode) = txn
                .get_inode(&normalized)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
            else {
                continue;
            };
            let position = txn
                .inode_position(inode)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .ok_or_else(|| {
                    RepositoryError::Apply(format!(
                        "directory '{}' has no inode position",
                        normalized
                    ))
                })?;
            let hash = txn
                .get_external(position.change)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .ok_or_else(|| {
                    RepositoryError::Apply(format!(
                        "directory '{}' references change {} without an external hash",
                        normalized, position.change
                    ))
                })?;

            if !visibility.contains(position.change) {
                continue;
            }
            if !txn
                .is_directory(inode)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
            {
                return Err(RepositoryError::Apply(format!(
                    "parent path '{}' is not a directory",
                    normalized
                )));
            }
            if !txn
                .has_vertex(position.inode_node())
                .map_err(|e| RepositoryError::Database(e.to_string()))?
            {
                return Err(RepositoryError::Apply(format!(
                    "directory '{}' inode anchor is missing from the graph",
                    normalized
                )));
            }

            anchors.insert(normalized, Position::new(hash, position.pos));
        }

        Ok(anchors)
    }

    /// Rebuild ordered line vertex metadata for a tracked file from the
    /// current view's graph. Git import uses this as a conservative repair
    /// path when its in-memory line index is missing for a modified file.
    pub fn import_line_index_seed(
        &self,
        path: &str,
    ) -> Result<Option<ImportLineIndexSeed>, RepositoryError> {
        let normalized = path.replace('\\', "/");
        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let view = txn
            .get_view(&self.current_view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: self.current_view.clone(),
            })?;
        let visibility = graph_visibility_closure(&txn, &view)?;

        let Some(inode) = txn
            .get_inode(&normalized)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        else {
            return Ok(None);
        };
        let Some(position) = txn
            .inode_position(inode)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        else {
            return Ok(None);
        };
        if !import_seed_node_visible(position.inode_node(), &visibility) {
            return Ok(None);
        }
        let Some(inode_change) = txn
            .get_external(position.change)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        else {
            return Ok(None);
        };

        let mut current = position.inode_node();
        let mut visited = HashSet::new();
        let mut lines = Vec::new();

        loop {
            if !visited.insert(current) {
                return Ok(None);
            }

            let mut adj = txn
                .init_inode_adj(
                    inode,
                    current,
                    EdgeFlags::BLOCK,
                    EdgeFlags::BLOCK | EdgeFlags::FOLDER,
                )
                .map_err(|e| RepositoryError::Database(e.to_string()))?;

            let mut alive_candidates: Vec<(GraphNode<NodeId>, NodeId)> = Vec::new();
            let mut next_dead: Option<(GraphNode<NodeId>, NodeId)> = None;

            while let Some(edge) = txn.next_inode_adj(&mut adj) {
                let edge = edge.map_err(|e| RepositoryError::Database(e.to_string()))?;
                let flags = edge.flag();
                if flags.contains(EdgeFlags::PARENT)
                    || flags.contains(EdgeFlags::DELETED)
                    || flags.contains(EdgeFlags::PSEUDO)
                    || !import_seed_edge_visible(&edge, &visibility)
                {
                    continue;
                }

                let Some(dest) = txn
                    .find_block_in_inode(inode, edge.dest())
                    .map_err(|e| RepositoryError::Database(e.to_string()))?
                    .or_else(|| txn.find_block(edge.dest()).ok())
                else {
                    continue;
                };
                if visited.contains(&dest) || !import_seed_node_visible(dest, &visibility) {
                    continue;
                }
                let introduced_by = edge.introduced_by();
                if !import_seed_is_dead(&txn, inode, dest, &visibility) {
                    alive_candidates.push((dest, introduced_by));
                } else if next_dead.is_none() {
                    next_dead = Some((dest, introduced_by));
                }
            }

            let next_alive = if alive_candidates.len() <= 1 {
                alive_candidates.into_iter().next()
            } else {
                alive_candidates
                    .iter()
                    .copied()
                    .find(|(candidate, _)| {
                        let reaches_other = alive_candidates.iter().copied().any(|(other, _)| {
                            other != *candidate
                                && import_seed_alive_reaches(
                                    &txn,
                                    inode,
                                    *candidate,
                                    other,
                                    &visibility,
                                )
                        });
                        let reached_by_other =
                            alive_candidates.iter().copied().any(|(other, _)| {
                                other != *candidate
                                    && import_seed_alive_reaches(
                                        &txn,
                                        inode,
                                        other,
                                        *candidate,
                                        &visibility,
                                    )
                            });
                        reaches_other && !reached_by_other
                    })
                    .or_else(|| {
                        alive_candidates.iter().copied().find(|(candidate, _)| {
                            alive_candidates.iter().copied().any(|(other, _)| {
                                other != *candidate
                                    && import_seed_alive_reaches(
                                        &txn,
                                        inode,
                                        *candidate,
                                        other,
                                        &visibility,
                                    )
                            })
                        })
                    })
                    .or_else(|| alive_candidates.into_iter().next())
            };

            let Some((dest, introduced_by)) = next_alive.or(next_dead) else {
                break;
            };

            let is_inode_marker = dest.start == dest.end && dest.start == position.pos;
            let is_alive = !import_seed_is_dead(&txn, inode, dest, &visibility);
            if is_alive && !is_inode_marker && !dest.change.is_root() && dest.start != dest.end {
                let Some(change) = txn
                    .get_external(dest.change)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?
                else {
                    return Ok(None);
                };
                let Some(incoming_by) = txn
                    .get_external(introduced_by)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?
                else {
                    return Ok(None);
                };
                lines.push(ImportLineIndexSeedLine {
                    change,
                    start: dest.start,
                    end: dest.end,
                    incoming_by,
                });
            }

            current = dest;
        }

        Ok(Some(ImportLineIndexSeed {
            inode_pos: Position::new(inode_change, position.pos),
            lines,
        }))
    }

    /// Assemble, save, and apply a freshly imported Git commit without going
    /// through the normal `insert_change()` load/check path.
    ///
    /// This preserves the normal graph writer and CRDT table application, but
    /// avoids reloading the just-saved change and avoids the `has_change_in_graph`
    /// probe. The write transaction is opened before assembly, so globalization
    /// and application share one consistent transaction view. When
    /// `preserve_existing_tree_paths` is set, deletions and renames remain
    /// graph-only so importing into a foreign view cannot rewrite the active
    /// view's global TREE mappings.
    #[allow(clippy::too_many_arguments)]
    pub fn write_import_recorded(
        &self,
        header: ChangeHeader,
        recorded_files: &[atomic_core::record::workflow::RecordedFile],
        unhashed: serde_json::Value,
        deleted_paths: &[String],
        preserve_existing_tree_paths: bool,
        _verified: &VerifiedProspectiveEquivalence,
        options: InsertOptions,
    ) -> Result<ImportWriteOutcome, RepositoryError> {
        use atomic_core::record::workflow::assemble_change;
        use atomic_core::record::workflow::assembly::AssemblyOptions;

        let mut timings = ImportWriteTimings::default();
        let view_name = options.view.as_deref().unwrap_or(&self.current_view);
        self.pristine
            .require_repository_capability(CHANGE_FORMAT_VNEXT_CAPABILITY)
            .map_err(RepositoryError::from)?;

        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let assemble_start = std::time::Instant::now();
        let mut change = if recorded_files.is_empty() {
            Change::empty(header)
        } else {
            let view = txn
                .get_view(view_name)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .ok_or_else(|| RepositoryError::ViewNotFound {
                    name: view_name.to_string(),
                })?;
            let visibility = graph_visibility_closure(&txn, &view)?;
            let view_graph = atomic_core::pristine::ViewGraph::new(&txn, visibility);
            match assemble_change(
                &view_graph,
                recorded_files,
                header.clone(),
                &AssemblyOptions::default(),
            ) {
                Ok(result) => result.into_change(),
                Err(e) => {
                    let err_msg = e.to_string();
                    if err_msg.contains("empty") || err_msg.contains("AllEmpty") {
                        Change::empty(header)
                    } else {
                        return Err(RepositoryError::Apply(e.to_string()));
                    }
                }
            }
        };
        timings.assemble_ms = assemble_start.elapsed().as_millis();
        validate_import_deleted_paths(&change, deleted_paths)?;

        change.unhashed = Some(unhashed);

        let mut v3_bytes = Vec::new();
        let hash = change
            .serialize(&mut v3_bytes)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let (final_change, verified_hash) = Change::deserialize(&mut v3_bytes.as_slice())
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        debug_assert_eq!(hash, verified_hash);

        let save_start = std::time::Instant::now();
        self.save_change_bytes_after_capability_declaration(&hash, &v3_bytes, &final_change)?;
        timings.save_ms = save_start.elapsed().as_millis();

        let change_id = txn
            .register_change(&hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.put_change_deps(change_id, final_change.dependencies())
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let tree_projection = self.plan_tree_projection(
            &mut txn,
            change_id,
            hash,
            &final_change,
            deleted_paths,
            preserve_existing_tree_paths,
        )?;
        tree_projection.apply_prerequisites(&mut txn)?;
        let apply_start = std::time::Instant::now();
        let (insert, direct_graph_ms, direct_crdt_ms) = if import_direct_can_apply(&final_change) {
            let (insert, graph_ms, crdt_ms) = self.write_import_direct_add_chain(
                &mut txn,
                view_name,
                change_id,
                &hash,
                &final_change,
                &options,
            )?;
            (insert, graph_ms, crdt_ms)
        } else {
            let insert = write_change_to_graph(
                &mut txn,
                view_name,
                change_id,
                &hash,
                &final_change,
                &options,
                false,
            )
            .map_err(|e| RepositoryError::Apply(e.to_string()))?;
            (insert, 0, 0)
        };
        timings.apply_ms = apply_start.elapsed().as_millis();
        timings.direct_graph_ms = direct_graph_ms;
        timings.direct_crdt_ms = direct_crdt_ms;

        let commit_start = std::time::Instant::now();
        self.apply_tree_projection(
            &mut txn,
            &tree_projection,
            view_name,
            preserve_existing_tree_paths,
        )?;
        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        timings.commit_ms = commit_start.elapsed().as_millis();

        Ok(ImportWriteOutcome {
            hash,
            timings,
            insert,
        })
    }

    /// Save and apply an already-built git-import graph change.
    ///
    /// This bypasses record/globalize and eager CRDT table writes. The caller
    /// has already compiled Git's snapshot delta into line-level graph ops.
    /// `preserve_existing_tree_paths` keeps deletions and renames graph-only
    /// while a different view owns the materialized working copy.
    pub fn write_import_graph_change(
        &self,
        change: Change,
        deleted_paths: &[String],
        preserve_existing_tree_paths: bool,
        _verified: &VerifiedProspectiveEquivalence,
        options: InsertOptions,
    ) -> Result<ImportWriteOutcome, RepositoryError> {
        validate_import_deleted_paths(&change, deleted_paths)?;
        let mut timings = ImportWriteTimings::default();
        let view_name = options.view.as_deref().unwrap_or(&self.current_view);
        self.pristine
            .require_repository_capability(CHANGE_FORMAT_VNEXT_CAPABILITY)
            .map_err(RepositoryError::from)?;

        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let assemble_start = std::time::Instant::now();
        let mut v3_bytes = Vec::new();
        let hash = change
            .serialize(&mut v3_bytes)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let (final_change, verified_hash) = Change::deserialize(&mut v3_bytes.as_slice())
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        debug_assert_eq!(hash, verified_hash);
        timings.assemble_ms = assemble_start.elapsed().as_millis();

        // Idempotency guard for the single global GRAPH.
        //
        // A change is applied to the graph exactly once; views merely
        // reference it. Because import registers and applies a change in the
        // same transaction, an already-registered change has already been
        // applied — re-running its graph ops here would allocate a second
        // inode for every added path and manufacture a spurious name/order
        // conflict on materialize. This is exactly what `git import --all`
        // hits: a commit shared by two branches (a common ancestor) is
        // imported once per branch. Reference the already-applied change into
        // the target view instead — the same O(1) VIEW_CHANGES metadata
        // operation `insert` performs — rather than re-applying it.
        if let Some(change_id) = txn
            .get_internal(&hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        {
            use atomic_core::apply::compute_new_state;

            txn.put_change_deps(change_id, final_change.dependencies())
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let tree_projection = self.plan_tree_projection(
                &mut txn,
                change_id,
                hash,
                &final_change,
                deleted_paths,
                preserve_existing_tree_paths,
            )?;
            tree_projection.apply_prerequisites(&mut txn)?;

            let mut view = txn
                .open_or_create_view(view_name)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;

            // Only reference the change if this view does not already contain
            // it, so a genuine re-import never double-advances the merkle.
            let missing = filter_missing_in_view(&txn, &view, std::slice::from_ref(&hash))
                .map_err(|e| RepositoryError::Apply(e.to_string()))?;
            if !missing.is_empty() {
                let new_state = compute_new_state(&view.state, &hash);
                let sequence = view.change_count + 1;
                txn.put_change(&mut view, change_id, &hash)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?;
                view.state = new_state;
                view.change_count = sequence;
                txn.update_view(&view)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?;
            }

            self.apply_tree_projection(
                &mut txn,
                &tree_projection,
                view_name,
                preserve_existing_tree_paths,
            )?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;

            return Ok(ImportWriteOutcome {
                hash,
                timings,
                insert: InsertOutcome::new(
                    view.state,
                    view.change_count,
                    false,
                    InsertStats::new(),
                ),
            });
        }

        let save_start = std::time::Instant::now();
        self.save_change_bytes_after_capability_declaration(&hash, &v3_bytes, &final_change)?;
        timings.save_ms = save_start.elapsed().as_millis();

        let change_id = txn
            .register_change(&hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.put_change_deps(change_id, final_change.dependencies())
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let tree_projection = self.plan_tree_projection(
            &mut txn,
            change_id,
            hash,
            &final_change,
            deleted_paths,
            preserve_existing_tree_paths,
        )?;

        tree_projection.apply_prerequisites(&mut txn)?;
        let apply_start = std::time::Instant::now();
        let insert = if import_graph_first_can_apply(&final_change) {
            let (insert, graph_ms, crdt_ms) = self.write_import_graph_first_direct(
                &mut txn,
                view_name,
                change_id,
                &hash,
                &final_change,
                preserve_existing_tree_paths,
            )?;
            timings.direct_graph_ms = graph_ms;
            timings.direct_crdt_ms = crdt_ms;
            insert
        } else {
            write_change_to_graph(
                &mut txn,
                view_name,
                change_id,
                &hash,
                &final_change,
                &options,
                false,
            )
            .map_err(|e| RepositoryError::Apply(e.to_string()))?
        };
        timings.apply_ms = apply_start.elapsed().as_millis();

        let commit_start = std::time::Instant::now();
        self.apply_tree_projection(
            &mut txn,
            &tree_projection,
            view_name,
            preserve_existing_tree_paths,
        )?;
        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        timings.commit_ms = commit_start.elapsed().as_millis();

        Ok(ImportWriteOutcome {
            hash,
            timings,
            insert,
        })
    }

    /// Save and apply an already-built git-import graph change.
    fn write_import_graph_first_direct(
        &self,
        txn: &mut atomic_core::pristine::WriteTxn<'_>,
        view_name: &str,
        change_id: NodeId,
        hash: &Hash,
        change: &Change,
        _preserve_existing_tree_paths: bool,
    ) -> Result<(InsertOutcome, u128, u128), RepositoryError> {
        use atomic_core::apply::compute_new_state;

        let graph_start = std::time::Instant::now();
        let mut pending_edges: Vec<PendingImportEdge> = Vec::new();

        {
            let mut old_by_end: HashMap<Position<NodeId>, GraphNode<NodeId>> = HashMap::new();
            let mut current_by_end: HashMap<Position<NodeId>, GraphNode<NodeId>> = HashMap::new();
            let mut current_by_start: HashMap<Position<NodeId>, GraphNode<NodeId>> = HashMap::new();
            let mut vertex_cache = ImportGraphFirstVertexCache::default();

            for graph_op in change.hunks() {
                match graph_op {
                    GraphOp::FileAdd {
                        add_name,
                        add_inode,
                        contents,
                        ..
                    } => {
                        let inode_position = Position::new(change_id, add_inode.start);
                        let inode = txn
                            .position_inode(inode_position)
                            .map_err(|e| RepositoryError::Database(e.to_string()))?
                            .ok_or_else(|| RepositoryError::InvalidOperation {
                                message: format!(
                                    "tree projection did not bind file position {}",
                                    inode_position
                                ),
                            })?;

                        let name_node = GraphNode {
                            change: change_id,
                            start: add_name.start,
                            end: add_name.end,
                        };
                        let name_inode =
                            import_graph_first_resolved_inode(&*txn, &add_name.inode, change_id)?;
                        let name_source = import_graph_first_source(
                            &*txn,
                            &add_name.predecessors[0],
                            &add_name.inode,
                            name_inode,
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            name_inode,
                            add_name.flag | EdgeFlags::BLOCK,
                            name_source,
                            name_node,
                        ));
                        current_by_end.insert(name_node.end_pos(), name_node);
                        current_by_start.insert(name_node.start_pos(), name_node);

                        let inode_node = GraphNode {
                            change: change_id,
                            start: add_inode.start,
                            end: add_inode.end,
                        };
                        let inode_source = import_graph_first_source(
                            &*txn,
                            &add_inode.predecessors[0],
                            &add_inode.inode,
                            Some(inode),
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            Some(inode),
                            add_inode.flag | EdgeFlags::BLOCK,
                            inode_source,
                            inode_node,
                        ));
                        current_by_end.insert(inode_node.end_pos(), inode_node);
                        current_by_start.insert(inode_node.start_pos(), inode_node);

                        if let Some(contents) = contents {
                            let content_node = GraphNode {
                                change: change_id,
                                start: contents.start,
                                end: contents.end,
                            };
                            let content_source = import_graph_first_source(
                                &*txn,
                                &contents.predecessors[0],
                                &contents.inode,
                                Some(inode),
                                &old_by_end,
                                &current_by_end,
                                &mut vertex_cache,
                                change_id,
                            )?;
                            pending_edges.push((
                                Some(inode),
                                contents.flag | EdgeFlags::BLOCK,
                                content_source,
                                content_node,
                            ));
                            current_by_end.insert(content_node.end_pos(), content_node);
                            current_by_start.insert(content_node.start_pos(), content_node);
                        }
                    }
                    GraphOp::DirAdd {
                        add_name,
                        add_inode,
                        ..
                    } => {
                        let inode_position = Position::new(change_id, add_inode.start);
                        let inode = txn
                            .position_inode(inode_position)
                            .map_err(|e| RepositoryError::Database(e.to_string()))?
                            .ok_or_else(|| RepositoryError::InvalidOperation {
                                message: format!(
                                    "tree projection did not bind directory position {}",
                                    inode_position
                                ),
                            })?;

                        let name_node = GraphNode {
                            change: change_id,
                            start: add_name.start,
                            end: add_name.end,
                        };
                        let name_inode =
                            import_graph_first_resolved_inode(&*txn, &add_name.inode, change_id)?;
                        let name_source = import_graph_first_source(
                            &*txn,
                            &add_name.predecessors[0],
                            &add_name.inode,
                            name_inode,
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            name_inode,
                            add_name.flag | EdgeFlags::BLOCK,
                            name_source,
                            name_node,
                        ));
                        current_by_end.insert(name_node.end_pos(), name_node);
                        current_by_start.insert(name_node.start_pos(), name_node);

                        let inode_node = GraphNode {
                            change: change_id,
                            start: add_inode.start,
                            end: add_inode.end,
                        };
                        let inode_source = import_graph_first_source(
                            &*txn,
                            &add_inode.predecessors[0],
                            &add_inode.inode,
                            Some(inode),
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            Some(inode),
                            add_inode.flag | EdgeFlags::BLOCK,
                            inode_source,
                            inode_node,
                        ));
                        current_by_end.insert(inode_node.end_pos(), inode_node);
                        current_by_start.insert(inode_node.start_pos(), inode_node);
                    }
                    GraphOp::Replacement {
                        change: edge_update,
                        replacement,
                        ..
                    } => {
                        let resolved_inode = import_graph_first_resolved_inode(
                            &*txn,
                            &edge_update.inode,
                            change_id,
                        )?;

                        for edge in &edge_update.edges {
                            let target = import_graph_first_node(&*txn, edge.to, change_id)?;
                            let source = import_graph_first_source(
                                &*txn,
                                &edge.from,
                                &edge_update.inode,
                                resolved_inode,
                                &old_by_end,
                                &current_by_end,
                                &mut vertex_cache,
                                change_id,
                            )?;
                            pending_edges.push((resolved_inode, edge.flag, source, target));
                            old_by_end.insert(target.end_pos(), target);
                        }

                        let node = GraphNode {
                            change: change_id,
                            start: replacement.start,
                            end: replacement.end,
                        };
                        let source = import_graph_first_source(
                            &*txn,
                            &replacement.predecessors[0],
                            &replacement.inode,
                            resolved_inode,
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            resolved_inode,
                            replacement.flag | EdgeFlags::BLOCK,
                            source,
                            node,
                        ));

                        for successor in &replacement.successors {
                            let target = import_graph_first_successor(
                                &*txn,
                                successor,
                                resolved_inode,
                                &current_by_start,
                                &mut vertex_cache,
                                change_id,
                            )?;
                            pending_edges.push((
                                resolved_inode,
                                replacement.flag | EdgeFlags::BLOCK,
                                node,
                                target,
                            ));
                        }

                        current_by_end.insert(node.end_pos(), node);
                        current_by_start.insert(node.start_pos(), node);
                    }
                    GraphOp::FileMove { del, add, .. } => {
                        let resolved_inode =
                            import_graph_first_resolved_inode(&*txn, &add.inode, change_id)?;

                        for edge in &del.edges {
                            let target = import_graph_first_node(&*txn, edge.to, change_id)?;
                            let source = import_graph_first_source(
                                &*txn,
                                &edge.from,
                                &del.inode,
                                resolved_inode,
                                &old_by_end,
                                &current_by_end,
                                &mut vertex_cache,
                                change_id,
                            )?;
                            pending_edges.push((resolved_inode, edge.flag, source, target));
                            old_by_end.insert(target.end_pos(), target);
                        }

                        let node = GraphNode {
                            change: change_id,
                            start: add.start,
                            end: add.end,
                        };
                        let source = import_graph_first_source(
                            &*txn,
                            &add.predecessors[0],
                            &add.inode,
                            resolved_inode,
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            resolved_inode,
                            add.flag | EdgeFlags::BLOCK,
                            source,
                            node,
                        ));

                        let inode_pos = import_graph_first_position(&*txn, &add.inode, change_id)?;
                        for successor in &add.successors {
                            let resolved_successor =
                                import_graph_first_position(&*txn, successor, change_id)?;
                            let target = if resolved_successor == inode_pos {
                                GraphNode {
                                    change: inode_pos.change,
                                    start: inode_pos.pos,
                                    end: inode_pos.pos,
                                }
                            } else {
                                import_graph_first_successor(
                                    &*txn,
                                    successor,
                                    resolved_inode,
                                    &current_by_start,
                                    &mut vertex_cache,
                                    change_id,
                                )?
                            };
                            pending_edges.push((
                                resolved_inode,
                                add.flag | EdgeFlags::BLOCK,
                                node,
                                target,
                            ));
                        }

                        current_by_end.insert(node.end_pos(), node);
                        current_by_start.insert(node.start_pos(), node);
                    }
                    GraphOp::Edit {
                        change: atomic_core::change::Atom::Insertion(insertion),
                        ..
                    } => {
                        let resolved_inode =
                            import_graph_first_resolved_inode(&*txn, &insertion.inode, change_id)?;
                        let node = GraphNode {
                            change: change_id,
                            start: insertion.start,
                            end: insertion.end,
                        };
                        let source = import_graph_first_source(
                            &*txn,
                            &insertion.predecessors[0],
                            &insertion.inode,
                            resolved_inode,
                            &old_by_end,
                            &current_by_end,
                            &mut vertex_cache,
                            change_id,
                        )?;
                        pending_edges.push((
                            resolved_inode,
                            insertion.flag | EdgeFlags::BLOCK,
                            source,
                            node,
                        ));

                        for successor in &insertion.successors {
                            let target = import_graph_first_successor(
                                &*txn,
                                successor,
                                resolved_inode,
                                &current_by_start,
                                &mut vertex_cache,
                                change_id,
                            )?;
                            pending_edges.push((
                                resolved_inode,
                                insertion.flag | EdgeFlags::BLOCK,
                                node,
                                target,
                            ));
                        }

                        current_by_end.insert(node.end_pos(), node);
                        current_by_start.insert(node.start_pos(), node);
                    }
                    GraphOp::Edit {
                        change: atomic_core::change::Atom::EdgeUpdate(edge_update),
                        ..
                    } => {
                        let resolved_inode = import_graph_first_resolved_inode(
                            &*txn,
                            &edge_update.inode,
                            change_id,
                        )?;

                        for edge in &edge_update.edges {
                            let target = import_graph_first_node(&*txn, edge.to, change_id)?;
                            let source = import_graph_first_source(
                                &*txn,
                                &edge.from,
                                &edge_update.inode,
                                resolved_inode,
                                &old_by_end,
                                &current_by_end,
                                &mut vertex_cache,
                                change_id,
                            )?;
                            pending_edges.push((resolved_inode, edge.flag, source, target));
                            old_by_end.insert(target.end_pos(), target);
                        }
                    }
                    _ => {
                        return Err(RepositoryError::Apply(
                            "graph-first direct import received unsupported graph op".to_string(),
                        ));
                    }
                }
            }
        }

        {
            let mut graph_batch = atomic_core::apply::CachedWriteGraphTxn::new(&*txn)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;

            for (inode, flag, source, target) in pending_edges {
                graph_batch
                    .add_edge_with_reverse(inode, flag, source, target, change_id)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?;
            }
        }

        let graph_ms = graph_start.elapsed().as_millis();

        // Phase 1 of git import writes the graph truth and stores semantic
        // FileOps in the change file, but intentionally does not fan those
        // FileOps out into CRDT tables. That table materialization is phase 2.
        let crdt_ms = 0;

        let mut view = txn
            .open_or_create_view(view_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let new_state = compute_new_state(&view.state, hash);
        let sequence = view.change_count + 1;
        txn.put_change(&mut view, change_id, hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        view.state = new_state;
        view.change_count = sequence;
        txn.update_view(&view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let mut stats = InsertStats::new();
        stats.changes_applied = 1;
        stats.applied_hashes.push(*hash);
        stats.atoms_processed = change.hunks().len();

        Ok((
            InsertOutcome::new(new_state, sequence, false, stats),
            graph_ms,
            crdt_ms,
        ))
    }

    fn write_import_direct_add_chain(
        &self,
        txn: &mut atomic_core::pristine::WriteTxn<'_>,
        view_name: &str,
        change_id: NodeId,
        hash: &Hash,
        change: &Change,
        _options: &InsertOptions,
    ) -> Result<(InsertOutcome, u128, u128), RepositoryError> {
        use atomic_core::apply::{apply_file_ops_batched, compute_new_state};

        let mut by_end: HashMap<ChangePosition, GraphNode<NodeId>> = HashMap::new();
        let mut inode_by_pos: HashMap<ChangePosition, Inode> = HashMap::new();

        for graph_op in change.hunks() {
            if let GraphOp::FileAdd { add_inode, .. } = graph_op {
                let inode_position = Position::new(change_id, add_inode.start);
                let inode = txn
                    .position_inode(inode_position)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?
                    .ok_or_else(|| RepositoryError::InvalidOperation {
                        message: format!(
                            "tree projection did not bind file position {}",
                            inode_position
                        ),
                    })?;
                inode_by_pos.insert(add_inode.start, inode);
            }
        }

        let graph_start = std::time::Instant::now();
        {
            let mut batch = atomic_core::apply::CachedWriteGraphTxn::new(&*txn)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let mut inode_sources: HashSet<(u64, GraphNode<NodeId>)> = HashSet::new();
            let mut inode_terminal_candidates: Vec<(
                Inode,
                GraphNode<NodeId>,
                SerializedGraphEdge,
            )> = Vec::new();

            for graph_op in change.hunks() {
                match graph_op {
                    GraphOp::FileAdd {
                        add_name,
                        add_inode,
                        contents,
                        ..
                    } => {
                        import_direct_write_insertion(
                            &mut batch,
                            change_id,
                            add_name,
                            &mut by_end,
                            &inode_by_pos,
                            &mut inode_sources,
                            &mut inode_terminal_candidates,
                        )?;
                        import_direct_write_insertion(
                            &mut batch,
                            change_id,
                            add_inode,
                            &mut by_end,
                            &inode_by_pos,
                            &mut inode_sources,
                            &mut inode_terminal_candidates,
                        )?;
                        if let Some(contents) = contents {
                            import_direct_write_insertion(
                                &mut batch,
                                change_id,
                                contents,
                                &mut by_end,
                                &inode_by_pos,
                                &mut inode_sources,
                                &mut inode_terminal_candidates,
                            )?;
                        }
                    }
                    GraphOp::Edit {
                        change: atomic_core::change::Atom::Insertion(insertion),
                        ..
                    } => {
                        import_direct_write_insertion(
                            &mut batch,
                            change_id,
                            insertion,
                            &mut by_end,
                            &inode_by_pos,
                            &mut inode_sources,
                            &mut inode_terminal_candidates,
                        )?;
                    }
                    _ => {
                        return Err(RepositoryError::Apply(
                            "direct import received unsupported graph op".to_string(),
                        ));
                    }
                }
            }

            for (inode, node, edge) in inode_terminal_candidates {
                if !inode_sources.contains(&(inode.get(), node)) {
                    batch
                        .put_inode_graph(inode, node, edge)
                        .map_err(|e| RepositoryError::Database(e.to_string()))?;
                }
            }
        }
        let graph_ms = graph_start.elapsed().as_millis();

        let crdt_start = std::time::Instant::now();
        if change.has_file_ops() {
            apply_file_ops_batched(txn, change_id, change.file_ops())
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }
        let crdt_ms = crdt_start.elapsed().as_millis();

        let mut view = txn
            .open_or_create_view(view_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let new_state = compute_new_state(&view.state, hash);
        let sequence = view.change_count + 1;
        txn.put_change(&mut view, change_id, hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        view.state = new_state;
        view.change_count = sequence;
        txn.update_view(&view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let mut stats = InsertStats::new();
        stats.changes_applied = 1;
        stats.applied_hashes.push(*hash);
        stats.atoms_processed = change.hunks().len();

        Ok((
            InsertOutcome::new(new_state, sequence, false, stats),
            graph_ms,
            crdt_ms,
        ))
    }

    /// Insert a change into the current view.
    ///
    /// This is the high-level method for inserting a single change into the
    /// repository. It loads the change from the change store, validates
    /// dependencies, applies atoms to the graph, and updates the view state.
    ///
    /// # Arguments
    ///
    /// * `hash` - The hash of the change to insert
    /// * `options` - Options controlling insertion behavior
    ///
    /// # Returns
    ///
    /// An `InsertOutcome` containing the new state and statistics.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The change is not found in the change store
    /// - Dependencies are missing (unless `apply_dependencies` is set)
    /// - The change is already inserted
    /// - A conflict occurs (unless `allow_conflicts` is set)
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use atomic_repository::{Repository, InsertOptions};
    ///
    /// let repo = Repository::open(".")?;
    /// let result = repo.insert_change(&hash, InsertOptions::default())?;
    /// println!("New state: {}", result.new_state.to_base32());
    /// ```
    pub fn insert_change(
        &self,
        hash: &Hash,
        mut options: InsertOptions,
    ) -> Result<InsertOutcome, RepositoryError> {
        let _review_boundary = self.review_evidence_lock()?;
        let change = self.load_change(hash)?;
        self.fence_legacy_span_storage(&change)?;
        let view_name = options
            .view
            .as_deref()
            .unwrap_or(&self.current_view)
            .to_string();
        let _span_lock = if self.span_in_closure(std::slice::from_ref(hash))? {
            let working_copy = self.require_working_copy_id()?;
            let lock = self.try_lock_workspace_operation(working_copy)?;
            self.preflight_span_references(&view_name, std::slice::from_ref(hash), true)?;
            Some(lock)
        } else {
            None
        };
        self.ensure_project_identity(atomic_core::kg::project_id::MintReason::Upgrade)?;
        let trace_insert = std::env::var_os("ATOMIC_TRACE_INSERT").is_some();
        let t0 = std::time::Instant::now();

        // Native shared insertion checks approved application content, not
        // agent capture. An explicitly retained legacy decision keeps its own
        // compatibility policy; plain native VCS does not need an agent session.
        if !options.skip_publication_gate {
            let shared_target = {
                let txn = self
                    .pristine
                    .read_txn()
                    .map_err(|e| RepositoryError::Database(e.to_string()))?;
                txn.get_view(&view_name)
                    .map_err(|e| RepositoryError::Database(e.to_string()))?
                    .map(|view| view.kind == atomic_core::pristine::ViewScope::Shared)
                    .unwrap_or(false)
            };
            if shared_target {
                let admission =
                    self.native_review_for_insert(&view_name, std::slice::from_ref(hash))?;
                options.review_approval = admission.approval;
                if !admission.configured {
                    options.review_decision = self
                        .review_decision_for_direct_insert(&view_name, std::slice::from_ref(hash))?
                        .map(|review| {
                            Hash::from_base32(review.decision.as_bytes())
                                .expect("verified review decision")
                        });
                    if options.review_decision.is_some() {
                        let closure = super::provenance_gate::reachable_closure(
                            self,
                            std::slice::from_ref(hash),
                        )?;
                        let provider = super::provenance_gate::local_session_mac_key_provider(self);
                        let did_provider = super::provenance_gate::local_did_key_provider(self);
                        self.enforce_publication_gate(
                            "shared-view insertion",
                            &closure,
                            Some(&provider),
                            Some(&did_provider),
                        )?;
                    }
                }
            }
        }

        let operation_context = if let Some(working_copy) = self.working_copy_id() {
            let operation_lock = self.try_lock_operation(working_copy)?;
            if let OperationHeadState::Diverged(heads) =
                self.consolidate_operation_heads_locked(&operation_lock)?
            {
                return Err(RepositoryError::OperationHeadsDiverged {
                    scope: OperationScope::WorkingCopy(working_copy).to_string(),
                    heads: heads.iter().map(ToString::to_string).collect(),
                });
            }
            let (before_state, after_state, sequence) = {
                let txn = self
                    .pristine
                    .read_txn()
                    .map_err(|error| RepositoryError::Database(error.to_string()))?;
                let view = txn
                    .get_view(&view_name)
                    .map_err(|error| RepositoryError::Database(error.to_string()))?
                    .ok_or_else(|| RepositoryError::ViewNotFound {
                        name: view_name.clone(),
                    })?;
                self.ensure_change_allowed_in_view(&txn, &view_name, &change)?;
                if let Some(change_id) = txn
                    .get_internal(hash)
                    .map_err(|error| RepositoryError::Database(error.to_string()))?
                {
                    if txn
                        .get_change_seq(&view, change_id)
                        .map_err(|error| RepositoryError::Database(error.to_string()))?
                        .is_some()
                    {
                        return Err(RepositoryError::ChangeAlreadyApplied {
                            hash: hash.to_base32(),
                        });
                    }
                }
                let before_record = self.working_copy_record(working_copy)?;
                let mut after_record = before_record.clone();
                let after_view_state = view.state.next(hash);
                if before_record.desired_view == view.id {
                    after_record.desired_state = after_view_state;
                }
                (
                    RepoStateRef {
                        view: Some(ViewStateRef {
                            name: view_name.clone(),
                            state: view.state,
                            set_id: None,
                        }),
                        working_copy: Some(super::operation::working_copy_state_ref(before_record)),
                        git: None,
                    },
                    RepoStateRef {
                        view: Some(ViewStateRef {
                            name: view_name.clone(),
                            state: after_view_state,
                            set_id: None,
                        }),
                        working_copy: Some(super::operation::working_copy_state_ref(after_record)),
                        git: None,
                    },
                    view.change_count,
                )
            };
            let operation = self.prepare_metadata_operation(
                &operation_lock,
                OperationKind::Insert,
                None,
                before_state,
                after_state,
                vec![MetadataTransition {
                    target: MetadataTarget::ViewChange {
                        view: view_name.clone(),
                        change: *hash,
                    },
                    expected_old: MetadataValue::Absent,
                    expected_new: MetadataValue::Sequence(sequence),
                }],
                std::iter::once(*hash)
                    .chain(options.review_decision)
                    .chain(options.review_approval.as_ref().map(|review| {
                        Hash::from_base32(review.approval.as_bytes())
                            .expect("verified native approval hash")
                    }))
                    .collect(),
                ActorRef::System {
                    name: "repository-insert".to_string(),
                },
                super::operation::current_operation_timestamp_ms(),
            )?;
            Some((operation_lock, operation))
        } else {
            None
        };

        if trace_insert {
            eprintln!(
                "[insert_change] hash={} load_change elapsed={:?} hunks={} deps={}",
                &hash.to_base32()[..12],
                t0.elapsed(),
                change.hunks().len(),
                change.dependencies().len(),
            );
        }

        // Get write transaction
        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        self.ensure_change_allowed_in_view(&txn, &view_name, &change)?;
        let before_view = txn
            .get_view(&view_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: view_name.clone(),
            })?;
        let before_visibility = graph_visibility_closure(&txn, &before_view)?;
        let before_projection = self.project_tree_for_visibility(&txn, &before_visibility)?;

        // Ingestion is independent of the selected view and of whether this
        // change created vertices. Edge-only deletes and attribute changes
        // already in the ambient graph must also be reference-only inserts.
        let t_check = std::time::Instant::now();
        let already_in_graph = if let Some(node_id) = txn
            .get_internal(hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        {
            let in_graph = txn
                .was_change_applied(node_id)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            log::debug!(
                "insert_change: hash={} node_id={:?} already_in_graph={}",
                hash.to_base32(),
                node_id,
                in_graph
            );
            in_graph
        } else {
            log::debug!(
                "insert_change: hash={} not in INTERNAL (new change)",
                hash.to_base32()
            );
            false
        };

        if trace_insert {
            eprintln!(
                "[insert_change] hash={} already_in_graph={} check elapsed={:?}",
                &hash.to_base32()[..12],
                already_in_graph,
                t_check.elapsed(),
            );
        }

        // Register the change to get an internal ID (or get existing ID).
        // (If get_internal succeeded above, register_change just returns
        // the existing ID without re-registering.)
        let change_id = txn
            .register_change(hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.put_change_deps(change_id, change.dependencies())
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        // Determine which view to use
        let preserve_existing_tree_paths = view_name != self.current_view;
        log::debug!(
            "insert_change: change_id={:?} view={} already_in_graph={} hunks={}",
            change_id,
            view_name,
            already_in_graph,
            change.hunks().len()
        );
        // Dev #206 parity: a change whose edges are ALREADY in the global
        // graph (cross-view insert) must not re-derive deferred-tree ops from
        // its hunks — the canonical journal already consumed that lifecycle
        // when the change was recorded, and appending target-specific ops
        // would grow the journal per insert (see
        // cross_view_insert_does_not_append_deferred_tree_ops). The
        // projection still publishes its prerequisites.
        let empty_replay = already_in_graph
            .then(|| Change::empty(ChangeHeader::new("insert replay (no tree ops)")));
        let tree_projection = if let Some(ref replay) = empty_replay {
            self.plan_tree_projection(
                &mut txn,
                change_id,
                *hash,
                replay,
                &[],
                preserve_existing_tree_paths,
            )?
        } else {
            self.plan_tree_projection(
                &mut txn,
                change_id,
                *hash,
                &change,
                &[],
                preserve_existing_tree_paths,
            )?
        };
        tree_projection.apply_prerequisites(&mut txn)?;
        // Apply to the graph (skips hunk application if already_in_graph)
        let t_graph = std::time::Instant::now();
        let mut outcome = if change.hashed.span.is_some() {
            if already_in_graph {
                crate::apply::write_span_hunks_with_index(
                    &mut txn, &view_name, change_id, hash, &change, &options, true,
                )
                .map_err(|e| RepositoryError::Apply(e.to_string()))?
            } else {
                write_recorded_graph_and_spans(
                    self, &mut txn, &view_name, change_id, hash, &change, &options,
                )?
            }
        } else {
            write_change_to_graph(
                &mut txn,
                &view_name,
                change_id,
                hash,
                &change,
                &options,
                already_in_graph,
            )
            .map_err(|e| RepositoryError::Apply(e.to_string()))?
        };

        if trace_insert {
            eprintln!(
                "[insert_change] hash={} write_graph elapsed={:?} atoms={}",
                &hash.to_base32()[..12],
                t_graph.elapsed(),
                outcome.stats.atoms_processed,
            );
        }

        let _affected_tree_paths = self.apply_tree_projection(
            &mut txn,
            &tree_projection,
            &view_name,
            preserve_existing_tree_paths,
        )?;

        // A FileMove hunk names only its destination. Compare canonical path
        // claims across the closure transition to refresh the source too, even
        // when another inode still owns it (a resolved same-name conflict).
        let after_view = txn
            .get_view(&view_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: view_name.clone(),
            })?;
        let after_visibility = graph_visibility_closure(&txn, &after_view)?;
        let after_projection = self.project_tree_for_visibility(&txn, &after_visibility)?;
        for path in before_projection
            .present_metadata
            .keys()
            .chain(after_projection.present_metadata.keys())
            .chain(before_projection.name_conflicts.keys())
            .chain(after_projection.name_conflicts.keys())
        {
            if before_projection.present_metadata.get(path)
                != after_projection.present_metadata.get(path)
                || before_projection.name_conflicts.get(path)
                    != after_projection.name_conflicts.get(path)
            {
                outcome.stats.affected_paths.insert(path.clone());
            }
        }
        let before_ids: std::collections::HashSet<_> =
            before_visibility.iter_dependency_first().copied().collect();
        for id in after_visibility
            .iter_dependency_first()
            .filter(|id| !before_ids.contains(id))
        {
            let hash = txn
                .get_external(*id)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .ok_or_else(|| {
                    RepositoryError::Database(format!("visible change {} has no hash", id.get()))
                })?;
            let inserted = self.load_change(&hash)?;
            outcome.stats.affected_paths.extend(
                inserted
                    .hunks()
                    .iter()
                    .filter_map(|op| op.path().map(str::to_owned)),
            );
            if let Some(patch) = &inserted.hashed.span {
                use atomic_core::change::span_patch::{ExternalFile, SpanOp};
                use atomic_core::pristine::span_patch_storage::SpanPatchReadTxn;
                for op in &patch.ops {
                    let file = match op {
                        SpanOp::Root { ordinal, .. } => ExternalFile {
                            owner: hash,
                            ordinal: *ordinal,
                        },
                        SpanOp::Edit { file, .. } => file.clone(),
                    };
                    let inode = txn
                        .span_file_inode(&file)
                        .map_err(|e| RepositoryError::Apply(e.to_string()))?
                        .ok_or_else(|| {
                            RepositoryError::Apply("span file mapping missing".into())
                        })?;
                    for (path, claim) in &after_projection.present_metadata {
                        if claim.inode == inode {
                            outcome.stats.affected_paths.insert(path.clone());
                        }
                    }
                    for (path, conflict) in &after_projection.name_conflicts {
                        if conflict.sides.iter().any(|side| side.inode == inode) {
                            outcome.stats.affected_paths.insert(path.clone());
                        }
                    }
                }
            }
        }

        // Commit the transaction
        log::debug!("insert_change: committing transaction...");
        if txn.kg_writes_enabled()? {
            self.project_view_kg(&mut txn)?;
        }
        let commit_start = std::time::Instant::now();
        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let commit_ms = commit_start.elapsed().as_millis();
        if trace_insert {
            eprintln!(
                "[insert_change] hash={} txn.commit elapsed={:?}",
                &hash.to_base32()[..12],
                commit_start.elapsed(),
            );
        }
        if commit_ms > 50 {
            log::warn!(
                "insert_change: SLOW txn.commit() took {}ms (change_id={:?})",
                commit_ms,
                change_id
            );
        } else {
            log::debug!("insert_change: txn.commit() took {}ms", commit_ms);
        }

        if let Some((operation_lock, operation)) = operation_context {
            self.apply_operation_metadata_locked(&operation_lock, operation.id())?;
            self.finalize_operation_verified(&operation_lock, operation.id())?;
        }

        if trace_insert {
            eprintln!(
                "[insert_change] hash={} complete total_elapsed={:?}",
                &hash.to_base32()[..12],
                t0.elapsed(),
            );
        }

        outcome.review_approval = options.review_approval.clone();
        Ok(outcome)
    }

    /// Insert a change with automatic dependency resolution.
    ///
    /// This method attempts to insert a change and all its missing dependencies.
    /// Dependencies are inserted in topological order (dependencies before
    /// dependents).
    ///
    /// # Arguments
    ///
    /// * `hash` - The hash of the change to insert
    /// * `options` - Options controlling insertion behavior
    ///
    /// # Returns
    ///
    /// An `InsertOutcome` containing aggregate statistics for all inserted changes.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - Any required change cannot be found
    /// - A cyclic dependency is detected
    /// - Maximum recursion depth is exceeded
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let result = repo.insert_change_rec(&hash, InsertOptions::default())?;
    /// println!("Inserted {} changes", result.stats.changes_applied);
    /// ```
    pub fn insert_change_rec(
        &self,
        hash: &Hash,
        mut options: InsertOptions,
    ) -> Result<InsertOutcome, RepositoryError> {
        let _review_boundary = self.review_evidence_lock()?;
        self.fence_legacy_span_storage(&self.load_change(hash)?)?;
        #[cfg(feature = "prototype-context-completion")]
        if !self
            .prototype_projection_for_hashes(&[*hash])?
            .effects
            .is_empty()
        {
            return Err(RepositoryError::InvalidOperation {
                message: "experimental context closure requires prototype_insert_composed before any membership mutation".into(),
            });
        }
        let _span_lock = if self.span_in_closure(std::slice::from_ref(hash))? {
            let lock = self.try_lock_workspace_operation(self.require_working_copy_id()?)?;
            self.preflight_span_references(
                options.view.as_deref().unwrap_or(&self.current_view),
                std::slice::from_ref(hash),
                false,
            )?;
            Some(lock)
        } else {
            None
        };
        let trace_insert = std::env::var_os("ATOMIC_TRACE_INSERT").is_some();
        let t0 = std::time::Instant::now();

        // Load the target change to get its dependencies.
        let _change = self.load_change(hash)?;

        // Get the view name
        let view_name = options.view.as_deref().unwrap_or(&self.current_view);

        if trace_insert {
            eprintln!(
                "[insert_change_rec] start hash={} view={}",
                &hash.to_base32()[..12],
                view_name,
            );
        }

        // Get a read transaction to check what's already inserted
        let read_txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let view = read_txn
            .get_view(view_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: view_name.to_string(),
            })?;

        // Collect every missing change (the target included) in dependency
        // order: a depth-first post-order over the dependency graph lists
        // each change after all of its dependencies. The previous
        // breadth-first list reversed was not topological (a dependency
        // listed after a sibling that needs it came out after that sibling),
        // so a closure referenced into a new view could apply a change
        // before the change its edges anchor to; the misanchored lines then
        // rendered twice (a branch seeded after merges rendered a merged
        // line both at the top and at the end of the file).
        let mut to_insert = Vec::new();
        let mut visited = std::collections::HashSet::new();
        let mut stack: Vec<(Hash, bool)> = vec![(*hash, false)];
        while let Some((current_hash, expanded)) = stack.pop() {
            if expanded {
                to_insert.push(current_hash);
                continue;
            }
            if !visited.insert(current_hash) {
                continue;
            }
            // Already inserted: its own dependencies are present by invariant.
            if let Ok(Some(id)) = read_txn.get_internal(&current_hash) {
                if read_txn.get_change_seq(&view, id).ok().flatten().is_some() {
                    continue;
                }
            }
            let dep_change = self.load_change(&current_hash)?;
            stack.push((current_hash, true));
            for dep in dep_change.dependencies() {
                if !visited.contains(dep) {
                    stack.push((*dep, false));
                }
            }
        }
        drop(read_txn);

        // Check the complete prospective content once before any mutation.
        // Intermediate per-change states are not separate review subjects.
        if !to_insert.is_empty() {
            let shared_target = view.kind == atomic_core::pristine::ViewScope::Shared;
            if shared_target && !options.skip_publication_gate {
                let admission = self.native_review_for_insert(view_name, &to_insert)?;
                options.review_approval = admission.approval;
                if !admission.configured {
                    options.review_decision = self
                        .review_decision_for_direct_insert(view_name, std::slice::from_ref(hash))?
                        .map(|review| {
                            Hash::from_base32(review.decision.as_bytes())
                                .expect("verified review decision")
                        });
                    if options.review_decision.is_some() {
                        let closure = super::provenance_gate::reachable_closure(self, &to_insert)?;
                        let provider = super::provenance_gate::local_session_mac_key_provider(self);
                        let did_provider = super::provenance_gate::local_did_key_provider(self);
                        self.enforce_publication_gate(
                            "shared-view insertion",
                            &closure,
                            Some(&provider),
                            Some(&did_provider),
                        )?;
                    }
                }
                options.skip_publication_gate = true;
            }
        }

        if trace_insert {
            eprintln!(
                "[insert_change_rec] dep_resolution complete to_insert={} visited={} elapsed={:?}",
                to_insert.len(),
                visited.len(),
                t0.elapsed(),
            );
        }

        // Now insert all changes in order
        let mut aggregate_stats = InsertStats::new();
        let mut final_state = Merkle::ZERO;
        let mut final_sequence = 0u64;
        let mut has_conflicts = false;
        let total = to_insert.len();

        for (i, change_hash) in to_insert.iter().enumerate() {
            let change_start = std::time::Instant::now();
            let outcome = self.insert_change(change_hash, options.clone())?;
            if trace_insert {
                eprintln!(
                    "[insert_change_rec] applied {}/{} hash={} elapsed={:?}",
                    i + 1,
                    total,
                    &change_hash.to_base32()[..12],
                    change_start.elapsed(),
                );
            }
            aggregate_stats.merge(outcome.stats);
            final_state = outcome.new_state;
            final_sequence = outcome.sequence;
            if outcome.has_conflicts {
                has_conflicts = true;
            }
        }

        if trace_insert {
            eprintln!(
                "[insert_change_rec] complete total_inserted={} total_elapsed={:?}",
                total,
                t0.elapsed(),
            );
        }

        let mut outcome =
            InsertOutcome::new(final_state, final_sequence, has_conflicts, aggregate_stats);
        outcome.review_approval = options.review_approval;
        Ok(outcome)
    }

    /// Write a recorded change to the repository.
    ///
    /// This method inserts a change that was just recorded, updating both the
    /// graph and the tree tables. It's the integration point between recording
    /// and inserting.
    ///
    /// Unlike `insert_change`, this method:
    /// - Takes the change directly (doesn't load from store)
    /// - Updates tree tables for FileAdd hunks
    /// - Assigns new inodes to added files
    ///
    /// # Arguments
    ///
    /// * `outcome` - The outcome from `record()` containing the change
    /// * `options` - Options controlling insertion behavior
    ///
    /// # Returns
    ///
    /// An `InsertOutcome` with the new state and statistics.
    ///
    /// # Errors
    ///
    /// Returns an error if:
    /// - The change has conflicts and `allow_conflicts` is false
    /// - Database operations fail
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let record_outcome = repo.record(header, options)?;
    /// let apply_outcome = repo.write_recorded(&record_outcome, InsertOptions::default())?;
    /// println!("Inserted with state: {}", apply_outcome.new_state.to_base32());
    /// ```
    pub fn write_recorded(
        &self,
        outcome: &RecordOutcome,
        options: InsertOptions,
    ) -> Result<InsertOutcome, RepositoryError> {
        self.write_recorded_replacing(outcome, options, None)
    }

    pub(super) fn write_recorded_replacing(
        &self,
        outcome: &RecordOutcome,
        mut options: InsertOptions,
        removal: Option<(&str, Hash)>,
    ) -> Result<InsertOutcome, RepositoryError> {
        let _review_boundary = self.review_evidence_lock()?;
        if self.is_remote_sandbox() {
            return self.submit_recorded(outcome);
        }
        let trace_record = std::env::var_os("ATOMIC_TRACE_RECORD").is_some();
        let change = outcome.change();
        let hash = outcome.hash();

        // A freshly-recorded change is applied to the view it was recorded on.
        // Its dependency closure is complete by construction, so it cannot
        // produce zombie or missing-context conflicts. Disable conflict
        // detection to skip the per-hunk zombie/deleted-context graph scans
        // (the dominant apply cost on large changes); the graph written is
        // identical, only the (empty) conflict report is skipped.
        options.track_conflicts = false;

        // Get write transaction
        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let view_name = options.view.as_deref().unwrap_or(&self.current_view);
        self.ensure_change_allowed_in_view(&txn, view_name, change)?;

        // Register the change to get an internal ID
        let change_id = txn
            .register_change(hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.put_change_deps(change_id, change.dependencies())
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        // Determine which view to use
        let preserve_existing_tree_paths = view_name != self.current_view;
        let tree_projection = self.plan_tree_projection(
            &mut txn,
            change_id,
            *hash,
            change,
            outcome.deleted_files(),
            preserve_existing_tree_paths,
        )?;
        tree_projection.apply_prerequisites(&mut txn)?;
        // Apply to the graph
        // For write_recorded, the change is always new (just recorded), so
        // already_in_graph is always false.
        let mut apply_outcome = write_recorded_graph_and_spans(
            self, &mut txn, view_name, change_id, hash, change, &options,
        )?;

        if let Some((removal_view_name, removed_hash)) = removal {
            let mut removal_view = txn
                .get_view(removal_view_name)
                .map_err(|error| RepositoryError::Database(error.to_string()))?
                .ok_or_else(|| RepositoryError::ViewNotFound {
                    name: removal_view_name.to_string(),
                })?;
            let removed_id = txn
                .get_internal(&removed_hash)
                .map_err(|error| RepositoryError::Database(error.to_string()))?
                .ok_or_else(|| RepositoryError::ChangeNotFound {
                    hash: removed_hash.to_base32(),
                })?;
            txn.del_change(&mut removal_view, removed_id, &removed_hash)
                .map_err(|error| RepositoryError::Database(error.to_string()))?
                .ok_or_else(|| RepositoryError::ChangeNotInView {
                    hash: removed_hash.to_base32(),
                    view: removal_view_name.to_string(),
                })?;
            txn.update_view(&removal_view)
                .map_err(|error| RepositoryError::Database(error.to_string()))?;
            // A private snapshot's membership changed, not the selected
            // working-copy closure. Projecting its namespace here would hide
            // pending deletions (or rename paths) from the next durable
            // record. Preserve the same selected-view boundary as the write
            // above, including separately staged working-copy paths.
            if removal_view_name == view_name {
                let final_view = txn
                    .get_view(view_name)
                    .map_err(|error| RepositoryError::Database(error.to_string()))?
                    .ok_or_else(|| RepositoryError::ViewNotFound {
                        name: view_name.to_string(),
                    })?;
                apply_outcome.new_state = final_view.state;
                apply_outcome.sequence = final_view.change_count;
            }
        }
        // Snapshot replacement deliberately has both the old and new private
        // references in the transaction until the old one is removed. Verify
        // the final view, not that transient overlap, before committing.
        validate_recorded_span_projection(self, &txn, view_name, *hash, change)?;
        self.apply_tree_projection(
            &mut txn,
            &tree_projection,
            view_name,
            preserve_existing_tree_paths,
        )?;
        if let Some((removal_view_name, _)) = removal {
            if removal_view_name == self.current_view {
                self.realign_tree_projection_in_txn(&mut txn, removal_view_name)?;
            }
        }

        // Commit the transaction
        let commit_start = std::time::Instant::now();
        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        if trace_record {
            eprintln!(
                "[write_recorded] txn.commit complete elapsed={:?}",
                commit_start.elapsed()
            );
        }

        Ok(apply_outcome)
    }

    pub(super) fn write_split_recorded(
        &self,
        index: &RecordOutcome,
        remainder: &RecordOutcome,
        baseline_view: &str,
        snapshot_view: &str,
        snapshot: Hash,
    ) -> Result<(InsertOutcome, InsertOutcome), RepositoryError> {
        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|error| RepositoryError::Database(error.to_string()))?;

        let index_outcome = write_recorded_in_txn(self, &mut txn, index, baseline_view)?;

        let mut private_view = txn
            .get_view(snapshot_view)
            .map_err(|error| RepositoryError::Database(error.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: snapshot_view.to_string(),
            })?;
        let snapshot_id = txn
            .get_internal(&snapshot)
            .map_err(|error| RepositoryError::Database(error.to_string()))?
            .ok_or_else(|| RepositoryError::ChangeNotFound {
                hash: snapshot.to_base32(),
            })?;
        txn.del_change(&mut private_view, snapshot_id, &snapshot)
            .map_err(|error| RepositoryError::Database(error.to_string()))?
            .ok_or_else(|| RepositoryError::ChangeNotInView {
                hash: snapshot.to_base32(),
                view: snapshot_view.to_string(),
            })?;
        txn.update_view(&private_view)
            .map_err(|error| RepositoryError::Database(error.to_string()))?;
        self.realign_tree_projection_in_txn(&mut txn, snapshot_view)?;

        // The remainder was assembled against the new durable index, so remove
        // the old snapshot from visibility before resolving/applying its contexts.
        let mut remainder_outcome =
            write_recorded_in_txn(self, &mut txn, remainder, snapshot_view)?;
        let private_view = txn
            .get_view(snapshot_view)
            .map_err(|error| RepositoryError::Database(error.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: snapshot_view.to_string(),
            })?;
        remainder_outcome.new_state = private_view.state;
        remainder_outcome.sequence = private_view.change_count;

        txn.commit()
            .map_err(|error| RepositoryError::Database(error.to_string()))?;
        Ok((index_outcome, remainder_outcome))
    }

    // Cross-View Insert Methods

    /// Get all changes inserted into a view.
    ///
    /// Returns changes in order from oldest (sequence 0) to newest.
    ///
    /// # Arguments
    ///
    /// * `view_name` - Name of the view to query (None = current view)
    ///
    /// # Returns
    ///
    /// Vector of (sequence, hash) pairs.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let changes = repo.get_view_changes(None)?;
    /// for (seq, hash) in changes {
    ///     println!("#{}: {}", seq, hash.to_base32());
    /// }
    /// ```
    pub fn get_view_changes(
        &self,
        view_name: Option<&str>,
    ) -> Result<Vec<(u64, Hash)>, RepositoryError> {
        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let name = view_name.unwrap_or(&self.current_view);
        let view = txn
            .get_view(name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: name.to_string(),
            })?;

        get_view_changes_fn(&txn, &view).map_err(|e| RepositoryError::Apply(e.to_string()))
    }

    /// Get changes that are in one view but not another.
    ///
    /// This is useful for determining what needs to be inserted when
    /// merging or cherry-picking between views.
    ///
    /// # Arguments
    ///
    /// * `from_view` - Source view name
    /// * `to_view` - Target view name (None = current view)
    ///
    /// # Returns
    ///
    /// Vector of hashes that are in `from_view` but not in `to_view`,
    /// in dependency order.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // Find what's in feature that's not in main
    /// let missing = repo.get_missing_changes_between("feature", Some("main"))?;
    /// println!("{} changes to insert", missing.len());
    /// ```
    pub fn get_missing_changes_between(
        &self,
        from_view: &str,
        to_view: Option<&str>,
    ) -> Result<Vec<Hash>, RepositoryError> {
        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let from = txn
            .get_view(from_view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: from_view.to_string(),
            })?;

        let to_name = to_view.unwrap_or(&self.current_view);
        let to = txn
            .get_view(to_name)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: to_name.to_string(),
            })?;

        get_missing_changes(&txn, &from, &to).map_err(|e| RepositoryError::Apply(e.to_string()))
    }

    /// Get changes up to a specific tag in a view.
    ///
    /// Returns all changes from sequence 0 up to and including the
    /// sequence where the tag was created.
    ///
    /// # Arguments
    ///
    /// * `tag_name` - Name of the tag
    /// * `view_name` - View to search (None = use tag's view)
    ///
    /// # Returns
    ///
    /// Vector of change hashes up to the tagged state.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let changes = repo.get_changes_up_to_tag("v1.0.0", None)?;
    /// println!("{} changes in release", changes.len());
    /// ```
    pub fn get_changes_up_to_tag(
        &self,
        tag_name: &str,
        view_name: Option<&str>,
    ) -> Result<Vec<Hash>, RepositoryError> {
        // Get the tag
        let tag = if let Some(view) = view_name {
            self.get_tag_from_view(tag_name, view)?
        } else {
            // Try current view first, then any view
            self.get_tag(tag_name)?.or(self.get_tag_any_view(tag_name)?)
        };

        let tag = tag.ok_or_else(|| RepositoryError::TagNotFound {
            name: tag_name.to_string(),
        })?;

        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let view = txn
            .get_view(&tag.view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: tag.view.clone(),
            })?;

        // Get changes up to and including the tag's sequence
        crate::apply::get_changes_up_to_seq(&txn, &view, tag.sequence)
            .map_err(|e| RepositoryError::Apply(e.to_string()))
    }

    /// Insert changes from one view into another.
    ///
    /// This is the main method for cross-view operations. It can:
    /// - Insert all missing changes from source to target
    /// - Insert only changes up to a specific tag
    /// - Insert only specific changes
    ///
    /// # Arguments
    ///
    /// * `options` - Options controlling the cross-view insert
    ///
    /// # Returns
    ///
    /// A `CrossViewInsertOutcome` with details about what was inserted.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // Insert all changes from feature to main
    /// let options = CrossViewInsertOptions::new("feature", "main");
    /// let result = repo.insert_from_view(options)?;
    /// println!("Inserted {} changes", result.changes_applied);
    ///
    /// // Insert changes up to a tag
    /// let options = CrossViewInsertOptions::new("feature", "main")
    ///     .up_to_tag("v1.0.0");
    /// let result = repo.insert_from_view(options)?;
    /// ```
    pub fn insert_from_view(
        &self,
        options: CrossViewInsertOptions,
    ) -> Result<CrossViewInsertOutcome, RepositoryError> {
        let _review_boundary = if options.dry_run {
            None
        } else {
            self.review_evidence_lock()?
        };
        let trace_insert = std::env::var_os("ATOMIC_TRACE_INSERT").is_some();
        let t0 = std::time::Instant::now();

        let mut outcome = CrossViewInsertOutcome::new();
        outcome.was_dry_run = options.dry_run;

        // Determine which changes to consider
        let source_changes = if !options.only_changes.is_empty() {
            // Use only specified changes
            options.only_changes.clone()
        } else if let Some(ref tag_name) = options.up_to_tag {
            // Get changes up to the tag
            self.get_changes_up_to_tag(tag_name, Some(&options.from_view))?
        } else {
            // Get all changes from source view
            self.get_view_changes(Some(&options.from_view))?
                .into_iter()
                .map(|(_, hash)| hash)
                .collect()
        };
        let _span_lock = if self.span_in_closure(&source_changes)? {
            // A read-only preview already excludes database writers and only
            // simulates on a disposable snapshot. Do not create operation-lock
            // artifacts in the observed repository for that read-only work.
            let lock = if options.dry_run && self.pristine.is_read_only() {
                None
            } else {
                Some(self.try_lock_workspace_operation(self.require_working_copy_id()?)?)
            };
            self.preflight_span_references(
                &options.to_view,
                &source_changes,
                !options.apply_dependencies,
            )?;
            lock
        } else {
            None
        };

        if trace_insert {
            eprintln!(
                "[insert_from_view] start from={} to={} source_changes={}",
                options.from_view,
                options.to_view,
                source_changes.len(),
            );
            eprintln!(
                "[insert_from_view] source_changes collected count={} elapsed={:?}",
                source_changes.len(),
                t0.elapsed(),
            );
        }

        // Filter to changes not already in target
        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        let to_view = txn
            .get_view(&options.to_view)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| RepositoryError::ViewNotFound {
                name: options.to_view.clone(),
            })?;
        let target_is_shared = to_view.kind == atomic_core::pristine::ViewScope::Shared;

        let missing = filter_missing_in_view(&txn, &to_view, &source_changes)
            .map_err(|e| RepositoryError::Apply(e.to_string()))?;

        // Track skipped changes
        let missing_set: std::collections::HashSet<_> = missing.iter().collect();
        for hash in &source_changes {
            if !missing_set.contains(hash) {
                outcome.skipped_hashes.push(*hash);
            }
        }

        if trace_insert {
            eprintln!(
                "[insert_from_view] filter_missing complete missing={} skipped={} elapsed={:?}",
                missing.len(),
                outcome.skipped_hashes.len(),
                t0.elapsed(),
            );
        }

        drop(txn);

        if missing.is_empty() {
            // Nothing to insert
            let txn = self
                .pristine
                .read_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let view = txn
                .get_view(&options.to_view)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .unwrap();
            outcome.new_state = view.state;
            outcome.sequence = view.change_count;
            return Ok(outcome);
        }

        // If dry run, just return what would be inserted
        if options.dry_run {
            if target_is_shared {
                outcome.review_approval = self
                    .native_review_for_insert(&options.to_view, &missing)?
                    .approval;
            }
            outcome.applied_hashes = missing;
            outcome.changes_applied = outcome.applied_hashes.len();
            return Ok(outcome);
        }

        // Validate the prospective target content before changing membership.
        // Native approval is independent of session capture and change shape.
        if target_is_shared {
            let admission = self.native_review_for_insert(&options.to_view, &missing)?;
            outcome.review_approval = admission.approval;
            if !admission.configured {
                outcome.review_decision = match self.review_decision_for_insert(
                    &options.from_view,
                    &options.to_view,
                    &missing,
                )? {
                    Some(review) => Some(review),
                    // Hash-set/cherry-pick callers have no source label. A
                    // different unreviewed label must not bypass a known
                    // decision over the same incoming changes either.
                    None => self.review_decision_for_direct_insert(&options.to_view, &missing)?,
                };
                if outcome.review_decision.is_some() {
                    let closure = super::provenance_gate::reachable_closure(self, &source_changes)?;
                    let provider = super::provenance_gate::local_session_mac_key_provider(self);
                    let did_provider = super::provenance_gate::local_did_key_provider(self);
                    self.enforce_publication_gate(
                        "triage promotion",
                        &closure,
                        Some(&provider),
                        Some(&did_provider),
                    )?;
                }
            }
        }

        // When the source view is Draft, its changes were recorded against
        // the view filter (GRAPH).  Inserting those changes
        // into a different view verifies edge context against a different
        // graph view, which produces spurious "missing context" conflicts.
        // These are architecturally expected — not real data conflicts —
        // so we automatically allow them for cross-view insert.
        let source_is_draft = {
            let txn = self
                .pristine
                .read_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.get_view(&options.from_view)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .map(|s| s.kind.is_draft())
                .unwrap_or(false)
        };

        let mut apply_opts = InsertOptions::default()
            .view(&options.to_view)
            .allow_conflict(options.allow_conflicts || source_is_draft);
        // The batch admission above covers this result; individual intermediate
        // revisions must not be mistaken for different, unapproved content.
        apply_opts.skip_publication_gate = target_is_shared;
        apply_opts.review_decision = outcome.review_decision.as_ref().map(|review| {
            Hash::from_base32(review.decision.as_bytes()).expect("verified review decision hash")
        });
        apply_opts.review_approval = outcome.review_approval.clone();

        let total_missing = missing.len();
        for (i, hash) in missing.iter().enumerate() {
            let change_start = std::time::Instant::now();

            let result = if options.apply_dependencies {
                self.insert_change_rec(hash, apply_opts.clone())
            } else {
                self.insert_change(hash, apply_opts.clone())
            };

            match result {
                Ok(apply_outcome) => {
                    if trace_insert {
                        let change_elapsed = change_start.elapsed();
                        eprintln!(
                            "[insert_from_view] change {}/{} hash={} elapsed={:?} cumulative={:?}",
                            i + 1,
                            total_missing,
                            &hash.to_base32()[..12],
                            change_elapsed,
                            t0.elapsed(),
                        );
                        if change_elapsed > std::time::Duration::from_millis(200) {
                            eprintln!(
                                "[insert_from_view] SLOW change hash={} took {:?}",
                                &hash.to_base32()[..12],
                                change_elapsed,
                            );
                        }
                    }

                    outcome.applied_hashes.push(*hash);
                    outcome.changes_applied += 1;
                    outcome.new_state = apply_outcome.new_state;
                    outcome.sequence = apply_outcome.sequence;
                    outcome
                        .affected_paths
                        .extend(apply_outcome.stats.affected_paths);
                    if apply_outcome.has_conflicts {
                        outcome.has_conflicts = true;
                    }
                }
                Err(e) => {
                    return Err(e);
                }
            }
        }

        if trace_insert {
            eprintln!(
                "[insert_from_view] complete applied={} skipped={} conflicts={} total_elapsed={:?}",
                outcome.changes_applied,
                outcome.skipped_hashes.len(),
                outcome.has_conflicts,
                t0.elapsed(),
            );
        }

        Ok(outcome)
    }

    /// Insert changes up to a tag from one view into another.
    ///
    /// This is a convenience method that combines `get_changes_up_to_tag`
    /// and `insert_from_view`.
    ///
    /// # Arguments
    ///
    /// * `tag_name` - Name of the tag to insert up to
    /// * `from_view` - Source view containing the tag
    /// * `to_view` - Target view (None = current view)
    ///
    /// # Returns
    ///
    /// A `CrossViewInsertOutcome` with details about what was inserted.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// // Insert release-1.0.0 from feature to main
    /// let result = repo.insert_tag_to_view("release-1.0.0", "feature", Some("main"))?;
    /// ```
    pub fn insert_tag_to_view(
        &self,
        tag_name: &str,
        from_view: &str,
        to_view: Option<&str>,
    ) -> Result<CrossViewInsertOutcome, RepositoryError> {
        let target = to_view.unwrap_or(&self.current_view);

        let options = CrossViewInsertOptions::new(from_view, target)
            .up_to_tag(tag_name)
            .with_dependencies(true);

        self.insert_from_view(options)
    }

    /// Cherry-pick specific changes from one view into another.
    ///
    /// # Arguments
    ///
    /// * `changes` - Hashes of changes to insert
    /// * `from_view` - Source view (for validation)
    /// * `to_view` - Target view (None = current view)
    ///
    /// # Returns
    ///
    /// A `CrossViewInsertOutcome` with details about what was inserted.
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// let result = repo.cherry_pick(&[hash1, hash2], "feature", None)?;
    /// ```
    pub fn cherry_pick(
        &self,
        changes: &[Hash],
        _from_view: &str,
        to_view: Option<&str>,
    ) -> Result<CrossViewInsertOutcome, RepositoryError> {
        let target = to_view.unwrap_or(&self.current_view);

        // For cherry-pick, we insert specific changes with dependencies
        let options = CrossViewInsertOptions::new("", target)
            .only_changes(changes.to_vec())
            .with_dependencies(true);

        self.insert_from_view(options)
    }

    /// Record a Git SHA → Atomic change mapping in the GIT_SHA_INDEX.
    ///
    /// Called after each commit is imported to enable O(1) incremental lookups.
    /// The `change_hash` is the Atomic Blake3 hash returned by write_import_*.
    pub fn index_git_sha(&self, git_sha: &str, change_hash: &Hash) -> Result<(), RepositoryError> {
        use atomic_core::pristine::GitShaIndexMutTxnT;

        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        // Get the entity_id for this change hash
        let entity_id = txn
            .get_internal(change_hash)
            .map_err(|e| RepositoryError::Database(e.to_string()))?
            .ok_or_else(|| {
                RepositoryError::Database(format!(
                    "Change hash not found in INTERNAL: {}",
                    change_hash.to_base32()
                ))
            })?;

        txn.put_git_sha(git_sha, entity_id)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        Ok(())
    }

    /// Record missing Git SHA → Atomic change mappings in one transaction.
    ///
    /// Existing mappings are skipped. If every mapping is already indexed the
    /// write transaction is dropped without committing, keeping incremental
    /// no-op imports free of per-change database writes.
    pub fn index_git_shas(&self, mappings: &[(String, Hash)]) -> Result<usize, RepositoryError> {
        use atomic_core::pristine::{GitShaIndexMutTxnT, GitShaIndexTxnT};

        if mappings.is_empty() {
            return Ok(0);
        }

        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let mut inserted = 0;

        for (git_sha, change_hash) in mappings {
            if txn
                .has_git_sha(git_sha)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
            {
                continue;
            }

            let entity_id = txn
                .get_internal(change_hash)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
                .ok_or_else(|| {
                    RepositoryError::Database(format!(
                        "Change hash not found in INTERNAL: {}",
                        change_hash.to_base32()
                    ))
                })?;
            txn.put_git_sha(git_sha, entity_id)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            inserted += 1;
        }

        if inserted == 0 {
            return Ok(0);
        }

        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        Ok(inserted)
    }

    /// Check if a Git SHA has been indexed.
    pub fn has_git_sha(&self, git_sha: &str) -> Result<bool, RepositoryError> {
        use atomic_core::pristine::GitShaIndexTxnT;

        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        txn.has_git_sha(git_sha)
            .map_err(|e| RepositoryError::Database(e.to_string()))
    }

    /// List indexed Git SHAs without loading historical change objects.
    pub fn indexed_git_shas(&self) -> Result<Vec<String>, RepositoryError> {
        use atomic_core::pristine::GitShaIndexTxnT;

        let txn = self
            .pristine
            .read_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.list_git_shas()
            .map_err(|e| RepositoryError::Database(e.to_string()))
    }

    /// Backfill the GIT_SHA_INDEX from existing imported changes.
    ///
    /// Scans all changes on the current view, looks for `unhashed.git.sha`,
    /// and populates the index. Idempotent — skips already-indexed SHAs.
    pub fn backfill_git_sha_index(&self) -> Result<usize, RepositoryError> {
        use crate::HistoryOptions;
        use atomic_core::pristine::GitShaIndexTxnT;

        let entries = self.log(HistoryOptions::default())?;
        let mut count = 0;

        for entry in &entries {
            if let Ok(change) = self.load_change(&entry.hash) {
                if let Some(ref unhashed) = change.unhashed {
                    if let Some(git) = unhashed.get("git") {
                        if let Some(sha) = git.get("sha").and_then(|v| v.as_str()) {
                            // Check if already indexed
                            {
                                let txn = self
                                    .pristine
                                    .read_txn()
                                    .map_err(|e| RepositoryError::Database(e.to_string()))?;
                                if txn.has_git_sha(sha).unwrap_or(false) {
                                    continue;
                                }
                            }
                            // Index it
                            if let Err(e) = self.index_git_sha(sha, &entry.hash) {
                                log::warn!(
                                    "Failed to index git SHA {}: {}",
                                    &sha[..8.min(sha.len())],
                                    e
                                );
                            } else {
                                count += 1;
                            }
                        }
                    }
                }
            }
        }

        Ok(count)
    }
}
