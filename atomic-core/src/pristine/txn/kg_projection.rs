//! Where the knowledge graph is derived into.
//!
//! The projections that derive the graph (changes, views, session turns,
//! attestations, vault entries) write nodes and edges and read a handful of
//! source rows beside them. [`KgProjectionTxn`] is exactly that surface, so
//! the same projection code can write the graph tables of a write
//! transaction, or derive a graph in memory over a read transaction
//! ([`KgOverlay`]) without touching the database at all.

use std::collections::BTreeMap;

use redb::ReadableTable;

use super::{ReadTxn, WriteTxn};
use crate::change::session::{SessionManifest, SessionRecord, SessionTurn};
use crate::kg::project_id::ProjectIdentityRecord;
use crate::pristine::tables::{
    encode_edge_key, SESSIONS, SESSION_HEADS, SESSION_MANIFESTS, SESSION_TURNS,
};
use crate::pristine::vault::{KgEdge, KgNode, VaultManifest};
use crate::pristine::{
    GraphTxnT, KgMutTxnT, KgTxnT, PristineError, PristineResult, VaultTxnT, ViewState, ViewTxnT,
};
use crate::types::Hash;

/// A session and its turns, in turn order.
pub type SessionRows = Vec<(SessionRecord, Vec<SessionTurn>)>;

/// The session a session was forked from: its id, the turn it forked at, and
/// the parent's manifest.
pub type SessionLineage = (String, u32, Hash);

fn serialization(error: impl std::fmt::Display) -> PristineError {
    PristineError::Serialization {
        message: error.to_string(),
    }
}

/// Keep asserted classes identical across stored and in-memory projections.
pub(super) fn validate_kg_node_classes(node: &KgNode) -> PristineResult<()> {
    if node.types.is_empty()
        || node
            .types
            .iter()
            .any(|iri| !crate::kg::iri::is_asserted_class(iri))
    {
        return Err(serialization(
            "node must have canonical or extension asserted classes",
        ));
    }
    Ok(())
}

/// What a projection of the knowledge graph writes to and reads from.
pub trait KgProjectionTxn: KgMutTxnT {
    /// Whether graph writes take effect here. A stale graph that is not being
    /// rebuilt ignores them.
    fn kg_writes_enabled(&self) -> PristineResult<bool>;
    fn project_identity(&self) -> PristineResult<Option<ProjectIdentityRecord>>;
    /// The stored vault manifest (the working vault's).
    fn vault_manifest(&self) -> PristineResult<VaultManifest>;
    fn view_exists(&self, name: &str) -> PristineResult<bool>;
    /// Whether the change or provenance object `hash` is registered.
    fn has_internal(&self, hash: &Hash) -> PristineResult<bool>;
    /// Every view, as stored.
    fn views(&self) -> PristineResult<Vec<ViewState>>;
    /// The changes `view` lists directly, in its log order.
    fn view_change_hashes(&self, view: &ViewState) -> PristineResult<Vec<Hash>>;
    fn session_lineage(&self, session_id: &str) -> PristineResult<Option<SessionLineage>>;
    fn session_rows(&self) -> PristineResult<SessionRows>;
    fn signer_key(&self, did: &str) -> PristineResult<Option<String>>;
    /// Every node derived so far, by id.
    fn all_kg_nodes(&self) -> PristineResult<Vec<KgNode>>;
    /// Every edge derived so far, by (from, to, kind).
    fn all_kg_edges(&self) -> PristineResult<Vec<KgEdge>>;
}

fn views_of(txn: &impl ViewTxnT) -> PristineResult<Vec<ViewState>> {
    let mut views = Vec::new();
    for name in txn.list_views()? {
        views.extend(txn.get_view(&name)?);
    }
    Ok(views)
}

fn view_change_hashes_of(txn: &impl ViewTxnT, view: &ViewState) -> PristineResult<Vec<Hash>> {
    let mut hashes = Vec::new();
    for row in txn.iter_changes(view, 0)? {
        let (_, change, _) = row?;
        hashes.extend(txn.get_external(change)?);
    }
    Ok(hashes)
}

