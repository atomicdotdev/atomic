//! Change insertion for Atomic VCS
//!
//! This module provides high-level functions for inserting changes into the
//! repository graph. Insertion is the process of taking a recorded change
//! and modifying the repository's internal graph to reflect its contents.
//!
//! # Overview
//!
//! Inserting a change involves several steps:
//!
//! 1. **Load**: Read the change from the change store
//! 2. **Validate**: Verify dependencies are present and change isn't already applied
//! 3. **Register**: Get an internal ID for the change
//! 4. **Apply Atoms**: Process each graph_op's atoms (vertices and edges)
//! 5. **Update View**: Add to change log and update Merkle state
//! 6. **Handle Conflicts**: Track zombies and missing contexts
//!
//! # Cross-View Operations
//!
//! Atomic supports inserting changes between views, enabling:
//!
//! - **Cherry-picking**: Insert specific changes from one view to another
//! - **View merging**: Insert all changes from one view to another
//! - **Tag-based insert**: Insert changes up to a tagged state
//!
//! ```rust,ignore
//! // Insert changes from feature view to main view
//! let options = CrossViewInsertOptions::new("feature", "main");
//! let result = repo.insert_from_view(options)?;
//!
//! // Insert changes up to a tag
//! let options = CrossViewInsertOptions::new("feature", "main")
//!     .up_to_tag("v1.0.0");
//! let result = repo.insert_from_view(options)?;
//! ```
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────────┐
//! │                      Change Insertion Flow                              │
//! ├─────────────────────────────────────────────────────────────────────────┤
//! │                                                                         │
//! │  Change Store           Pristine              Graph                     │
//! │  ┌──────────┐         ┌───────────┐        ┌─────────────────┐         │
//! │  │ load_    │ verify  │ register  │ insert │  Add Vertices   │         │
//! │  │ change() │ ──────▶ │ _change() │──────▶ │  Update Edges   │         │
//! │  └──────────┘         └───────────┘        └─────────────────┘         │
//! │       │                    │                       │                   │
//! │       │                    ▼                       ▼                   │
//! │       │            ┌───────────────┐       ┌─────────────────┐         │
//! │       │            │   NodeId      │       │  Updated View   │         │
//! │       └───────────▶│   Assigned    │       │  New State      │         │
//! │                    └───────────────┘       └─────────────────┘         │
//! │                                                                         │
//! └─────────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Dependency Resolution
//!
//! Changes in Atomic have explicit dependencies. Before a change can be
//! inserted, all its dependencies must already be present in the repository.
//! This module provides functions to:
//!
//! - Check if all dependencies are present
//! - Insert dependencies recursively if available
//! - Report missing dependencies for the user to resolve
//!
//! # Conflict Handling
//!
//! During insertion, conflicts can arise:
//!
//! - **Zombie vertices**: Content deleted by one change but modified by another
//! - **Missing context**: Context vertices that don't exist
//! - **Order conflicts**: Ambiguous insertion order
//!
//! These are tracked and can be reported to the user for resolution.
//!
//! # Example
//!
//! ```rust,ignore
//! use atomic_repository::{Repository, InsertOptions};
//!
//! let repo = Repository::open(".")?;
//!
//! // Insert a single change
//! let result = repo.apply_change(&hash, InsertOptions::default())?;
//! println!("Inserted change, new state: {}", result.new_state);
//!
//! // Insert with dependencies
//! let result = repo.apply_change_with_deps(&hash, InsertOptions::default())?;
//! if result.has_conflicts {
//!     println!("Warning: conflicts detected");
//! }
//! ```

mod cross_view;
mod queries;
mod types;

#[cfg(feature = "prototype-inode-transport")]
pub(crate) mod inode_transport_prototype;

#[cfg(test)]
mod tests;

pub use cross_view::{CrossViewInsertOptions, CrossViewInsertOutcome};
pub use queries::{
    filter_missing_in_view, get_changes_up_to_seq, get_missing_changes, get_view_changes,
    order_changes_by_deps,
};
pub use types::{InsertError, InsertOptions, InsertOutcome, InsertResult, InsertStats};

