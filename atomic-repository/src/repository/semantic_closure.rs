//! Memoized per-trunk CRDT branch state over a view's assembly closure.
//!
//! Resolving the semantic state of one path needs every branch the closure
//! has observed on that path's trunk and the latest predecessor of each.
//! Folding that from the closure means deserializing every visible change.
//! Doing it once per deleted path turned a commit that deletes or moves N
//! files into N full passes over the history, and once the view outgrew the
//! change store's LRU cache each pass re-read every change from disk: a
//! 113-file move in a 1,190-change view stalled `atomic git import` for more
//! than ten minutes on one commit.
//!
//! The memo folds each visible change exactly once per closure and answers
//! every trunk from the result. A closure is keyed by the view and the
//! exclusion set; the most recently used closures are kept side by side so
//! an import stream that alternates plain commits (no exclusions) with
//! merge commits (one exclusion set each) does not restart the fold on
//! every switch. A closure starts over when a previously folded change
//! leaves it, so an unrecord or a view switch never serves stale ops. New
//! changes are folded after the ones already folded, which is a
//! dependency-first order because a visible change never depends on one
//! that became visible later.

use std::collections::{BTreeMap, HashMap, HashSet};

use atomic_core::change::Change;
use atomic_core::crdt::{BranchId, BranchOp, TrunkId};
use atomic_core::pristine::GraphVisibilityClosure;
use atomic_core::types::{ChangePosition, Hash, NodeId};

/// How many closures the memo keeps side by side. Plain commits share one
/// key; each merge commit brings its own exclusion set.
const CLOSURE_CAPACITY: usize = 4;

/// One alive semantic line of a trunk in a view's effective closure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewSemanticLine {
    /// Stable semantic line identity.
    pub branch: BranchId,
    /// Owning change hash and byte range within that change's content blob,
    /// when the line's latest visible Insert/Modify carried a content range.
    pub vertex: Option<(Hash, ChangePosition, ChangePosition)>,
}

/// Every branch one closure has observed on a trunk: whether its last
/// operation left it alive, its latest predecessor, and its latest bound
/// content range from a visible Insert or Modify.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct TrunkBranchState {
    pub(super) alive: HashMap<BranchId, bool>,
    pub(super) after: BTreeMap<BranchId, Option<BranchId>>,
    pub(super) vertices: HashMap<BranchId, (NodeId, ChangePosition, ChangePosition)>,
}

/// Folded branch state for the most recently aligned closures; the closure
/// aligned last answers every query.
#[derive(Debug, Default)]
pub(super) struct SemanticClosureMemo {
    closures: Vec<FoldedClosure>,
    #[cfg(feature = "prototype-context-completion")]
    context_digest: Option<Hash>,
}

/// The fold of one `(view, exclusions)` closure.
#[derive(Debug)]
struct FoldedClosure {
    key: MemoKey,
    folded: HashSet<NodeId>,
    trunks: HashMap<TrunkId, TrunkBranchState>,
}

impl FoldedClosure {
    fn new(key: MemoKey) -> Self {
        Self {
            key,
            folded: HashSet::new(),
            trunks: HashMap::new(),
        }
    }

    fn describes(&self, visibility: &GraphVisibilityClosure) -> bool {
        self.folded
            .iter()
            .all(|change_id| visibility.contains(change_id))
    }
}

#[derive(Debug, PartialEq, Eq)]
struct MemoKey {
    view: String,
    excluded: Vec<Hash>,
}

impl MemoKey {
    fn new(view: &str, excluded: &[Hash]) -> Self {
        let mut excluded = excluded.to_vec();
        excluded.sort();
        excluded.dedup();
        Self {
            view: view.to_string(),
            excluded,
        }
    }
}