fn lineage_from(
    head: Option<[u8; 32]>,
    manifest_of: impl Fn(&[u8; 32]) -> PristineResult<Option<SessionManifest>>,
) -> PristineResult<Option<SessionLineage>> {
    let Some(head) = head else {
        return Ok(None);
    };
    let Some(manifest) = manifest_of(&head)? else {
        return Ok(None);
    };
    let (Some(parent), Some(turn)) = (manifest.parent_session, manifest.fork_turn) else {
        return Ok(None);
    };
    Ok(manifest_of(parent.as_bytes())?
        .map(|parent_manifest| (parent_manifest.session_id, turn, parent)))
}

fn rows_from(
    turns: impl Iterator<Item = PristineResult<SessionTurn>>,
    sessions: impl Iterator<Item = PristineResult<SessionRecord>>,
) -> PristineResult<SessionRows> {
    let mut by_session = BTreeMap::<String, Vec<SessionTurn>>::new();
    for turn in turns {
        let turn = turn?;
        by_session
            .entry(turn.session_id.clone())
            .or_default()
            .push(turn);
    }
    let mut result = Vec::new();
    for record in sessions {
        let record = record?;
        let mut rows = by_session.remove(&record.session_id).unwrap_or_default();
        rows.sort_by_key(|row| row.turn_number);
        result.push((record, rows));
    }
    Ok(result)
}

impl KgProjectionTxn for WriteTxn<'_> {
    fn kg_writes_enabled(&self) -> PristineResult<bool> {
        WriteTxn::kg_writes_enabled(self)
    }
    fn project_identity(&self) -> PristineResult<Option<ProjectIdentityRecord>> {
        WriteTxn::project_identity(self)
    }
    fn vault_manifest(&self) -> PristineResult<VaultManifest> {
        self.get_vault_manifest()
    }
    fn view_exists(&self, name: &str) -> PristineResult<bool> {
        Ok(self.get_view(name)?.is_some())
    }
    fn has_internal(&self, hash: &Hash) -> PristineResult<bool> {
        Ok(self.get_internal(hash)?.is_some())
    }
    fn views(&self) -> PristineResult<Vec<ViewState>> {
        views_of(self)
    }
    fn view_change_hashes(&self, view: &ViewState) -> PristineResult<Vec<Hash>> {
        view_change_hashes_of(self, view)
    }
    fn session_lineage(&self, session_id: &str) -> PristineResult<Option<SessionLineage>> {
        let heads = self.txn.open_table(SESSION_HEADS)?;
        let manifests = self.txn.open_table(SESSION_MANIFESTS)?;
        let head = heads.get(session_id)?.map(|head| *head.value());
        lineage_from(head, |hash| {
            manifests
                .get(hash)?
                .map(|bytes| SessionManifest::from_bytes(bytes.value()).map_err(serialization))
                .transpose()
        })
    }
    fn session_rows(&self) -> PristineResult<SessionRows> {
        WriteTxn::kg_session_rows(self)
    }
    fn signer_key(&self, did: &str) -> PristineResult<Option<String>> {
        WriteTxn::signer_key(self, did)
    }
    fn all_kg_nodes(&self) -> PristineResult<Vec<KgNode>> {
        WriteTxn::all_kg_nodes(self)
    }
    fn all_kg_edges(&self) -> PristineResult<Vec<KgEdge>> {
        WriteTxn::all_kg_edges(self)
    }
}

/// A knowledge graph derived in memory over a read transaction.
///
/// It starts empty, as the graph tables do when a rebuild begins. Nodes and
/// edges written to it stay here; source rows (project identity, views,
/// sessions, signer keys) are read from the transaction. Nothing is written
/// to the database, and the graph tables the database holds are not read.
pub struct KgOverlay<'a> {
    source: &'a ReadTxn,
    /// Node id → the node as the tables would store it.
    nodes: BTreeMap<String, Vec<u8>>,
    /// Edge key (from, to, kind) → the edge as the tables would store it.
    edges: BTreeMap<String, Vec<u8>>,
}

impl<'a> KgOverlay<'a> {
    pub fn new(source: &'a ReadTxn) -> Self {
        Self {
            source,
            nodes: BTreeMap::new(),
            edges: BTreeMap::new(),
        }
    }

    fn node(bytes: &[u8]) -> PristineResult<KgNode> {
        KgNode::from_json(bytes).map_err(serialization)
    }