// Re-export format_hashes for internal use (tests)
#[cfg(test)]
pub(crate) use types::format_hashes;

use atomic_core::apply::{
    apply_file_ops_batched_with_inodes, apply_set_attr, compute_new_state,
    validate_can_apply_with_frontier, verify_causal_frontier, verify_dependencies,
    write_edge_map_with_frontier, write_new_vertex_with_frontier, ApplyGraphCache,
    CachedWriteGraphTxn, ConflictTracker, MissingContextConflict, Workspace, ZombieConflict,
};
use atomic_core::change::{Atom, AtomRef, Change, GraphOp};
use atomic_core::pristine::{GraphTxnT, MutTxnT, WriteTxn};
use atomic_core::types::{Base32, Hash, NodeId};
use std::collections::{HashSet, VecDeque};

// ── Core Insertion Functions ─────────────────────────────────────────

/// Check what dependencies are missing for a change.
///
/// This is useful for determining what needs to be fetched from a remote
/// before a change can be inserted.
///
/// # Arguments
///
/// * `txn` - Read transaction
/// * `change` - The change to check
///
/// # Returns
///
/// A vector of missing dependency hashes (empty if all deps are present).
pub fn check_missing_dependencies<T: GraphTxnT>(
    txn: &T,
    change: &Change,
) -> InsertResult<Vec<Hash>> {
    verify_dependencies(txn, change).map_err(|e| InsertError::Database(e.to_string()))
}

/// Determine the order to insert a set of changes respecting dependencies.
///
/// This performs a topological sort of the changes based on their
/// dependency relationships.
///
/// # Arguments
///
/// * `changes` - Map of change hash to change
///
/// # Returns
///
/// Ordered list of hashes to insert (dependencies first).
pub fn compute_insert_order(
    changes: &std::collections::HashMap<Hash, Change>,
) -> InsertResult<Vec<Hash>> {
    let mut order = Vec::new();
    let mut visited = HashSet::new();
    let mut in_progress = HashSet::new();

    fn visit(
        hash: &Hash,
        changes: &std::collections::HashMap<Hash, Change>,
        visited: &mut HashSet<Hash>,
        in_progress: &mut HashSet<Hash>,
        order: &mut Vec<Hash>,
    ) -> InsertResult<()> {
        if visited.contains(hash) {
            return Ok(());
        }
        if in_progress.contains(hash) {
            return Err(InsertError::CyclicDependency {
                message: format!("Cycle detected involving {}", hash.to_base32()),
            });
        }

        in_progress.insert(*hash);

        if let Some(change) = changes.get(hash) {
            for dep in change.dependencies() {
                if changes.contains_key(dep) {
                    visit(dep, changes, visited, in_progress, order)?;
                }
            }
        }

        in_progress.remove(hash);
        visited.insert(*hash);
        order.push(*hash);

        Ok(())
    }

    for hash in changes.keys() {
        visit(hash, changes, &mut visited, &mut in_progress, &mut order)?;
    }

    Ok(order)
}