impl SemanticClosureMemo {
    #[cfg(feature = "prototype-context-completion")]
    pub(super) fn align_context(&mut self, digest: Hash) {
        if self.context_digest != Some(digest) {
            self.closures.clear();
            self.context_digest = Some(digest);
        }
    }
    /// Make the closure of `view` under `excluded` the current one: its
    /// folded prefix is kept when every folded change is still visible,
    /// otherwise it starts over. The closures aligned least recently are
    /// dropped beyond `CLOSURE_CAPACITY`.
    pub(super) fn align(
        &mut self,
        view: &str,
        excluded: &[Hash],
        visibility: &GraphVisibilityClosure,
    ) {
        let key = MemoKey::new(view, excluded);
        let retained = self
            .closures
            .iter()
            .position(|closure| closure.key == key)
            .map(|index| self.closures.remove(index));
        let current = match retained {
            Some(closure) if closure.describes(visibility) => closure,
            _ => FoldedClosure::new(key),
        };
        self.closures.insert(0, current);
        self.closures.truncate(CLOSURE_CAPACITY);
    }

    pub(super) fn is_folded(&self, change_id: NodeId) -> bool {
        self.closures
            .first()
            .is_some_and(|closure| closure.folded.contains(&change_id))
    }

    /// Fold one visible change's semantic ops into every trunk of the
    /// current closure. Folding the same change twice, or folding before
    /// any closure was aligned, is a no-op.
    pub(super) fn fold(&mut self, change_id: NodeId, change: &Change) {
        let Some(closure) = self.closures.first_mut() else {
            return;
        };
        if !closure.folded.insert(change_id) {
            return;
        }
        for ops in change.file_ops() {
            if matches!(
                ops.trunk_op(),
                Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { .. })
            ) {
                continue;
            }
            let trunk = resolve_trunk(change_id, ops.trunk_id());
            let state = closure.trunks.entry(trunk).or_default();
            for line in ops.line_ops() {
                let branch = resolve_branch(change_id, line.branch_id());
                match line.operation() {
                    BranchOp::Insert { after, .. } => {
                        state.alive.insert(branch, true);
                        state
                            .after
                            .insert(branch, after.map(|id| resolve_branch(change_id, id)));
                        if let Some((start, end)) = line.content_range() {
                            state.vertices.insert(branch, (change_id, start, end));
                        }
                    }
                    BranchOp::Modify { .. } => {
                        state.alive.insert(branch, true);
                        if let Some((start, end)) = line.content_range() {
                            state.vertices.insert(branch, (change_id, start, end));
                        }
                    }
                    BranchOp::Restore { .. } => {
                        state.alive.insert(branch, true);
                    }
                    BranchOp::Delete { .. } => {
                        state.alive.insert(branch, false);
                    }
                    BranchOp::Reparent { new_after, .. } => {
                        state
                            .after
                            .insert(branch, new_after.map(|id| resolve_branch(change_id, id)));
                    }
                }
            }
        }
    }

    /// The folded state of `trunk` in the current closure; empty when the
    /// closure never touched it.
    pub(super) fn trunk(&self, trunk: &TrunkId) -> TrunkBranchState {
        self.closures
            .first()
            .and_then(|closure| closure.trunks.get(trunk))
            .cloned()
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub(super) fn folded_len(&self) -> usize {
        self.closures
            .first()
            .map_or(0, |closure| closure.folded.len())
    }

    #[cfg(test)]
    pub(super) fn closure_count(&self) -> usize {
        self.closures.len()
    }
}

/// A trunk id recorded relative to its own change resolves to that change.
fn resolve_trunk(change_id: NodeId, raw: TrunkId) -> TrunkId {
    if raw.change_id().is_root() {
        TrunkId::new(change_id, raw.file_idx())
    } else {
        raw
    }
}

/// A branch id recorded relative to its own change resolves to that change.
fn resolve_branch(change_id: NodeId, raw: BranchId) -> BranchId {
    if raw.change_id().is_root() {
        BranchId::new(change_id, raw.branch_idx())
    } else {
        raw
    }
}

#[cfg(test)]
mod vertex_tests {
    use super::*;
    use atomic_core::change::ops::{FileOps, LineOps};
    use atomic_core::change::ChangeHeader;
    use atomic_core::crdt::{LeafOp, TrunkOp};
    use atomic_core::diff::token::TokenKind;

    fn make_change(file_ops: Vec<FileOps>, contents: Vec<u8>) -> Change {
        let mut change = Change::new(ChangeHeader::new("test"), vec![], contents, vec![]);
        change.hashed.file_ops = file_ops;
        change
    }

