use super::*;
use crate::apply::CrossViewInsertOptions;
use atomic_core::pristine::{CapabilityMutTxnT, MutTxnT, SPAN_RANGE_CAPABILITY};

/// A change recorded by the released atomic 0.19.1: it adds `a.txt` holding
/// `LEGACY_CONTENT`, depends on nothing, and is stored in ATOM file-header
/// version 1, as every change recorded before 0.20 is.
const LEGACY_FILE_ADD_HEX: &str = include_str!(
    "../../../../atomic-core/src/change/format_v3/fixtures/atomic_0_19_1_file_add.hex"
);
const LEGACY_CONTENT: &[u8] = b"alpha\nbeta\ngamma\n";
const EDITED_CONTENT: &[u8] = b"alpha\nbeta\ngamma\nspan line\n";

fn legacy_file_add() -> (Hash, Vec<u8>) {
    let hex: String = LEGACY_FILE_ADD_HEX
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let bytes: Vec<u8> = (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect();
    let (change, hash) = Change::deserialize(&mut std::io::Cursor::new(&bytes)).unwrap();
    assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 1);
    assert_ne!(
        change.hash().unwrap(),
        hash,
        "the current writer gives a version 1 change a different hash"
    );
    (hash, bytes)
}

fn record_all(repo: &TestRepository, message: &str) -> Hash {
    *repo
        .record(
            ChangeHeader::new(message),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true)
                .sync_vault(false)
                .enrich_kg(false),
        )
        .unwrap()
        .hash()
}

fn enable_spans(repo: &TestRepository) {
    let mut txn = repo.pristine().write_txn().unwrap();
    txn.put_required_capability(SPAN_RANGE_CAPABILITY).unwrap();
    txn.commit().unwrap();
}

/// A repository whose only history is the 0.19.1 change, checked out.
fn repo_with_legacy_history() -> (tempfile::TempDir, TestRepository, Hash) {
    let (legacy, bytes) = legacy_file_add();
    let (temp, repo) = create_temp_repo();
    repo.import_change_bytes(&legacy, &bytes).unwrap();
    repo.insert_change_rec(&legacy, InsertOptions::default())
        .unwrap();
    std::fs::write(temp.path().join("a.txt"), LEGACY_CONTENT).unwrap();
    assert_eq!(content(&repo, "dev"), LEGACY_CONTENT);
    (temp, repo, legacy)
}

fn content(repo: &TestRepository, view: &str) -> Vec<u8> {
    repo.get_file_contents_on_view(&["a.txt".to_string()], view)
        .unwrap()
        .remove(0)
        .expect("a.txt is present on the view")
}

/// The sender turns spans on and edits the file the 0.19.1 change added;
/// returns the span change, which depends on the 0.19.1 change.
fn record_span_edit(temp: &tempfile::TempDir, repo: &TestRepository, legacy: &Hash) -> Hash {
    enable_spans(repo);
    std::fs::write(temp.path().join("a.txt"), EDITED_CONTENT).unwrap();
    let span_edit = record_all(repo, "span edit");
    let change = repo.load_change(&span_edit).unwrap();
    assert!(
        change.hashed.span.is_some(),
        "the edit must be a span change"
    );
    assert!(
        change.dependencies().contains(legacy),
        "the span change must depend on the 0.19.1 change"
    );
    span_edit
}

fn span_edit_bytes(repo: &TestRepository, hash: &Hash) -> Vec<u8> {
    std::fs::read(repo.change_store().change_path(hash)).unwrap()
}

/// Pulling: another clone of the same history receives the span change. Its
/// dependency was recorded before 0.20, so its identity is the hash of its
/// original bytes, not of a re-encoding by the current writer.
#[test]
fn span_change_on_pre_0_20_history_inserts_into_another_clone() {
    let (sender_dir, sender, legacy) = repo_with_legacy_history();
    let span_edit = record_span_edit(&sender_dir, &sender, &legacy);
    let bytes = span_edit_bytes(&sender, &span_edit);

    for recursive in [false, true] {
        let (_receiver_dir, receiver, _) = repo_with_legacy_history();
        receiver.import_change_bytes(&span_edit, &bytes).unwrap();
        if recursive {
            receiver
                .insert_change_rec(&span_edit, InsertOptions::default())
                .unwrap();
        } else {
            receiver
                .insert_change(&span_edit, InsertOptions::default())
                .unwrap();
        }
        assert_eq!(content(&receiver, "dev"), EDITED_CONTENT);
    }
}