/// Write a change to the graph and add it to a view's change log.
///
/// This function handles two cases:
/// 1. **New change**: The change hasn't been applied to the graph yet.
///    We apply all hunks and add it to the view's change log.
/// 2. **Existing change**: The change is already in the graph (applied via another view).
///    We skip hunk application and just add it to the view's change log.
///
/// This distinction is crucial because Atomic uses a shared graph model where
/// all views share the same underlying graph. When inserting a change from one
/// view to another, the graph already contains the change's vertices and edges.
///
/// # Arguments
///
/// * `txn` - Write transaction
/// * `view_name` - Name of the view to insert to
/// * `change_id` - Internal ID of the change
/// * `change_hash` - Hash of the change
/// * `change` - The change to insert
/// * `options` - Insertion options
/// * `already_in_graph` - Whether the change's edges are already in the graph
///
/// # Returns
///
/// The result of the insertion including new state and conflict info.
pub fn write_change_to_graph(
    txn: &mut WriteTxn<'_>,
    view_name: &str,
    change_id: NodeId,
    change_hash: &Hash,
    change: &Change,
    options: &InsertOptions,
    already_in_graph: bool,
) -> InsertResult<InsertOutcome> {
    write_change_to_graph_with_cache(
        txn,
        view_name,
        change_id,
        change_hash,
        change,
        options,
        already_in_graph,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_change_to_graph_with_cache(
    txn: &mut WriteTxn<'_>,
    view_name: &str,
    change_id: NodeId,
    change_hash: &Hash,
    change: &Change,
    options: &InsertOptions,
    already_in_graph: bool,
    cache: Option<&mut ApplyGraphCache>,
) -> InsertResult<InsertOutcome> {
    reject_unsupported_span_change(change)?;
    write_change_to_graph_inner(
        txn,
        view_name,
        change_id,
        change_hash,
        change,
        options,
        already_in_graph,
        cache,
    )
}

// The caller must either index the span operations in this transaction or
// have proved the existing ambient index before a reference-only insertion.
// The ordinary public writer must never discard span operations.
pub(crate) fn write_span_hunks_with_index(
    txn: &mut WriteTxn<'_>,
    view_name: &str,
    change_id: NodeId,
    change_hash: &Hash,
    change: &Change,
    options: &InsertOptions,
    already_in_graph: bool,
) -> InsertResult<InsertOutcome> {
    write_span_hunks_with_index_and_cache(
        txn,
        view_name,
        change_id,
        change_hash,
        change,
        options,
        already_in_graph,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn write_span_hunks_with_index_and_cache(
    txn: &mut WriteTxn<'_>,
    view_name: &str,
    change_id: NodeId,
    change_hash: &Hash,
    change: &Change,
    options: &InsertOptions,
    already_in_graph: bool,
    cache: Option<&mut ApplyGraphCache>,
) -> InsertResult<InsertOutcome> {
    if change.hashed.span.is_none() {
        return Err(InsertError::InvalidChange {
            message: "span change required".into(),
        });
    }
    write_change_to_graph_inner(
        txn,
        view_name,
        change_id,
        change_hash,
        change,
        options,
        already_in_graph,
        cache,
    )
}

#[allow(clippy::too_many_arguments)]
fn write_change_to_graph_inner(
    txn: &mut WriteTxn<'_>,
    view_name: &str,
    change_id: NodeId,
    change_hash: &Hash,
    change: &Change,
    options: &InsertOptions,
    already_in_graph: bool,
    cache: Option<&mut ApplyGraphCache>,
) -> InsertResult<InsertOutcome> {
    let mut workspace = Workspace::new();
    let mut conflict_tracker = ConflictTracker::new();
    let mut stats = InsertStats::new();

    // Get the current view
    let mut view = txn
        .open_or_create_view(view_name)
        .map_err(|e| InsertError::Database(e.to_string()))?;

    #[cfg(feature = "prototype-context-completion")]
    if change
        .hunks()
        .iter()
        .any(|op| matches!(op, GraphOp::PrototypeContext { .. }))
        && (options.prototype_context.is_none() || !view.kind.is_draft())
    {
        return Err(InsertError::InvalidChange {
            message: "experimental context carriers require atomic draft sandbox composition"
                .into(),
        });
    }

    // Validate we can apply (unless caller explicitly skipped validation,
    // e.g. rebuild_change_graph re-applying an existing change with new hunks).
    let verified_frontier = if options.skip_validation {
        // Rebuild paths may skip duplicate/dependency checks, but a causal
        // frontier is never accepted without complete local closure proof.
        verify_causal_frontier(txn, change)?
    } else {
        validate_can_apply_with_frontier(txn, &view, change_id, change_hash, change)?
    };

    // Only apply hunks if the change isn't already in the graph.
    // All edges go to the global GRAPH + INODE_GRAPH tables.
    let should_apply_hunks = !already_in_graph;

    log::debug!(
        "write_change_to_graph: change_id={:?} hash={} should_apply_hunks={} view_kind={:?}",
        change_id,
        change_hash.to_base32(),
        should_apply_hunks,
        view.kind
    );

    if should_apply_hunks {
        apply_change_hunks_locked(
            txn,
            &mut workspace,
            &mut conflict_tracker,
            &mut stats,
            change_id,
            change,
            &verified_frontier,
            options,
            cache,
        )?;
    }

    // Compute new state
    log::debug!("write_change_to_graph: computing new state + updating view");
    let new_state = compute_new_state(&view.state, change_hash);

    // Update the view
    let sequence = view.change_count + 1;
    txn.put_change(&mut view, change_id, change_hash)
        .map_err(|e| InsertError::Database(e.to_string()))?;

    // Update view state
    view.state = new_state;
    view.change_count = sequence;
    txn.update_view(&view)
        .map_err(|e| InsertError::Database(e.to_string()))?;
    log::debug!("write_change_to_graph: view update complete");

    // Build conflict summary
    let has_conflicts = conflict_tracker.has_conflicts();
    if has_conflicts && options.track_conflicts {
        stats.conflict_summary = Some(atomic_core::apply::ConflictSummary::from_tracker(
            &conflict_tracker,
        ));
        stats.conflicts_detected = conflict_tracker.total_conflict_count();
    }

    stats.changes_applied = 1;
    stats.applied_hashes.push(*change_hash);

    Ok(InsertOutcome::new(
        new_state,
        sequence,
        has_conflicts,
        stats,
    ))
}

/// Apply one change's hunks, attribute events, and FileOps to the global
/// graph **without advancing any view membership** (CB-6C isolated
/// resurrection builder).
///
/// The caller must have validated dependencies/causal frontier (graph-level
/// `verify_dependencies` + `verify_causal_frontier`; view-level
/// already-applied checks do not apply because membership is published
/// separately). The hunk pass, `SetAttr` events, and FileOps are identical to
/// [`write_change_to_graph`]; only the view-log update is absent, so a
/// rejected projection proof can abort the whole transaction without any
/// membership/checkpoint effect ever existing.
pub fn apply_change_hunks_without_membership(
    txn: &mut WriteTxn<'_>,
    change_id: NodeId,
    change: &Change,
    verified_frontier: &atomic_core::change::VerifiedCausalFrontier,
    options: &InsertOptions,
) -> InsertResult<InsertStats> {
    reject_unsupported_span_change(change)?;
    let mut workspace = Workspace::new();
    let mut conflict_tracker = ConflictTracker::new();
    let mut stats = InsertStats::new();
    apply_change_hunks_locked(
        txn,
        &mut workspace,
        &mut conflict_tracker,
        &mut stats,
        change_id,
        change,
        verified_frontier,
        options,
        None,
    )?;
    stats.changes_applied = 1;
    Ok(stats)
}

// Until the span index writer is integrated, publishing only the ordinary
// graph hunks would silently discard the span operations.
pub(crate) fn reject_unsupported_span_change(change: &Change) -> InsertResult<()> {
    if change.hashed.span.is_some() {
        return Err(InsertError::InvalidChange {
            message: "span changes require a span-aware repository writer".to_string(),
        });
    }
    Ok(())
}

/// The shared hunk/FileOps mutation stage of [`write_change_to_graph`] and
/// [`apply_change_hunks_without_membership`].
#[allow(clippy::too_many_arguments)]
fn apply_change_hunks_locked(
    txn: &mut WriteTxn<'_>,
    workspace: &mut Workspace,
    conflict_tracker: &mut ConflictTracker,
    stats: &mut InsertStats,
    change_id: NodeId,
    change: &Change,
    verified_frontier: &atomic_core::change::VerifiedCausalFrontier,
    options: &InsertOptions,
    mut cache: Option<&mut ApplyGraphCache>,
) -> InsertResult<()> {
    let trace_record = std::env::var_os("ATOMIC_TRACE_RECORD").is_some()
        || std::env::var_os("ATOMIC_TRACE_INSERT").is_some();

    #[cfg(feature = "prototype-context-completion")]
    for (ordinal, op) in change.hunks().iter().enumerate() {
        if let GraphOp::PrototypeContext { effect } = op {
            use atomic_core::change::prototype_context::ContextEffectRef;
            let hash = txn
                .get_external(change_id)
                .map_err(|e| InsertError::Database(e.to_string()))?
                .ok_or_else(|| InsertError::InvalidChange {
                    message: "context carrier has no hash".into(),
                })?;
            let valid = options
                .prototype_context
                .as_ref()
                .is_some_and(|projection| {
                    projection.effects.get(&ContextEffectRef {
                        change: hash,
                        ordinal: ordinal as u32,
                    }) == Some(effect)
                });
            if !valid {
                return Err(InsertError::InvalidChange {
                    message: "context operation requires validated atomic sandbox composition"
                        .into(),
                });
            }
        }
    }

    let hunks = change.hunks();
    let total_hunks = hunks.len();
    let hunk_phase_start = std::time::Instant::now();
    // Open GRAPH + INODE_GRAPH once for the whole hunk pass. All graph
    // reads and writes flow through this cached handle, so the tables are
    // opened twice per change instead of ~6 times per hunk. The scope ends
    // before the FileOps/view-update phase, which needs `&mut txn` again.
    {
        let initial_cache = cache.as_deref_mut().map(std::mem::take).unwrap_or_default();
        let mut cached = CachedWriteGraphTxn::from_cache(&*txn, initial_cache)
            .map_err(|e| InsertError::Database(e.to_string()))?;
        // A brand-new change has no pre-existing rows in GRAPH; register it in
        // the span index up front so every vertex written during this pass is
        // recorded directly in memory without ever requiring a GRAPH range scan.
        if !cached
            .has_change_in_graph(change_id)
            .map_err(|e| InsertError::Database(e.to_string()))?
        {
            cached.note_new_change(change_id);
        }
        for (hunk_idx, graph_op) in hunks.iter().enumerate() {
            if trace_record && (hunk_idx == 0 || (hunk_idx + 1) % 1_000 == 0) {
                eprintln!(
                    "[write_change_to_graph] applying hunk {}/{} elapsed={:?}",
                    hunk_idx + 1,
                    total_hunks,
                    hunk_phase_start.elapsed()
                );
            }
            write_hunk(
                &mut cached,
                workspace,
                conflict_tracker,
                change_id,
                graph_op,
                change,
                verified_frontier,
                options,
                stats,
            )?;
        }
        if let Some(shared) = cache {
            *shared = cached.into_cache();
        }
    }
    // Attribute events depend on structural FileAdd atoms having installed
    // the position→inode mapping, so apply them after the cached graph pass.
    for graph_op in hunks {
        if matches!(graph_op, GraphOp::SetAttr { .. }) {
            apply_set_attr(txn, change_id, graph_op)
                .map_err(|error| InsertError::Database(error.to_string()))?;
        }
    }
    if trace_record {
        eprintln!(
            "[write_change_to_graph] hunks complete count={} elapsed={:?}",
            total_hunks,
            hunk_phase_start.elapsed()
        );
    }

    // Apply FileOps to CRDT tables (semantic layer)
    // This enables human-readable diffs and token-level blame
    let preserve_legacy_as_ranges = change.hashed.span.is_none() && {
        use atomic_core::pristine::{CapabilityTxnT, SPAN_LEGACY_CONTEXT_CAPABILITY};
        txn.required_capability_version(SPAN_LEGACY_CONTEXT_CAPABILITY.id())
            .map_err(|e| InsertError::Database(e.to_string()))?
            .is_some()
    };
    if change.has_file_ops() && !preserve_legacy_as_ranges {
        let mut localized = None;
        if change.hashed.span.is_some() {
            localized = Some(
                atomic_core::change::span_patch::localize_file_ops(txn, change).map_err(
                    |error| InsertError::InvalidChange {
                        message: error.to_string(),
                    },
                )?,
            );
        }
        #[cfg(feature = "prototype-inode-transport")]
        if change.hashed.span.is_none() {
            localized = Some(
                inode_transport_prototype::localize(
                    txn,
                    change_id,
                    change,
                    #[cfg(feature = "prototype-context-completion")]
                    options.prototype_context.as_deref(),
                )
                .map_err(|message| InsertError::InvalidChange { message })?,
            );
        }
        let file_ops = localized.as_deref().unwrap_or_else(|| change.file_ops());
        if change.hashed.span.is_none()
            && file_ops.iter().any(|ops| {
                matches!(
                    ops.trunk_op(),
                    Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { .. })
                )
            })
        {
            return Err(InsertError::InvalidChange {
                message: "projected semantic edit requires a span change".into(),
            });
        }
        // Projected span edits are validated and applied by the span index
        // writer in this same transaction, not by the CRDT table writer.
        let regular_ops: Vec<_> = file_ops
            .iter()
            .filter(|ops| {
                !matches!(
                    ops.trunk_op(),
                    Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { .. })
                )
            })
            .cloned()
            .collect();
        let file_ops = regular_ops.as_slice();
        let file_ops_count = file_ops.len();
        log::debug!(
            "write_change_to_graph: applying {} FileOps to CRDT tables",
            file_ops_count
        );
        let crdt_start = std::time::Instant::now();
        if trace_record {
            eprintln!(
                "[write_change_to_graph] apply_file_ops start count={}",
                file_ops_count
            );
        }
        // FileAdd positions already have stable identities. TREE may still
        // describe another closure, or have no binding until projection runs.
        let mut created_inodes = std::collections::HashMap::new();
        for hunk in hunks {
            if let GraphOp::FileAdd {
                add_inode, path, ..
            } = hunk
            {
                let position = atomic_core::types::Position::new(change_id, add_inode.start);
                let inode = atomic_core::pristine::TreeTxnT::position_inode(txn, position)
                    .map_err(|error| InsertError::Database(error.to_string()))?
                    .ok_or_else(|| {
                        InsertError::Database(format!(
                            "FileAdd for '{path}' has no inode at {position}"
                        ))
                    })?;
                created_inodes.insert(path.clone(), inode);
            }
        }
        let _crdt_stats =
            apply_file_ops_batched_with_inodes(txn, change_id, file_ops, &created_inodes).map_err(
                |e: atomic_core::pristine::PristineError| InsertError::Database(e.to_string()),
            )?;
        let crdt_ms = crdt_start.elapsed().as_millis();
        if trace_record {
            eprintln!(
                "[write_change_to_graph] apply_file_ops complete elapsed={:?}",
                crdt_start.elapsed()
            );
        }
        if crdt_ms > 50 {
            log::warn!(
                "write_change_to_graph: SLOW apply_file_ops took {}ms ({} FileOps)",
                crdt_ms,
                file_ops_count
            );
        } else {
            log::debug!("write_change_to_graph: apply_file_ops took {}ms", crdt_ms);
        }
    } else {
        log::debug!("write_change_to_graph: no FileOps to apply");
    }

    // Vertex ownership cannot prove application of edge-only deletions,
    // attribute-only changes or empty commits. Publish completion with the
    // complete effects in this transaction, independently of view membership.
    txn.mark_change_applied(change_id)
        .map_err(|error| InsertError::Database(error.to_string()))?;
    Ok(())
}

/// Apply a single hunk's atoms through the cached graph writer.
///
/// Insertions and edge updates both read and write the graph exclusively via
/// `cached`, so the GRAPH/INODE_GRAPH tables are never reopened mid-hunk.
#[allow(clippy::too_many_arguments)]
fn write_hunk(
    txn: &mut CachedWriteGraphTxn<'_, '_>,
    workspace: &mut Workspace,
    conflict_tracker: &mut ConflictTracker,
    change_id: NodeId,
    graph_op: &GraphOp<Option<Hash>>,
    change: &Change,
    verified_frontier: &atomic_core::change::VerifiedCausalFrontier,
    options: &InsertOptions,
    stats: &mut InsertStats,
) -> InsertResult<()> {
    // Conflict detection (zombie / deleted-context scanning) is only meaningful
    // when applying a change that may race with content the change doesn't know
    // about — i.e. cross-view insert. A freshly-recorded change applied to its
    // own view (write_recorded sets `track_conflicts = false`) has a complete
    // dependency closure by construction and cannot conflict, so we skip the
    // scans. They only populate the conflict report; the graph written is
    // identical either way.
    let detect_conflicts = options.track_conflicts;
    for atom_ref in graph_op.atoms() {
        match atom_ref {
            AtomRef::Insertion(insertion) => {
                write_new_vertex_with_frontier(
                    txn,
                    workspace,
                    change_id,
                    insertion,
                    change,
                    verified_frontier,
                    detect_conflicts,
                )?;
                stats.atoms_processed += 1;
            }
            AtomRef::EdgeUpdate(edge_update) => {
                write_edge_map_with_frontier(
                    txn,
                    workspace,
                    change_id,
                    edge_update,
                    change,
                    verified_frontier,
                    detect_conflicts,
                )?;
                stats.atoms_processed += 1;
            }
            AtomRef::Atom(atom) => match atom {
                Atom::Insertion(nv) => {
                    write_new_vertex_with_frontier(
                        txn,
                        workspace,
                        change_id,
                        nv,
                        change,
                        verified_frontier,
                        detect_conflicts,
                    )?;
                    stats.atoms_processed += 1;
                }
                Atom::EdgeUpdate(em) => {
                    write_edge_map_with_frontier(
                        txn,
                        workspace,
                        change_id,
                        em,
                        change,
                        verified_frontier,
                        detect_conflicts,
                    )?;
                    stats.atoms_processed += 1;
                }
            },
        }

        if workspace.has_conflicts() {
            for missing_ctx in workspace.missing_contexts() {
                let conflict = if missing_ctx.is_predecessor {
                    MissingContextConflict::predecessors(missing_ctx.position, change_id)
                } else {
                    MissingContextConflict::successors(missing_ctx.position, change_id)
                };
                conflict_tracker.add_missing_context(conflict);
            }
            for zombie in workspace.zombies() {
                conflict_tracker.add_zombie(ZombieConflict::new(zombie.node));
            }
        }
    }

    Ok(())
}

// ── Dependency Collection ────────────────────────────────────────────

/// Collect all dependencies needed to insert a change.
///
/// This recursively collects all transitive dependencies.
///
/// # Arguments
///
/// * `txn` - Read transaction
/// * `change` - The change to collect dependencies for
/// * `available` - Set of available change hashes
/// * `max_depth` - Maximum recursion depth
///
/// # Returns
///
/// Set of all dependency hashes needed (not including those already applied).
pub fn collect_all_dependencies<T: GraphTxnT>(
    txn: &T,
    change: &Change,
    available: &HashSet<Hash>,
    max_depth: usize,
) -> InsertResult<HashSet<Hash>> {
    let mut needed = HashSet::new();
    let mut queue: VecDeque<(Hash, usize)> = VecDeque::new();
    let mut visited = HashSet::new();

    // Start with direct dependencies
    for dep in change.dependencies() {
        if !visited.contains(dep) {
            queue.push_back((*dep, 0));
            visited.insert(*dep);
        }
    }

    while let Some((hash, depth)) = queue.pop_front() {
        if depth > max_depth {
            return Err(InsertError::CyclicDependency {
                message: format!("Maximum dependency depth {} exceeded", max_depth),
            });
        }

        // Check if already in repository
        if txn
            .get_internal(&hash)
            .map_err(|e| InsertError::Database(e.to_string()))?
            .is_some()
        {
            continue;
        }

        // Check if available
        if available.contains(&hash) {
            needed.insert(hash);
            // Note: We'd need the actual change content to recurse further
            // For now, we assume available changes have their deps satisfied
        } else {
            needed.insert(hash);
        }
    }

    Ok(needed)
}
