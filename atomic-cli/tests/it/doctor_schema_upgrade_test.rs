use std::path::Path;
use std::process::{Command, Output};

use atomic_core::change::ChangeHeader;
use atomic_core::pristine::tables::{GRAPH, PENDING_UNTRACKS};
use atomic_repository::{RecordOptions, Repository, TrackingOptions};

fn doctor(root: &Path, dry_run: bool) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_atomic"));
    command
        .current_dir(root)
        .args(["--no-color", "doctor", "upgrade-schema"]);
    if dry_run {
        command.arg("--dry-run");
    }
    command.output().unwrap()
}

fn rendered(output: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

#[test]
fn missing_pending_untracks_dry_run_apply_and_repeat() {
    let temp = tempfile::tempdir().unwrap();
    let repo = Repository::init(temp.path()).unwrap();
    let working_copy = repo.require_working_copy_id().unwrap();
    std::fs::write(temp.path().join("file.txt"), b"before\n").unwrap();
    repo.add(working_copy, "file.txt", TrackingOptions::default())
        .unwrap();
    repo.record(
        working_copy,
        ChangeHeader::new("base"),
        RecordOptions::new()
            .with_all(true)
            .save_to_store(true)
            .apply_after_record(true),
    )
    .unwrap();
    drop(repo);
    let path = temp.path().join(".atomic/atomic.redb");
    {
        let db = redb::Database::open(&path).unwrap();
        let txn = db.begin_write().unwrap();
        txn.delete_table(PENDING_UNTRACKS).unwrap();
        txn.commit().unwrap();
    }
    let bytes = std::fs::read(&path).unwrap();
    let preview = doctor(temp.path(), true);
    assert!(preview.status.success(), "{}", rendered(&preview));
    assert!(rendered(&preview).contains("pending_untracks"));
    assert!(rendered(&preview).contains("prior data loss"));
    assert_eq!(bytes, std::fs::read(&path).unwrap());
    let applied = doctor(temp.path(), false);
    assert!(applied.status.success(), "{}", rendered(&applied));
    assert!(rendered(&applied).contains("Added tables:"));
    let repeated = doctor(temp.path(), false);
    assert!(repeated.status.success(), "{}", rendered(&repeated));
    assert!(rendered(&repeated).contains("already current"));
    assert!(Repository::open_readonly(temp.path()).is_ok());
    std::fs::write(temp.path().join("file.txt"), b"after\n").unwrap();
    let recorded = Command::new(env!("CARGO_BIN_EXE_atomic"))
        .current_dir(temp.path())
        .env("ATOMIC_SERVICE", "local")
        .args([
            "--no-color",
            "record",
            "--all",
            "-m",
            "after schema upgrade",
        ])
        .output()
        .unwrap();
    assert!(recorded.status.success(), "{}", rendered(&recorded));
    assert_eq!(
        std::fs::read(temp.path().join("file.txt")).unwrap(),
        b"after\n"
    );
}

#[test]
fn missing_authority_is_reported_and_refused_without_creating_pending_storage() {
    let temp = tempfile::tempdir().unwrap();
    drop(Repository::init(temp.path()).unwrap());
    let path = temp.path().join(".atomic/atomic.redb");
    {
        let db = redb::Database::open(&path).unwrap();
        let txn = db.begin_write().unwrap();
        txn.delete_table(PENDING_UNTRACKS).unwrap();
        txn.delete_multimap_table(GRAPH).unwrap();
        txn.commit().unwrap();
    }
    let bytes = std::fs::read(&path).unwrap();
    for dry_run in [true, false] {
        let output = doctor(temp.path(), dry_run);
        assert!(!output.status.success());
        assert!(
            rendered(&output).contains("required table 'graph'"),
            "{}",
            rendered(&output)
        );
        assert_eq!(bytes, std::fs::read(&path).unwrap());
    }
}
