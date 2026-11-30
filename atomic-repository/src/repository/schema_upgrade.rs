//! Explicit schema maintenance without ordinary-open migration or recovery.

use std::path::Path;

use atomic_core::pristine::schema::{self, SchemaUpgradeReport};

use super::{database, sandbox, working_copy, Repository};
use crate::RepositoryError;

impl Repository {
    /// Inspect or initialize compatible additive storage in an existing repository.
    ///
    /// Dry runs use only read-only database access. Apply acquires the common
    /// maintenance lock, rechecks the diagnosis, then commits one additive schema
    /// transaction. This never migrates a layout, replays changes, recovers an
    /// operation, or changes working-copy bytes. Linked worktrees share the common
    /// database and maintenance lock; restricted agent sandboxes must not run it.
    pub fn upgrade_repository_schema(
        path: &Path,
        dry_run: bool,
    ) -> Result<SchemaUpgradeReport, RepositoryError> {
        if sandbox::detect_sandbox(path).is_some() {
            return Err(RepositoryError::InvalidOperation {
                message:
                    "schema upgrade must run from a repository working copy, not an agent sandbox"
                        .into(),
            });
        }
        let layout = working_copy::discover_layout(path)?;
        if layout
            .common_dot_dir
            .join(database::LEGACY_PRISTINE_FILE)
            .exists()
        {
            return Err(RepositoryError::InvalidOperation {
                message: "legacy split-database layout requires its supported consolidation migration before upgrade-schema; no files were migrated".into(),
            });
        }
        let database = database::require_current_database(&layout.common_dot_dir)?;
        let diagnose = || -> Result<SchemaUpgradeReport, RepositoryError> {
            let mut report = schema::inspect_schema_upgrade(&database)?;
            if layout
                .common_dot_dir
                .join("deferred-tree-alignment.pending")
                .exists()
            {
                report.blockers.push(
                    "deferred tree alignment is incomplete; finish the pending repository operation before upgrading schema".into(),
                );
            }
            Ok(report)
        };
        let report = diagnose()?;
        if dry_run {
            return Ok(report);
        }
        let require_safe = |report: &SchemaUpgradeReport| {
            if report.blockers.is_empty() {
                Ok(())
            } else {
                Err(RepositoryError::InvalidOperation {
                    message: format!("schema upgrade refused: {}", report.blockers.join("; ")),
                })
            }
        };
        require_safe(&report)?;
        if report.tables_to_add.is_empty() {
            return Ok(report);
        }
        let _maintenance = Self::try_lock_database_maintenance(path)?;
        let report = diagnose()?;
        require_safe(&report)?;
        schema::upgrade_schema(&database).map_err(RepositoryError::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomic_core::pristine::tables::PENDING_UNTRACKS;

    fn legacy_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        let path = repo.dot_dir().join(database::DATABASE_FILE);
        drop(repo);
        let db = redb::Database::open(&path).unwrap();
        let txn = db.begin_write().unwrap();
        txn.delete_table(PENDING_UNTRACKS).unwrap();
        txn.commit().unwrap();
        drop(db);
        (dir, path)
    }

    #[test]
    fn dry_run_does_not_create_lock_or_write_database_and_apply_is_idempotent() {
        let (dir, path) = legacy_fixture();
        let lock = dir.path().join(".atomic/bridge.lock");
        // Init may have created it. Removing our disposable fixture's lock lets
        // this test distinguish read-only diagnosis from acquiring maintenance.
        if lock.exists() {
            std::fs::remove_file(&lock).unwrap();
        }
        let bytes = std::fs::read(&path).unwrap();
        let report = Repository::upgrade_repository_schema(dir.path(), true).unwrap();
        assert!(report.blockers.is_empty(), "{:?}", report.blockers);
        assert!(!lock.exists());
        assert_eq!(bytes, std::fs::read(&path).unwrap());
        let result = Repository::upgrade_repository_schema(dir.path(), false).unwrap();
        assert!(result
            .tables_added
            .iter()
            .any(|name| name == "pending_untracks"));
        assert!(Repository::upgrade_repository_schema(dir.path(), false)
            .unwrap()
            .tables_added
            .is_empty());
    }

    #[test]
    fn refuses_contended_maintenance_lock_without_mutating_database() {
        use fs2::FileExt;
        let (dir, path) = legacy_fixture();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.path().join(".atomic/bridge.lock"))
            .unwrap();
        file.try_lock_exclusive().unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let error = Repository::upgrade_repository_schema(dir.path(), false).unwrap_err();
        assert!(error.is_lock_contended(), "{error}");
        assert_eq!(bytes, std::fs::read(&path).unwrap());
        assert!(Repository::upgrade_repository_schema(dir.path(), true)
            .unwrap()
            .tables_to_add
            .iter()
            .any(|name| name == "pending_untracks"));
    }

    #[test]
    fn refuses_pending_alignment_and_legacy_layout_without_implicit_recovery() {
        for legacy_layout in [false, true] {
            let (dir, path) = legacy_fixture();
            let marker = dir.path().join(if legacy_layout {
                ".atomic/pristine.redb"
            } else {
                ".atomic/deferred-tree-alignment.pending"
            });
            std::fs::write(&marker, b"do not alter").unwrap();
            let bytes = std::fs::read(&path).unwrap();
            if legacy_layout {
                assert!(Repository::upgrade_repository_schema(dir.path(), true).is_err());
            } else {
                assert!(!Repository::upgrade_repository_schema(dir.path(), true)
                    .unwrap()
                    .blockers
                    .is_empty());
            }
            assert!(Repository::upgrade_repository_schema(dir.path(), false).is_err());
            assert_eq!(std::fs::read(&marker).unwrap(), b"do not alter");
            assert_eq!(bytes, std::fs::read(&path).unwrap());
        }
    }

    #[test]
    fn repository_pointer_upgrades_common_storage_without_local_registration_writes() {
        let (dir, _path) = legacy_fixture();
        let linked = tempfile::tempdir().unwrap();
        let local_dot = linked.path().join(".atomic");
        std::fs::create_dir(&local_dot).unwrap();
        let common = dir.path().join(".atomic").canonicalize().unwrap();
        std::fs::write(local_dot.join("repository"), common.to_str().unwrap()).unwrap();
        let nested = linked.path().join("nested");
        std::fs::create_dir(&nested).unwrap();
        let preview = Repository::upgrade_repository_schema(&nested, true).unwrap();
        assert!(preview
            .tables_to_add
            .iter()
            .any(|name| name == "pending_untracks"));
        let applied = Repository::upgrade_repository_schema(&nested, false).unwrap();
        assert!(applied
            .tables_added
            .iter()
            .any(|name| name == "pending_untracks"));
        assert_eq!(std::fs::read_dir(local_dot).unwrap().count(), 1);
        assert!(Repository::upgrade_repository_schema(dir.path(), true)
            .unwrap()
            .tables_to_add
            .is_empty());
    }
}