    #[test]
    fn fold_tracks_vertices_across_insert_modify_delete_restore_and_reparent() {
        let ch1 = NodeId::new(1);
        let ch2 = NodeId::new(2);
        let ch3 = NodeId::new(3);
        let ch4 = NodeId::new(4);
        let trunk = TrunkId::new(ch1, 0);
        let b0 = BranchId::new(ch1, 0);
        let b1 = BranchId::new(ch1, 1);

        let mut add = FileOps::create(TrunkId::ROOT, "f.txt".into(), None);
        let mut l0 = LineOps::insert(
            BranchId::new(NodeId::ROOT, 0),
            None,
            vec![LeafOp::Insert {
                after: None,
                kind: TokenKind::Word,
                content: b"one\n".to_vec(),
            }],
        );
        l0.set_content_range(ChangePosition::new(0), ChangePosition::new(4));
        let mut l1 = LineOps::insert(
            BranchId::new(NodeId::ROOT, 1),
            Some(BranchId::new(NodeId::ROOT, 0)),
            vec![LeafOp::Insert {
                after: None,
                kind: TokenKind::Word,
                content: b"two\n".to_vec(),
            }],
        );
        l1.set_content_range(ChangePosition::new(4), ChangePosition::new(8));
        add.add_line_op(l0);
        add.add_line_op(l1);
        let c1 = make_change(vec![add], b"one\ntwo\n".to_vec());

        let mut modify = FileOps::edit(trunk, "f.txt".into());
        let mut mod_l1 = LineOps::modify(
            b1,
            vec![],
            vec![LeafOp::Insert {
                after: None,
                kind: TokenKind::Word,
                content: b"TWO\n".to_vec(),
            }],
        );
        mod_l1.set_content_range(ChangePosition::new(10), ChangePosition::new(14));
        modify.add_line_op(mod_l1);
        let c2 = make_change(vec![modify], vec![0u8; 14]);

        let mut del = FileOps::edit(trunk, "f.txt".into());
        del.add_line_op(LineOps::delete_empty(b1));
        let c3 = make_change(vec![del], vec![]);

        let mut restore_and_reparent = FileOps::edit(trunk, "f.txt".into());
        restore_and_reparent.add_line_op(LineOps::restore(b1));
        restore_and_reparent.add_line_op(LineOps::new(
            b1,
            BranchOp::Reparent {
                branch: b1,
                new_after: None,
            },
        ));
        let c4 = make_change(vec![restore_and_reparent], vec![]);

        let mut memo = SemanticClosureMemo::default();
        let visibility = GraphVisibilityClosure::empty();
        memo.align("dev", &[], &visibility);
        memo.fold(ch1, &c1);
        memo.fold(ch2, &c2);
        memo.fold(ch3, &c3);
        memo.fold(ch4, &c4);

        let state = memo.trunk(&trunk);
        assert_eq!(state.alive.get(&b0), Some(&true));
        assert_eq!(state.alive.get(&b1), Some(&true));
        assert_eq!(
            state.vertices.get(&b0),
            Some(&(ch1, ChangePosition::new(0), ChangePosition::new(4)))
        );
        // Modify updated b1's vertex, and subsequent Delete + Restore + Reparent
        // preserved the modified vertex rather than clearing or overwriting it.
        assert_eq!(
            state.vertices.get(&b1),
            Some(&(ch2, ChangePosition::new(10), ChangePosition::new(14)))
        );
        assert_eq!(state.after.get(&b1), Some(&None));
        assert!(!matches!(
            c4.file_ops()[0].trunk_op(),
            Some(TrunkOp::ProjectedSpanEdit { .. })
        ));
    }
}

#[cfg(all(test, feature = "prototype-context-completion"))]
mod context_tests {
    use super::*;

    #[test]
    fn changed_completion_digest_discards_previously_successful_folds() {
        let a = Hash::of(b"bound");
        let b = Hash::of(b"exact reversal or removal");
        let mut memo = SemanticClosureMemo::default();
        memo.align_context(a);
        let mut closure = FoldedClosure::new(MemoKey::new("sandbox", &[]));
        closure.folded.insert(NodeId::new(1));
        memo.closures.push(closure);
        memo.align_context(a);
        assert!(memo.is_folded(NodeId::new(1)));
        memo.align_context(b);
        assert!(!memo.is_folded(NodeId::new(1)));
        assert_eq!(memo.closure_count(), 0);
    }
}