/// Cloning: a fresh repository receives the whole history at once.
#[test]
fn span_change_and_its_pre_0_20_dependency_insert_into_an_empty_repository() {
    let (sender_dir, sender, legacy) = repo_with_legacy_history();
    let span_edit = record_span_edit(&sender_dir, &sender, &legacy);
    let (_, legacy_bytes) = legacy_file_add();

    let (_receiver_dir, receiver) = create_temp_repo();
    receiver
        .import_change_bytes(&legacy, &legacy_bytes)
        .unwrap();
    receiver
        .import_change_bytes(&span_edit, &span_edit_bytes(&sender, &span_edit))
        .unwrap();
    receiver
        .insert_change_rec(&span_edit, InsertOptions::default())
        .unwrap();
    assert_eq!(content(&receiver, "dev"), EDITED_CONTENT);
}

/// No remote involved: the span edit is recorded on one view and promoted to
/// another view of the same repository.
#[test]
fn span_change_on_pre_0_20_history_inserts_from_another_view() {
    let (temp, mut repo, legacy) = repo_with_legacy_history();
    repo.create_view_from("feature", "dev").unwrap();
    repo.switch_view("feature").unwrap();
    record_span_edit(&temp, &repo, &legacy);
    assert_eq!(content(&repo, "dev"), LEGACY_CONTENT);

    repo.switch_view("dev").unwrap();
    repo.insert_from_view(CrossViewInsertOptions::new("feature", "dev"))
        .unwrap();
    assert_eq!(content(&repo, "dev"), EDITED_CONTENT);
}

fn preview_disk_state(
    root: &std::path::Path,
) -> std::collections::BTreeMap<PathBuf, Option<Vec<u8>>> {
    walkdir::WalkDir::new(root)
        .into_iter()
        .map(|entry| {
            let entry = entry.unwrap();
            let path = entry.path().strip_prefix(root).unwrap().to_path_buf();
            let bytes = entry
                .file_type()
                .is_file()
                .then(|| std::fs::read(entry.path()).unwrap());
            (path, bytes)
        })
        .collect()
}

#[test]
fn readonly_span_view_preview_and_noop_preserve_repository_bytes() {
    let (temp, mut repo, legacy) = repo_with_legacy_history();
    repo.create_view_from("feature", "dev").unwrap();
    repo.switch_view("feature").unwrap();
    let span_edit = record_span_edit(&temp, &repo, &legacy);
    drop(repo);

    let repo = TestRepository::new(Repository::open_readonly(temp.path()).unwrap());
    assert!(repo.pristine().is_read_only());
    let before = preview_disk_state(temp.path());
    let membership = repo.get_view_changes(Some("dev")).unwrap();
    let preview = repo
        .insert_from_view(CrossViewInsertOptions::new("feature", "dev").dry_run(true))
        .expect("a span preview must not require a writable repository");
    assert!(preview.was_dry_run);
    assert_eq!(preview.applied_hashes, vec![span_edit]);
    assert_eq!(repo.get_view_changes(Some("dev")).unwrap(), membership);
    assert_eq!(content(&repo, "dev"), LEGACY_CONTENT);
    assert_eq!(preview_disk_state(temp.path()), before);
    drop(repo);

    // Real insertion still uses its existing writable simulation and publishes
    // only in this disposable fixture. A subsequent preview must be a no-op.
    let repo = TestRepository::new(Repository::open(temp.path()).unwrap());
    repo.insert_from_view(CrossViewInsertOptions::new("feature", "dev"))
        .unwrap();
    assert_eq!(content(&repo, "dev"), EDITED_CONTENT);
    drop(repo);

    let repo = TestRepository::new(Repository::open_readonly(temp.path()).unwrap());
    let before = preview_disk_state(temp.path());
    let preview = repo
        .insert_from_view(CrossViewInsertOptions::new("feature", "dev").dry_run(true))
        .unwrap();
    assert_eq!(preview.changes_applied, 0);
    assert_eq!(preview_disk_state(temp.path()), before);
}

#[test]
fn readonly_span_preview_simulates_unapplied_changes_and_dependencies() {
    let (sender_dir, sender, legacy) = repo_with_legacy_history();
    let span_edit = record_span_edit(&sender_dir, &sender, &legacy);
    let (receiver_dir, receiver) = create_temp_repo();
    let (_, legacy_bytes) = legacy_file_add();
    receiver
        .import_change_bytes(&legacy, &legacy_bytes)
        .unwrap();
    receiver
        .import_change_bytes(&span_edit, &span_edit_bytes(&sender, &span_edit))
        .unwrap();
    drop(receiver);

    let receiver = TestRepository::new(Repository::open_readonly(receiver_dir.path()).unwrap());
    let before = preview_disk_state(receiver_dir.path());
    let preview = receiver
        .insert_from_view(
            CrossViewInsertOptions::new("", "dev")
                .only_changes(vec![span_edit])
                .dry_run(true),
        )
        .expect("preview must simulate an unapplied span and its legacy dependency");
    assert!(preview.applied_hashes.contains(&span_edit));
    assert!(receiver.get_view_changes(Some("dev")).unwrap().is_empty());
    assert_eq!(preview_disk_state(receiver_dir.path()), before);

    let error = receiver
        .insert_from_view(
            CrossViewInsertOptions::new("", "dev")
                .only_changes(vec![span_edit])
                .with_dependencies(false)
                .dry_run(true),
        )
        .unwrap_err();
    assert!(
        error.to_string().contains("missing applied dependency"),
        "{error}"
    );
    assert_eq!(preview_disk_state(receiver_dir.path()), before);
}