    fn edge(bytes: &[u8]) -> PristineResult<KgEdge> {
        serde_json::from_slice(bytes).map_err(serialization)
    }

    fn edges_where(&self, keep: impl Fn(&KgEdge) -> bool) -> PristineResult<Vec<KgEdge>> {
        let mut edges = Vec::new();
        for bytes in self.edges.values() {
            let edge = Self::edge(bytes)?;
            if keep(&edge) {
                edges.push(edge);
            }
        }
        Ok(edges)
    }
}

impl KgTxnT for KgOverlay<'_> {
    fn get_kg_node(&self, id: &str) -> PristineResult<Option<KgNode>> {
        self.nodes
            .get(id)
            .map(|bytes| Self::node(bytes))
            .transpose()
    }

    fn get_kg_edges_from(&self, node_id: &str) -> PristineResult<Vec<KgEdge>> {
        self.edges_where(|edge| edge.from_id == node_id)
    }

    fn get_kg_edges_to(&self, node_id: &str) -> PristineResult<Vec<KgEdge>> {
        self.edges_where(|edge| edge.to_id == node_id)
    }

    /// A derived graph is read whole; it keeps no full-text index.
    fn kg_fts_search(&self, _query: &str, _limit: usize) -> PristineResult<Vec<KgNode>> {
        Ok(Vec::new())
    }

    fn kg_fts_match_ids(&self, _query: &str) -> PristineResult<Vec<(String, usize)>> {
        Ok(Vec::new())
    }

    fn count_kg_nodes(&self) -> PristineResult<usize> {
        Ok(self.nodes.len())
    }

    fn kg_node_ids_by_source(&self, sources: &[&str]) -> PristineResult<Vec<String>> {
        let mut ids = Vec::new();
        for (id, bytes) in &self.nodes {
            if sources.contains(&Self::node(bytes)?.source.as_str()) {
                ids.push(id.clone());
            }
        }
        Ok(ids)
    }

    fn count_kg_edges(&self) -> PristineResult<usize> {
        Ok(self.edges.len())
    }
}

impl KgMutTxnT for KgOverlay<'_> {
    fn upsert_kg_node(&mut self, node: &KgNode) -> PristineResult<()> {
        validate_kg_node_classes(node)?;
        self.nodes.insert(
            node.id.clone(),
            serde_json::to_vec(node).map_err(serialization)?,
        );
        Ok(())
    }

    fn upsert_kg_edge(&mut self, edge: &KgEdge) -> PristineResult<()> {
        self.edges.insert(
            encode_edge_key(&edge.from_id, &edge.to_id, &edge.kind),
            serde_json::to_vec(edge).map_err(serialization)?,
        );
        Ok(())
    }

    fn del_kg_node(&mut self, id: &str) -> PristineResult<bool> {
        self.del_kg_edges_for_node(id)?;
        Ok(self.nodes.remove(id).is_some())
    }

    fn del_kg_edge(&mut self, from_id: &str, to_id: &str, kind: &str) -> PristineResult<bool> {
        Ok(self
            .edges
            .remove(&encode_edge_key(from_id, to_id, kind))
            .is_some())
    }

    fn del_kg_edges_for_node(&mut self, node_id: &str) -> PristineResult<usize> {
        let touching: Vec<String> = self
            .edges_where(|edge| edge.from_id == node_id || edge.to_id == node_id)?
            .iter()
            .map(|edge| encode_edge_key(&edge.from_id, &edge.to_id, &edge.kind))
            .collect();
        for key in &touching {
            self.edges.remove(key);
        }
        Ok(touching.len())
    }

    fn init_kg(&mut self) -> PristineResult<()> {
        Ok(())
    }
}

