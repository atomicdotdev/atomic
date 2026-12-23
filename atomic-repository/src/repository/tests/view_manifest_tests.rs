//! Export-time behavior of `view_manifest`: how much of the store it reads,
//! and what it refuses to export.

use super::*;

fn record_options() -> RecordOptions {
    RecordOptions::new()
        .with_all(true)
        .save_to_store(true)
        .apply_after_record(true)
}

/// Record successive versions of one tracked file and return the change
/// hashes in record order. Every record depends on the one before it, so the
/// history is a line and the last change reaches all the others.
fn record_linear_history(
    repo: &TestRepository,
    directory: &tempfile::TempDir,
    records: usize,
) -> Vec<Hash> {
    let path = directory.path().join("chain.txt");
    std::fs::write(&path, b"line 0\n").unwrap();
    repo.add("chain.txt", TrackingOptions::default()).unwrap();
    (0..records)
        .map(|record| {
            std::fs::write(&path, format!("line {record}\n")).unwrap();
            *repo
                .record(
                    ChangeHeader::new(format!("edit {record}")),
                    record_options(),
                )
                .unwrap()
                .hash()
        })
        .collect()
}

#[test]
fn view_manifest_loads_each_reachable_change_once() {
    let (directory, repo) = create_temp_repo();
    let recorded = record_linear_history(&repo, &directory, 12);
    let view = repo.current_view().to_string();

    // The fixture is only meaningful as a line: if a record stopped depending
    // on the one before it there would be no shared history to re-read, and
    // the assertion below would pass for the wrong reason.
    for pair in recorded.windows(2) {
        assert!(
            repo.load_change(&pair[1])
                .unwrap()
                .dependencies()
                .contains(&pair[0]),
            "each edit must depend on the one before it"
        );
    }

    let txn = repo.pristine.read_txn().unwrap();
    let state = txn.get_view(&view).unwrap().unwrap();
    let reachable = effective_projection_closure(&txn, &state).unwrap().len();
    drop(txn);
    assert!(
        reachable >= recorded.len(),
        "every recorded change is in the view's closure"
    );

    repo.change_store().reset_loads();
    repo.view_manifest(&view).unwrap();
    let loads = repo.change_store().loads();
    assert_eq!(
        loads, reachable as u64,
        "export read the store {loads} times for {reachable} reachable changes"
    );
}

/// Record a baseline, then take a private snapshot on top of it.
fn private_snapshot(repo: &mut TestRepository, directory: &tempfile::TempDir) -> Hash {
    let working_copy = repo.working_copy();
    let path = directory.path().join("snapshotted.txt");
    std::fs::write(&path, b"baseline\n").unwrap();
    repo.add("snapshotted.txt", TrackingOptions::default())
        .unwrap();
    repo.record(ChangeHeader::new("baseline"), record_options())
        .unwrap();
    std::fs::write(&path, b"private\n").unwrap();
    *repo
        .snapshot(working_copy, ChangeHeader::new("private"), record_options())
        .unwrap()
        .hash()
}

fn assert_refuses_snapshot(result: Result<(), RepositoryError>) {
    assert!(
        matches!(
            result,
            Err(RepositoryError::InvalidOperation { ref message })
                if message.contains("is a private snapshot and cannot be exchanged")
        ),
        "unexpected result: {result:?}"
    );
}

#[test]
fn view_manifest_refuses_a_snapshot_reachable_from_the_view() {
    let (directory, mut repo) = create_temp_repo();
    let snapshot = private_snapshot(&mut repo, &directory);

    // Reference the snapshot from an exportable draft through the real
    // view-log bookkeeping, past the check that `insert` applies. Export has
    // to refuse it on its own.
    repo.create_draft_view("leaky", "dev").unwrap();
    let mut txn = repo.pristine.write_txn().unwrap();
    let mut leaky = txn.open_or_create_view("leaky").unwrap();
    let change_id = txn.get_internal(&snapshot).unwrap().unwrap();
    txn.put_change(&mut leaky, change_id, &snapshot).unwrap();
    txn.update_view(&leaky).unwrap();
    txn.commit().unwrap();

    assert_refuses_snapshot(repo.view_manifest("leaky").map(|_| ()));
}

#[test]
fn exchange_check_follows_dependencies_and_remembers_what_it_read() {
    let (directory, mut repo) = create_temp_repo();
    let snapshot = private_snapshot(&mut repo, &directory);

    // An ordinary change whose only dependency is the snapshot.
    let mut dependent = create_test_change("depends on a snapshot");
    dependent.hashed.dependencies.push(snapshot);
    let dependent_hash = repo.save_change(&dependent).unwrap();

    let mut checked = HashSet::new();
    assert_refuses_snapshot(repo.ensure_exchangeable_change(&dependent_hash, &mut checked));
    assert_eq!(checked, HashSet::from([dependent_hash, snapshot]));
}
