//! Conservative additive maintenance, separate from normal open and data replay.

use std::path::Path;

use redb::{Database, ReadOnlyDatabase, ReadableDatabase, ReadableTableMetadata};
use serde::Serialize;

use super::*;
use crate::operation::EffectReceiptKind;
use crate::pristine::build_metadata::{self, build_version, CREATED_WITH_KEY, MIGRATED_WITH_KEY};
use crate::pristine::{OperationTxnT, PathClaimTxnT, ReadTxn, PATH_CLAIM_SCHEMA_VERSION};

/// Diagnosis of compatible additive storage, not a claim of repository integrity.
#[derive(Debug, Clone, Serialize)]
pub struct SchemaUpgradeReport {
    pub schema_version: u64,
    pub supported_schema_version: u64,
    pub build_version: String,
    pub created_with: Option<String>,
    pub migrated_with: Option<String>,
    pub tables_to_add: Vec<String>,
    pub tables_added: Vec<String>,
    /// Absent domain-owned tables; these are never initialized speculatively.
    pub deferred_tables: Vec<String>,
    pub blockers: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Copy)]
enum MissingTablePolicy {
    Additive,
    Required,
    DomainOwned,
}

// New registry entries default to domain-owned: adding a table definition must
// not silently authorize filling missing history with an empty table.
fn missing_policy(name: &str) -> MissingTablePolicy {
    match name {
        "pending_untracks"
        | "file_index"
        | "file_index_v2"
        | "view_set_id_index"
        | "change_deps"
        | "rev_change_deps"
        | "change_deps_indexed"
        | "atomic_meta" => MissingTablePolicy::Additive,
        "external" | "internal" | "node_types" | "graph" | "inode_graph" | "views"
        | "view_changes" | "rev_view_changes" | "working_copies" | "operations" | "op_heads"
        | "effect_receipts" | "pristine_meta" | "path_claims" | "tree" | "rev_tree" | "inodes"
        | "rev_inodes" | "directories" | "deps" | "rev_deps" | "states" | "merkle_chain"
        | "conflicts" => MissingTablePolicy::Required,
        _ => MissingTablePolicy::DomainOwned,
    }
}

struct Inspect<'a> {
    txn: &'a ReadTransaction,
    report: SchemaUpgradeReport,
}

impl Inspect<'_> {
    fn missing(&mut self, name: &str) {
        match missing_policy(name) {
            MissingTablePolicy::Additive => self.report.tables_to_add.push(name.into()),
            MissingTablePolicy::Required => self.report.blockers.push(format!(
                "required table '{name}' is missing; use its supported migration/repair or restore authority from backup"
            )),
            MissingTablePolicy::DomainOwned => self.report.deferred_tables.push(name.into()),
        }
    }
}