impl KgProjectionTxn for KgOverlay<'_> {
    fn kg_writes_enabled(&self) -> PristineResult<bool> {
        Ok(true)
    }
    fn project_identity(&self) -> PristineResult<Option<ProjectIdentityRecord>> {
        self.source.project_identity()
    }
    fn vault_manifest(&self) -> PristineResult<VaultManifest> {
        self.source.get_vault_manifest()
    }
    fn view_exists(&self, name: &str) -> PristineResult<bool> {
        Ok(self.source.get_view(name)?.is_some())
    }
    fn has_internal(&self, hash: &Hash) -> PristineResult<bool> {
        Ok(self.source.get_internal(hash)?.is_some())
    }
    fn views(&self) -> PristineResult<Vec<ViewState>> {
        views_of(self.source)
    }
    fn view_change_hashes(&self, view: &ViewState) -> PristineResult<Vec<Hash>> {
        view_change_hashes_of(self.source, view)
    }
    fn session_lineage(&self, session_id: &str) -> PristineResult<Option<SessionLineage>> {
        let (heads, manifests) = match (
            self.source.txn.open_table(SESSION_HEADS),
            self.source.txn.open_table(SESSION_MANIFESTS),
        ) {
            (Ok(heads), Ok(manifests)) => (heads, manifests),
            (Err(redb::TableError::TableDoesNotExist(_)), _)
            | (_, Err(redb::TableError::TableDoesNotExist(_))) => return Ok(None),
            (Err(error), _) | (_, Err(error)) => return Err(error.into()),
        };
        let head = heads.get(session_id)?.map(|head| *head.value());
        lineage_from(head, |hash| {
            manifests
                .get(hash)?
                .map(|bytes| SessionManifest::from_bytes(bytes.value()).map_err(serialization))
                .transpose()
        })
    }
    fn session_rows(&self) -> PristineResult<SessionRows> {
        let (turns, sessions) = match (
            self.source.txn.open_table(SESSION_TURNS),
            self.source.txn.open_table(SESSIONS),
        ) {
            (Ok(turns), Ok(sessions)) => (turns, sessions),
            (Err(redb::TableError::TableDoesNotExist(_)), _)
            | (_, Err(redb::TableError::TableDoesNotExist(_))) => return Ok(Vec::new()),
            (Err(error), _) | (_, Err(error)) => return Err(error.into()),
        };
        let turns = turns
            .iter()?
            .map(|row| SessionTurn::from_bytes(row?.1.value()).map_err(serialization));
        let sessions = sessions
            .iter()?
            .map(|row| SessionRecord::from_bytes(row?.1.value()).map_err(serialization));
        rows_from(turns, sessions)
    }
    fn signer_key(&self, did: &str) -> PristineResult<Option<String>> {
        self.source.signer_key(did)
    }
    fn all_kg_nodes(&self) -> PristineResult<Vec<KgNode>> {
        self.nodes.values().map(|bytes| Self::node(bytes)).collect()
    }
    fn all_kg_edges(&self) -> PristineResult<Vec<KgEdge>> {
        self.edges.values().map(|bytes| Self::edge(bytes)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kg::iri::{mint_concept, mint_kind_class};
    use crate::kg::ontology::Class;
    use crate::kg::project_id::ProjectId;
    use crate::pristine::Pristine;
    use tempfile::tempdir;

    #[test]
    fn overlay_upsert_kg_node_accepts_kind_extension_and_rejects_unknown_class() {
        let dir = tempdir().unwrap();
        let pristine = Pristine::open(dir.path().join("db")).unwrap();
        let read_txn = pristine.read_txn().unwrap();
        let mut overlay = KgOverlay::new(&read_txn);

        let project = ProjectId::generate();
        let kind_class = mint_kind_class(&project, "adr");
        let node_id = mint_concept(&project, "adr.01ARZ3NDEKTSV4RRFFQ69G5FAV");

        let mut custom = KgNode::new(&node_id, Class::Concept, "ADR 1", "vault");
        custom.types.push(kind_class.clone());
        overlay.upsert_kg_node(&custom).unwrap();

        let stored = overlay.get_kg_node(&node_id).unwrap().unwrap();
        assert_eq!(
            stored.types,
            vec![Class::Concept.iri().to_owned(), kind_class]
        );

        let mut invalid = KgNode::new("concept:invalid", Class::Concept, "Invalid", "vault");
        invalid
            .types
            .push("https://example.com/ns#NotAnAssertedClass".to_owned());
        let err = overlay.upsert_kg_node(&invalid).unwrap_err();
        assert!(
            matches!(
                err,
                PristineError::Serialization { ref message }
                    if message == "node must have canonical or extension asserted classes"
            ),
            "unexpected error: {err:?}"
        );
    }
}