#[test]
fn readonly_span_preview_still_rejects_corrupt_dependencies_without_writes() {
    let (sender_dir, sender, legacy) = repo_with_legacy_history();
    let span_edit = record_span_edit(&sender_dir, &sender, &legacy);
    let (receiver_dir, receiver, _) = repo_with_legacy_history();
    receiver
        .import_change_bytes(&span_edit, &span_edit_bytes(&sender, &span_edit))
        .unwrap();
    let other = create_test_change("not the dependency");
    let mut bytes = Vec::new();
    other.serialize(&mut bytes).unwrap();
    std::fs::write(receiver.change_store().change_path(&legacy), bytes).unwrap();
    drop(receiver);

    let receiver = TestRepository::new(Repository::open_readonly(receiver_dir.path()).unwrap());
    let before = preview_disk_state(receiver_dir.path());
    let error = receiver
        .insert_from_view(
            CrossViewInsertOptions::new("", "dev")
                .only_changes(vec![span_edit])
                .dry_run(true),
        )
        .unwrap_err();
    assert!(
        error.to_string().to_lowercase().contains("hash mismatch"),
        "{error}"
    );
    assert_eq!(preview_disk_state(receiver_dir.path()), before);
}

/// The identity check still holds for the stored bytes: a dependency whose
/// file no longer decodes to its own hash must stop the insert.
#[test]
fn span_insert_still_refuses_a_dependency_stored_under_the_wrong_hash() {
    let (sender_dir, sender, legacy) = repo_with_legacy_history();
    let span_edit = record_span_edit(&sender_dir, &sender, &legacy);
    let bytes = span_edit_bytes(&sender, &span_edit);

    let (receiver_dir, receiver, _) = repo_with_legacy_history();
    receiver.import_change_bytes(&span_edit, &bytes).unwrap();
    // Replace the stored dependency with a different, valid change.
    let other = create_test_change("not the dependency");
    let mut other_bytes = Vec::new();
    other.serialize(&mut other_bytes).unwrap();
    std::fs::write(receiver.change_store().change_path(&legacy), other_bytes).unwrap();
    drop(receiver);
    let receiver = TestRepository::new(Repository::open(receiver_dir.path()).unwrap());

    assert!(receiver
        .insert_change_rec(&span_edit, InsertOptions::default())
        .is_err());
}

/// A span edit of a file from pre-0.20 history may land together with a mode
/// change of that file. The file still has a CRDT trunk, but the projected
/// edit must stay the path's only semantic operation, with the mode recorded
/// on the graph inode. Windows always takes this path: it observes a writable
/// file as 0o666, which differs from the default mode of a file whose history
/// carries no mode attribute.
#[cfg(unix)]
#[test]
fn span_edit_of_pre_0_20_file_records_together_with_a_mode_change() {
    use atomic_core::change::{GraphOp, InodeAttr};
    use std::os::unix::fs::PermissionsExt;

    let (sender_dir, sender, legacy) = repo_with_legacy_history();
    enable_spans(&sender);
    let path = sender_dir.path().join("a.txt");
    std::fs::write(&path, EDITED_CONTENT).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    let span_edit = record_all(&sender, "span edit and mode change");

    let change = sender.load_change(&span_edit).unwrap();
    assert!(
        change.hashed.span.is_some(),
        "the edit must be a span change"
    );
    assert!(change.dependencies().contains(&legacy));
    assert_eq!(
        change
            .file_ops()
            .iter()
            .filter(|ops| ops.path() == "a.txt")
            .count(),
        1,
        "the projected edit is the path's only semantic operation"
    );
    assert!(
        change.hunks().iter().any(|hunk| matches!(
            hunk,
            GraphOp::SetAttr {
                value: InodeAttr::Mode(0o755),
                ..
            }
        )),
        "the mode change is recorded on the graph inode"
    );
    assert_eq!(content(&sender, "dev"), EDITED_CONTENT);

    let (_receiver_dir, receiver, _) = repo_with_legacy_history();
    receiver
        .import_change_bytes(&span_edit, &span_edit_bytes(&sender, &span_edit))
        .unwrap();
    receiver
        .insert_change_rec(&span_edit, InsertOptions::default())
        .unwrap();
    assert_eq!(content(&receiver, "dev"), EDITED_CONTENT);
}