impl TableVisitor for Inspect<'_> {
    fn table<K: Key + 'static, V: Value + 'static>(
        &mut self,
        definition: TableDefinition<'static, K, V>,
    ) -> PristineResult<()> {
        match self.txn.open_table(definition) {
            Ok(_) => Ok(()),
            Err(TableError::TableDoesNotExist(_)) => {
                self.missing(definition.name());
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }

    fn multimap<K: Key + 'static, V: Key + 'static>(
        &mut self,
        definition: MultimapTableDefinition<'static, K, V>,
    ) -> PristineResult<()> {
        match self.txn.open_multimap_table(definition) {
            Ok(_) => Ok(()),
            Err(TableError::TableDoesNotExist(_)) => {
                self.missing(definition.name());
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}

fn inspect(txn: ReadTransaction) -> PristineResult<SchemaUpgradeReport> {
    check_schema_version(&txn)?;
    super::check_required_capabilities(&txn)?;
    let schema_version = match txn.open_table(ATOMIC_META) {
        Ok(meta) => meta
            .get(SCHEMA_VERSION_KEY)?
            .map(|value| {
                // check_schema_version has already checked the representation.
                u64::from_le_bytes(value.value().try_into().expect("checked schema version"))
            })
            .unwrap_or(BASE_SCHEMA_VERSION),
        Err(TableError::TableDoesNotExist(_)) => BASE_SCHEMA_VERSION,
        Err(error) => return Err(error.into()),
    };
    let mut visitor = Inspect {
        txn: &txn,
        report: SchemaUpgradeReport {
            schema_version,
            supported_schema_version: SCHEMA_VERSION,
            build_version: build_version().into(),
            created_with: build_metadata::read_version(&txn, CREATED_WITH_KEY)?,
            migrated_with: build_metadata::read_version(&txn, MIGRATED_WITH_KEY)?,
            tables_to_add: Vec::new(),
            tables_added: Vec::new(),
            deferred_tables: Vec::new(),
            blockers: Vec::new(),
            warnings: Vec::new(),
        },
    };
    visit_tables(&mut visitor)?;
    let mut report = visitor.report;
    report.tables_to_add.sort();
    report.deferred_tables.sort();
    if report
        .tables_to_add
        .iter()
        .any(|name| name == "pending_untracks")
    {
        report.warnings.push(
            "Missing PENDING_UNTRACKS will be initialized empty. Table absence cannot distinguish a legacy database from prior data loss; lost pending-untrack intent cannot be reconstructed.".into(),
        );
    }
    // A partly lost dependency index is not an additive migration. Even without
    // completion rows, an empty replacement reverse index could hide dependents.
    if report.tables_to_add.iter().any(|name| {
        matches!(
            name.as_str(),
            "change_deps" | "rev_change_deps" | "change_deps_indexed"
        )
    }) {
        let has_rows = match txn.open_table(CHANGE_DEPS_INDEXED) {
            Ok(table) => !table.is_empty()?,
            Err(TableError::TableDoesNotExist(_)) => false,
            Err(error) => return Err(error.into()),
        } || match txn.open_multimap_table(CHANGE_DEPS) {
            Ok(table) => !table.is_empty()?,
            Err(TableError::TableDoesNotExist(_)) => false,
            Err(error) => return Err(error.into()),
        } || match txn.open_multimap_table(REV_CHANGE_DEPS) {
            Ok(table) => !table.is_empty()?,
            Err(TableError::TableDoesNotExist(_)) => false,
            Err(error) => return Err(error.into()),
        };
        if has_rows {
            report.blockers.push(
                "dependency tables are missing but index/completion rows remain; use atomic doctor repair-dependency-index --force rather than certifying an empty index".into(),
            );
        }
    }
    if let Some(metadata) = match txn.open_table(PRISTINE_META) {
        Ok(table) => Some(table),
        Err(TableError::TableDoesNotExist(_)) => None,
        Err(error) => return Err(error.into()),
    } {
        let span_key = format!(
            "{}{}",
            crate::pristine::REQUIRED_CAPABILITY_PREFIX,
            crate::pristine::SPAN_RANGE_CAPABILITY.id()
        );
        if metadata.get(span_key.as_str())?.is_some() {
            for name in &report.deferred_tables {
                if name.starts_with("span_patch_") {
                    report.blockers.push(format!(
                        "span capability requires missing table '{name}'; restore span authority before upgrading"
                    ));
                }
            }
        }
    }
    // Do not interpret absent authority as an empty journal or completed migration.
    if !report.blockers.is_empty() {
        return Ok(report);
    }
    let read = ReadTxn::new(txn);
    if read.path_claim_schema_version()? != Some(PATH_CLAIM_SCHEMA_VERSION) {
        report.blockers.push(
            "PATH_CLAIMS migration is incomplete; complete the supported repository migration before upgrading additive storage".into(),
        );
    }
    for (scope, heads) in read.list_operation_heads()? {
        if heads.as_slice().len() > 1 {
            report.blockers.push(format!(
                "operation scope {scope} is divergent; inspect with atomic op log before maintenance"
            ));
        }
        for head in heads.as_slice() {
            if read.get_operation(*head)?.is_none() {
                report
                    .blockers
                    .push(format!("operation head {head} has no stored operation"));
                continue;
            }
            let verified = read.get_effect_receipts(*head)?.iter().any(|receipt| {
                receipt.payload().kind == EffectReceiptKind::Verified
                    && receipt.payload().effect_ordinal.is_none()
            });
            if !verified {
                report.blockers.push(format!(
                    "operation {head} is incomplete; complete operation recovery before maintenance"
                ));
            }
        }
    }
    // Empty dependency metadata must not be advertised as a completed backfill.
    if report
        .tables_to_add
        .iter()
        .any(|name| name.contains("change_deps"))
    {
        report.warnings.push(
            "Dependency storage will be initialized without a completion marker; run atomic doctor repair-dependency-index if a backfill is needed.".into(),
        );
    }
    Ok(report)
}

/// Diagnose using redb's actual read-only open: no recovery, table initialization,
/// metadata stamping, or legacy file-format upgrade is performed.
pub fn inspect_schema_upgrade(path: &Path) -> PristineResult<SchemaUpgradeReport> {
    let db = ReadOnlyDatabase::open(path)?;
    inspect(db.begin_read()?)
}

struct Initialize<'a> {
    txn: &'a WriteTransaction,
    names: &'a [String],
}

impl TableVisitor for Initialize<'_> {
    fn table<K: Key + 'static, V: Value + 'static>(
        &mut self,
        definition: TableDefinition<'static, K, V>,
    ) -> PristineResult<()> {
        if self.names.iter().any(|name| name == definition.name()) {
            self.txn.open_table(definition)?;
        }
        Ok(())
    }

    fn multimap<K: Key + 'static, V: Key + 'static>(
        &mut self,
        definition: MultimapTableDefinition<'static, K, V>,
    ) -> PristineResult<()> {
        if self.names.iter().any(|name| name == definition.name()) {
            self.txn.open_multimap_table(definition)?;
        }
        Ok(())
    }
}

fn require_safe(report: &SchemaUpgradeReport) -> PristineResult<()> {
    if !report.blockers.is_empty() {
        return Err(PristineError::Inconsistent {
            message: format!("schema upgrade refused: {}", report.blockers.join("; ")),
        });
    }
    Ok(())
}

/// Add only missing allowlisted storage in one immediately durable transaction.
///
/// Repository callers must hold their common maintenance lock for this entire
/// call. Diagnosis precedes writable open and is repeated after redb has acquired
/// exclusive access. Existing-only open never creates a missing database or
/// upgrades a legacy redb engine format. No data migration or capability is implied.
pub fn upgrade_schema(path: &Path) -> PristineResult<SchemaUpgradeReport> {
    let preflight = inspect_schema_upgrade(path)?;
    require_safe(&preflight)?;
    if preflight.tables_to_add.is_empty() {
        return Ok(preflight);
    }
    let db = Database::open(path)?;
    let mut report = inspect(db.begin_read()?)?;
    require_safe(&report)?;
    if report.tables_to_add.is_empty() {
        return Ok(report);
    }
    let mut txn = db.begin_write()?;
    txn.set_durability(redb::Durability::Immediate)
        .map_err(|error| PristineError::Inconsistent {
            message: format!("cannot set schema-upgrade durability: {error}"),
        })?;
    visit_tables(&mut Initialize {
        txn: &txn,
        names: &report.tables_to_add,
    })?;
    stamp_schema_version(&txn)?;
    build_metadata::record_migration(&txn)?;
    txn.commit()?;
    report.tables_added = std::mem::take(&mut report.tables_to_add);
    report.migrated_with = Some(build_version().into());
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operation::{
        ActorRef, Operation, OperationPayload, OperationScope, RepoStateDelta, RepoStateRef,
    };
    use crate::pristine::{MutTxnT, OperationMutTxnT, Pristine, ViewTxnT};

    fn fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("atomic.redb");
        drop(Pristine::open(&path).unwrap());
        (dir, path)
    }

    fn without_pending(path: &Path) {
        let db = Database::open(path).unwrap();
        let txn = db.begin_write().unwrap();
        assert!(txn.delete_table(PENDING_UNTRACKS).unwrap());
        txn.commit().unwrap();
    }

    #[test]
    fn dry_run_is_byte_stable_and_apply_adds_storage_without_changing_schema() {
        let (_dir, path) = fixture();
        without_pending(&path);
        let before = std::fs::read(&path).unwrap();
        let report = inspect_schema_upgrade(&path).unwrap();
        assert!(report.blockers.is_empty(), "{:?}", report.blockers);
        assert!(report
            .tables_to_add
            .iter()
            .any(|name| name == "pending_untracks"));
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("prior data loss")));
        assert_eq!(before, std::fs::read(&path).unwrap());

        let applied = upgrade_schema(&path).unwrap();
        assert!(applied
            .tables_added
            .iter()
            .any(|name| name == "pending_untracks"));
        assert_eq!(applied.schema_version, BASE_SCHEMA_VERSION);
        let db = ReadOnlyDatabase::open(&path).unwrap();
        let read = db.begin_read().unwrap();
        assert!(read
            .open_table(PENDING_UNTRACKS)
            .unwrap()
            .is_empty()
            .unwrap());
        assert_eq!(
            build_metadata::read_version(&read, MIGRATED_WITH_KEY)
                .unwrap()
                .as_deref(),
            Some(build_version())
        );
        drop(read);
        drop(db);
        let upgraded_bytes = std::fs::read(&path).unwrap();
        let repeat = upgrade_schema(&path).unwrap();
        assert!(repeat.tables_added.is_empty());
        assert!(repeat.tables_to_add.is_empty());
        assert_eq!(upgraded_bytes, std::fs::read(&path).unwrap());
    }

    #[test]
    fn preserves_markers_and_unrelated_rows_when_adding_another_table() {
        let (_dir, path) = fixture();
        {
            let pristine = Pristine::open(&path).unwrap();
            let mut txn = pristine.write_txn().unwrap();
            txn.put_pending_untracks(42, &["keep.txt".into()]).unwrap();
            txn.commit().unwrap();
        }
        {
            let db = Database::open(&path).unwrap();
            let txn = db.begin_write().unwrap();
            txn.delete_table(FILE_INDEX).unwrap();
            txn.open_table(ATOMIC_META)
                .unwrap()
                .insert("sentinel", b"preserve".as_slice())
                .unwrap();
            txn.commit().unwrap();
        }
        let report = upgrade_schema(&path).unwrap();
        assert!(report.tables_added.iter().any(|name| name == "file_index"));
        let pristine = Pristine::open_readonly(&path).unwrap();
        assert_eq!(
            pristine.read_txn().unwrap().pending_untracks(42).unwrap(),
            vec!["keep.txt"]
        );
        drop(pristine);
        let db = ReadOnlyDatabase::open(&path).unwrap();
        assert_eq!(
            db.begin_read()
                .unwrap()
                .open_table(ATOMIC_META)
                .unwrap()
                .get("sentinel")
                .unwrap()
                .unwrap()
                .value(),
            b"preserve"
        );
    }

    #[test]
    fn refuses_missing_authority_before_writable_open() {
        let (_dir, path) = fixture();
        without_pending(&path);
        {
            let db = Database::open(&path).unwrap();
            let txn = db.begin_write().unwrap();
            txn.delete_multimap_table(GRAPH).unwrap();
            txn.commit().unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        let report = inspect_schema_upgrade(&path).unwrap();
        assert!(report
            .blockers
            .iter()
            .any(|reason| reason.contains("'graph'")));
        assert!(upgrade_schema(&path).is_err());
        assert_eq!(bytes, std::fs::read(&path).unwrap());
    }

    #[test]
    fn rejects_newer_schema_unknown_capability_and_type_mismatch_without_writing() {
        for case in 0..3 {
            let (_dir, path) = fixture();
            without_pending(&path);
            {
                let db = Database::open(&path).unwrap();
                let txn = db.begin_write().unwrap();
                match case {
                    0 => {
                        txn.open_table(ATOMIC_META)
                            .unwrap()
                            .insert(
                                SCHEMA_VERSION_KEY,
                                (SCHEMA_VERSION + 1).to_le_bytes().as_slice(),
                            )
                            .unwrap();
                    }
                    1 => {
                        txn.open_table(PRISTINE_META)
                            .unwrap()
                            .insert("required-capability/future", 1)
                            .unwrap();
                    }
                    _ => {
                        txn.open_table(TableDefinition::<u64, u64>::new("pending_untracks"))
                            .unwrap();
                    }
                }
                txn.commit().unwrap();
            }
            let bytes = std::fs::read(&path).unwrap();
            assert!(inspect_schema_upgrade(&path).is_err());
            assert!(upgrade_schema(&path).is_err());
            assert_eq!(bytes, std::fs::read(&path).unwrap());
        }
    }

    #[test]
    fn rejects_incomplete_or_divergent_operation_scopes() {
        for divergent in [false, true] {
            let (_dir, path) = fixture();
            {
                let pristine = Pristine::open(&path).unwrap();
                let mut txn = pristine.write_txn().unwrap();
                let mut heads = Vec::new();
                for timestamp_ms in 0..if divergent { 2 } else { 1 } {
                    let operation = Operation::new(OperationPayload {
                        parents: vec![],
                        kind: crate::operation::OperationKind::Anchor,
                        relation: None,
                        actor: ActorRef::System {
                            name: "schema-test".into(),
                        },
                        timestamp_ms,
                        working_copy: None,
                        before: RepoStateRef::EMPTY,
                        delta: RepoStateDelta {
                            after: RepoStateRef::EMPTY,
                            metadata: vec![],
                            effects: vec![],
                        },
                        git_observed: vec![],
                        evidence: vec![],
                        lossy: vec![],
                    })
                    .unwrap();
                    txn.put_operation(&operation).unwrap();
                    heads.push(operation.id());
                }
                txn.compare_and_set_operation_heads(OperationScope::Repository, &[], &heads)
                    .unwrap();
                txn.commit().unwrap();
            }
            without_pending(&path);
            let bytes = std::fs::read(&path).unwrap();
            let report = inspect_schema_upgrade(&path).unwrap();
            assert!(report
                .blockers
                .iter()
                .any(|reason| reason.contains(if divergent { "divergent" } else { "incomplete" })));
            assert!(upgrade_schema(&path).is_err());
            assert_eq!(bytes, std::fs::read(&path).unwrap());
        }
    }

    #[test]
    fn does_not_certify_missing_dependency_index_or_incomplete_claim_migration() {
        for dependency in [false, true] {
            let (_dir, path) = fixture();
            without_pending(&path);
            {
                let db = Database::open(&path).unwrap();
                let txn = db.begin_write().unwrap();
                if dependency {
                    txn.delete_multimap_table(CHANGE_DEPS).unwrap();
                    txn.open_table(CHANGE_DEPS_INDEXED)
                        .unwrap()
                        .insert(1, 1)
                        .unwrap();
                } else {
                    txn.open_table(PRISTINE_META)
                        .unwrap()
                        .remove(crate::pristine::PATH_CLAIM_SCHEMA_KEY)
                        .unwrap();
                }
                txn.commit().unwrap();
            }
            let report = inspect_schema_upgrade(&path).unwrap();
            assert!(!report.blockers.is_empty());
            assert!(upgrade_schema(&path).is_err());
        }
    }

    #[test]
    fn preserves_projected_schema_and_refuses_missing_span_authority() {
        let (_dir, path) = fixture();
        {
            let pristine = Pristine::open(&path).unwrap();
            pristine
                .require_repository_capability(crate::pristine::SPAN_PROJECTED_SEMANTICS_CAPABILITY)
                .unwrap();
        }
        without_pending(&path);
        let report = upgrade_schema(&path).unwrap();
        assert_eq!(report.schema_version, PROJECTED_SEMANTICS_SCHEMA_VERSION);
        assert_eq!(
            inspect_schema_upgrade(&path).unwrap().schema_version,
            PROJECTED_SEMANTICS_SCHEMA_VERSION
        );
        {
            let pristine = Pristine::open(&path).unwrap();
            pristine
                .require_repository_capability(crate::pristine::SPAN_RANGE_CAPABILITY)
                .unwrap();
        }
        assert!(inspect_schema_upgrade(&path)
            .unwrap()
            .blockers
            .iter()
            .any(|reason| reason.contains("span capability")));
        assert!(upgrade_schema(&path).is_err());
    }
}
