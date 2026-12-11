//! Forward legacy edits use verified original ranges, never old numeric CRDT
//! identities. All corruption and capability experiments are disposable.
use atomic_core::change::span_patch::SpanOp;
use atomic_core::change::{Change, ChangeHeader};
use atomic_core::pristine::{CapabilityMutTxnT, CapabilityTxnT, MutTxnT, SPAN_RANGE_CAPABILITY};
use atomic_repository::{RecordOptions, Repository};

fn record(repo: &Repository) -> atomic_core::Hash {
    *repo
        .record(
            repo.require_working_copy_id().unwrap(),
            ChangeHeader::new("fixture"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true),
        )
        .unwrap()
        .hash()
}

fn fixture(initial: &[u8]) -> (tempfile::TempDir, Repository, atomic_core::Hash) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    std::fs::write(dir.path().join("f"), initial).unwrap();
    repo.add(
        repo.require_working_copy_id().unwrap(),
        "f",
        Default::default(),
    )
    .unwrap();
    let root = record(&repo);
    assert!(repo.load_change(&root).unwrap().hashed.span.is_none());
    let mut txn = repo.pristine().write_txn().unwrap();
    txn.put_required_capability(SPAN_RANGE_CAPABILITY).unwrap();
    txn.commit().unwrap();
    (dir, repo, root)
}

/// Match clone's receive-all-before-replay ordering, without inheriting any
/// author-side CRDT caches. One legacy file has a span edit; the other does not.
fn received_legacy_history() -> (
    tempfile::TempDir,
    Repository,
    Vec<(atomic_core::Hash, Vec<u8>)>,
) {
    use atomic_core::pristine::CrdtTxnT;

    let source_dir = tempfile::tempdir().unwrap();
    let source = Repository::init(source_dir.path()).unwrap();
    for name in ["f", "untouched"] {
        std::fs::write(source_dir.path().join(name), b"before\n").unwrap();
        source
            .add(
                source.require_working_copy_id().unwrap(),
                name,
                Default::default(),
            )
            .unwrap();
    }
    let root = record(&source);
    let mut txn = source.pristine().write_txn().unwrap();
    txn.put_required_capability(SPAN_RANGE_CAPABILITY).unwrap();
    txn.commit().unwrap();
    std::fs::write(source_dir.path().join("f"), b"published\n").unwrap();
    let head = record(&source);
    let objects: Vec<_> = [root, head]
        .into_iter()
        .map(|hash| {
            let bytes = std::fs::read(source.change_store().change_path(&hash)).unwrap();
            (hash, bytes)
        })
        .collect();

    let receiver_dir = tempfile::tempdir().unwrap();
    let receiver = Repository::init(receiver_dir.path()).unwrap();
    for (hash, bytes) in &objects {
        receiver.import_change_bytes(hash, bytes).unwrap();
    }
    receiver
        .insert_change_rec(&head, Default::default())
        .unwrap();
    receiver
        .materialize(receiver.require_working_copy_id().unwrap())
        .unwrap();
    drop(receiver);
    let receiver = Repository::open(receiver_dir.path()).unwrap();
    let txn = receiver.pristine().read_txn().unwrap();
    for name in ["f", "untouched"] {
        let (inode, _) = receiver.get_inode_and_position(name).unwrap().unwrap();
        assert!(txn.get_crdt_inode_trunk(inode.get()).unwrap().is_none());
    }
    drop(txn);
    (receiver_dir, receiver, objects)
}

#[test]
fn received_legacy_files_accept_repeated_projected_records_without_crdt_caches() {
    use atomic_core::pristine::CrdtTxnT;

    let (dir, mut receiver, mut objects) = received_legacy_history();
    for (name, content) in [
        ("f", b"receiver edit\n".as_slice()),
        ("untouched", b"first receiver edit\n".as_slice()),
        ("f", b"second receiver edit\n".as_slice()),
        ("untouched", b"second untouched edit\n".as_slice()),
    ] {
        std::fs::write(dir.path().join(name), content).unwrap();
        let hash = record(&receiver);
        let change = receiver.load_change(&hash).unwrap();
        assert!(change.hashed.span.is_some());
        assert!(change.file_ops().iter().any(|ops| matches!(
            ops.trunk_op(),
            Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { .. })
        )));
        {
            let txn = receiver.pristine().read_txn().unwrap();
            for name in ["f", "untouched"] {
                let (inode, _) = receiver.get_inode_and_position(name).unwrap().unwrap();
                assert!(txn.get_crdt_inode_trunk(inode.get()).unwrap().is_none());
            }
        }
        objects.push((
            hash,
            std::fs::read(receiver.change_store().change_path(&hash)).unwrap(),
        ));
        receiver
            .materialize(receiver.require_working_copy_id().unwrap())
            .unwrap();
        assert_eq!(std::fs::read(dir.path().join(name)).unwrap(), content);
        drop(receiver);
        receiver = Repository::open(dir.path()).unwrap();
        assert_eq!(receiver.get_file_content(name).unwrap().unwrap(), content);
    }

    // Replay every original and new immutable object into another cache-free
    // receiver, proving that successful local records did not rely on a repair.
    let replay_dir = tempfile::tempdir().unwrap();
    let replay = Repository::init(replay_dir.path()).unwrap();
    for (hash, bytes) in &objects {
        assert_eq!(
            std::fs::read(receiver.change_store().change_path(hash)).unwrap(),
            *bytes
        );
        replay.import_change_bytes(hash, bytes).unwrap();
    }
    // Clone the selected view, not just the last file's dependency closure:
    // independent edits to the other file need not be that record's prerequisites.
    for (hash, _) in &objects {
        replay.insert_change_rec(hash, Default::default()).unwrap();
    }
    assert_eq!(
        replay.get_file_content("f").unwrap().unwrap(),
        b"second receiver edit\n"
    );
    assert_eq!(
        replay.get_file_content("untouched").unwrap().unwrap(),
        b"second untouched edit\n"
    );
}

fn replay_received_candidate(
    source: &Repository,
    originals: &[(atomic_core::Hash, Vec<u8>)],
    candidate: atomic_core::Hash,
) -> (tempfile::TempDir, Repository) {
    let dir = tempfile::tempdir().unwrap();
    let replay = Repository::init(dir.path()).unwrap();
    for (hash, bytes) in originals {
        assert_eq!(
            std::fs::read(source.change_store().change_path(hash)).unwrap(),
            *bytes
        );
        replay.import_change_bytes(hash, bytes).unwrap();
    }
    let bytes = std::fs::read(source.change_store().change_path(&candidate)).unwrap();
    replay.import_change_bytes(&candidate, &bytes).unwrap();
    // Only the candidate's actual prerequisites may supply its namespace/content.
    replay
        .insert_change_rec(&candidate, Default::default())
        .unwrap();
    replay
        .materialize(replay.require_working_copy_id().unwrap())
        .unwrap();
    drop(replay);
    let replay = Repository::open(dir.path()).unwrap();
    (dir, replay)
}

#[test]
fn received_legacy_file_deletions_replay_without_crdt_caches() {
    for name in ["f", "untouched"] {
        let (dir, receiver, originals) = received_legacy_history();
        std::fs::remove_file(dir.path().join(name)).unwrap();
        let hash = record(&receiver);
        assert!(receiver.get_file_content(name).unwrap().is_none());
        let (replay_dir, replay) = replay_received_candidate(&receiver, &originals, hash);
        assert!(replay.get_file_content(name).unwrap().is_none());
        assert!(!replay_dir.path().join(name).exists());
    }
}

#[test]
fn received_legacy_file_renames_replay_without_crdt_caches() {
    use atomic_core::change::GraphOp;
    use atomic_core::pristine::CrdtTxnT;

    for name in ["f", "untouched"] {
        let (dir, mut receiver, originals) = received_legacy_history();
        let identity = receiver.get_inode_and_position(name).unwrap().unwrap();
        let content = std::fs::read(dir.path().join(name)).unwrap();
        let renamed = format!("renamed-{name}");
        std::fs::rename(dir.path().join(name), dir.path().join(&renamed)).unwrap();
        let hash = record(&receiver);
        let change = receiver.load_change(&hash).unwrap();
        assert!(change
            .hunks()
            .iter()
            .any(|op| matches!(op, GraphOp::FileMove { .. })));
        assert!(!change
            .hunks()
            .iter()
            .any(|op| matches!(op, GraphOp::FileAdd { .. } | GraphOp::FileDel { .. })));
        assert_eq!(
            receiver.get_inode_and_position(&renamed).unwrap().unwrap(),
            identity
        );
        assert!(receiver.get_file_content(name).unwrap().is_none());
        assert_eq!(
            receiver.get_file_content(&renamed).unwrap().unwrap(),
            content
        );
        assert!(receiver
            .pristine()
            .read_txn()
            .unwrap()
            .get_crdt_inode_trunk(identity.0.get())
            .unwrap()
            .is_none());
        let (replay_dir, replay) = replay_received_candidate(&receiver, &originals, hash);
        assert!(replay.get_file_content(name).unwrap().is_none());
        assert!(!replay_dir.path().join(name).exists());
        assert_eq!(
            std::fs::read(replay_dir.path().join(&renamed)).unwrap(),
            content
        );
        drop(receiver);
        receiver = Repository::open(dir.path()).unwrap();

        // A later range edit must retain the move as a namespace prerequisite.
        std::fs::write(dir.path().join(&renamed), b"edited after rename\n").unwrap();
        let edit = record(&receiver);
        let mut transfer = originals.clone();
        transfer.push((
            hash,
            std::fs::read(receiver.change_store().change_path(&hash)).unwrap(),
        ));
        let (_replay_dir, replay) = replay_received_candidate(&receiver, &transfer, edit);
        assert!(replay.get_file_content(name).unwrap().is_none());
        assert_eq!(
            replay.get_file_content(&renamed).unwrap().unwrap(),
            b"edited after rename\n"
        );
    }
}

#[test]
fn received_legacy_file_undeletes_replay_without_crdt_caches() {
    for name in ["f", "untouched"] {
        let (dir, receiver, originals) = received_legacy_history();
        let identity = receiver.get_inode_and_position(name).unwrap().unwrap();
        let content = std::fs::read(dir.path().join(name)).unwrap();
        std::fs::remove_file(dir.path().join(name)).unwrap();
        let deletion = record(&receiver);
        std::fs::write(dir.path().join(name), &content).unwrap();
        receiver
            .add(
                receiver.require_working_copy_id().unwrap(),
                name,
                Default::default(),
            )
            .unwrap();
        let hash = record(&receiver);
        assert_eq!(
            receiver.get_inode_and_position(name).unwrap().unwrap(),
            identity
        );
        assert_eq!(receiver.get_file_content(name).unwrap().unwrap(), content);
        let mut transfer = originals.clone();
        transfer.push((
            deletion,
            std::fs::read(receiver.change_store().change_path(&deletion)).unwrap(),
        ));
        let (replay_dir, replay) = replay_received_candidate(&receiver, &transfer, hash);
        assert_eq!(replay.get_file_content(name).unwrap().unwrap(), content);
        assert_eq!(
            std::fs::read(replay_dir.path().join(name)).unwrap(),
            content
        );
    }
}

#[test]
fn received_legacy_lifecycle_refuses_combined_content_changes() {
    for operation in ["rename", "undelete"] {
        for name in ["f", "untouched"] {
            let (dir, receiver, _) = received_legacy_history();
            let path = if operation == "rename" {
                std::fs::rename(dir.path().join(name), dir.path().join("renamed")).unwrap();
                receiver
                    .move_file(receiver.require_working_copy_id().unwrap(), name, "renamed")
                    .unwrap();
                "renamed"
            } else {
                std::fs::remove_file(dir.path().join(name)).unwrap();
                record(&receiver);
                name
            };
            std::fs::write(dir.path().join(path), b"combined content change\n").unwrap();
            if operation == "undelete" {
                receiver
                    .add(
                        receiver.require_working_copy_id().unwrap(),
                        path,
                        Default::default(),
                    )
                    .unwrap();
            }
            let before = receiver.view_set_id(receiver.current_view()).unwrap();
            let error = receiver
                .record(
                    receiver.require_working_copy_id().unwrap(),
                    ChangeHeader::new("refused combined lifecycle edit"),
                    RecordOptions::new().with_all(true),
                )
                .unwrap_err();
            assert!(error.to_string().contains("content changes"), "{error}");
            assert_eq!(
                receiver.view_set_id(receiver.current_view()).unwrap(),
                before
            );
            assert_eq!(
                std::fs::read(dir.path().join(path)).unwrap(),
                b"combined content change\n"
            );
        }
    }
}

#[test]
fn received_legacy_repeated_lifecycle_replays_from_candidate_prerequisites() {
    use atomic_core::pristine::CrdtTxnT;

    for name in ["f", "untouched"] {
        let (dir, receiver, mut transfer) = received_legacy_history();
        let identity = receiver.get_inode_and_position(name).unwrap().unwrap();
        for (from, to) in [(name, "renamed"), ("renamed", "twice")] {
            std::fs::rename(dir.path().join(from), dir.path().join(to)).unwrap();
            let hash = record(&receiver);
            transfer.push((
                hash,
                std::fs::read(receiver.change_store().change_path(&hash)).unwrap(),
            ));
        }
        std::fs::write(dir.path().join("twice"), b"edited after two renames\n").unwrap();
        let edit = record(&receiver);
        transfer.push((
            edit,
            std::fs::read(receiver.change_store().change_path(&edit)).unwrap(),
        ));
        std::fs::remove_file(dir.path().join("twice")).unwrap();
        let deletion = record(&receiver);
        transfer.push((
            deletion,
            std::fs::read(receiver.change_store().change_path(&deletion)).unwrap(),
        ));
        // First replay the tombstone with both previous names absent.
        let (deleted_dir, deleted) = replay_received_candidate(&receiver, &transfer, deletion);
        for path in [name, "renamed", "twice"] {
            assert!(deleted.get_file_content(path).unwrap().is_none());
            assert!(!deleted_dir.path().join(path).exists());
        }
        std::fs::write(dir.path().join("twice"), b"edited after two renames\n").unwrap();
        receiver
            .add(
                receiver.require_working_copy_id().unwrap(),
                "twice",
                Default::default(),
            )
            .unwrap();
        let restored = record(&receiver);
        assert_eq!(
            receiver.get_inode_and_position("twice").unwrap().unwrap(),
            identity
        );
        assert!(receiver
            .pristine()
            .read_txn()
            .unwrap()
            .get_crdt_inode_trunk(identity.0.get())
            .unwrap()
            .is_none());
        let (replay_dir, replay) = replay_received_candidate(&receiver, &transfer, restored);
        for path in [name, "renamed"] {
            assert!(replay.get_file_content(path).unwrap().is_none());
            assert!(!replay_dir.path().join(path).exists());
        }
        assert_eq!(
            std::fs::read(replay_dir.path().join("twice")).unwrap(),
            b"edited after two renames\n"
        );
    }
}

#[test]
fn received_legacy_lifecycle_refuses_missing_span_index() {
    use redb::ReadableMultimapTable;

    for operation in ["delete", "rename", "undelete"] {
        let (dir, receiver, _) = received_legacy_history();
        if operation == "undelete" {
            std::fs::remove_file(dir.path().join("f")).unwrap();
            record(&receiver);
            std::fs::write(dir.path().join("f"), b"published\n").unwrap();
            receiver
                .add(
                    receiver.require_working_copy_id().unwrap(),
                    "f",
                    Default::default(),
                )
                .unwrap();
        }
        let database = receiver.pristine().shared_database().unwrap();
        let txn = database.begin_write().unwrap();
        {
            let mut edits = txn
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8; 32], &[u8; 40]>::new(
                    "span_patch_edits_v1",
                ))
                .unwrap();
            let keys: Vec<_> = edits
                .iter()
                .unwrap()
                .map(|row| *row.unwrap().0.value())
                .collect();
            for key in keys {
                drop(edits.remove_all(&key).unwrap());
            }
        }
        txn.commit().unwrap();
        if operation == "delete" {
            std::fs::remove_file(dir.path().join("f")).unwrap();
        } else if operation == "rename" {
            std::fs::rename(dir.path().join("f"), dir.path().join("renamed")).unwrap();
        }
        let before = receiver.view_set_id(receiver.current_view()).unwrap();
        assert!(
            receiver
                .record(
                    receiver.require_working_copy_id().unwrap(),
                    ChangeHeader::new("refused invalid lifecycle context"),
                    RecordOptions::new().with_all(true),
                )
                .is_err(),
            "accepted {operation} without its required span index"
        );
        assert_eq!(
            receiver.view_set_id(receiver.current_view()).unwrap(),
            before
        );
    }
}

#[cfg(unix)]
#[test]
fn received_legacy_attributes_record_without_historical_crdt_rows() {
    use atomic_core::change::{GraphOp, InodeAttr};
    use std::os::unix::fs::PermissionsExt;

    for edit_content in [false, true] {
        let (dir, receiver, objects) = received_legacy_history();
        let path = dir.path().join("untouched");
        if edit_content {
            std::fs::write(&path, b"edited and executable\n").unwrap();
        }
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let hash = record(&receiver);
        let change = receiver.load_change(&hash).unwrap();
        assert!(change.hunks().iter().any(|op| matches!(
            op, GraphOp::SetAttr { path, value: InodeAttr::Mode(0o755), .. } if path == "untouched"
        )));
        assert!(!change.file_ops().iter().any(|ops| matches!(
            ops.trunk_op(),
            Some(atomic_core::crdt::TrunkOp::SetMode { .. })
        )));
        let expected = if edit_content {
            b"edited and executable\n".as_slice()
        } else {
            b"before\n".as_slice()
        };
        let bytes = std::fs::read(receiver.change_store().change_path(&hash)).unwrap();
        let replay_dir = tempfile::tempdir().unwrap();
        let replay = Repository::init(replay_dir.path()).unwrap();
        for (hash, bytes) in &objects {
            replay.import_change_bytes(hash, bytes).unwrap();
        }
        replay.import_change_bytes(&hash, &bytes).unwrap();
        replay.insert_change_rec(&hash, Default::default()).unwrap();
        replay
            .materialize(replay.require_working_copy_id().unwrap())
            .unwrap();
        drop(replay);
        let replay = Repository::open(replay_dir.path()).unwrap();
        assert_eq!(
            replay.get_file_content("untouched").unwrap().unwrap(),
            expected
        );
        assert_eq!(
            std::fs::metadata(replay_dir.path().join("untouched"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o755
        );
    }
}

#[cfg(unix)]
#[test]
fn received_legacy_kind_change_keeps_graph_identity() {
    use atomic_core::change::{GraphOp, InodeAttr, InodeKind};
    use std::os::unix::fs::symlink;

    let (dir, receiver, objects) = received_legacy_history();
    let identity = receiver
        .get_inode_and_position("untouched")
        .unwrap()
        .unwrap();
    let path = dir.path().join("untouched");
    std::fs::remove_file(&path).unwrap();
    symlink("missing-target", &path).unwrap();
    let hash = record(&receiver);
    let change = receiver.load_change(&hash).unwrap();
    assert!(change.hunks().iter().any(|op| matches!(
        op,
        GraphOp::SetAttr {
            value: InodeAttr::Kind(InodeKind::Symlink),
            ..
        }
    )));
    assert_eq!(
        receiver
            .get_inode_and_position("untouched")
            .unwrap()
            .unwrap(),
        identity
    );
    std::fs::remove_file(&path).unwrap();
    receiver
        .materialize(receiver.require_working_copy_id().unwrap())
        .unwrap();
    assert_eq!(
        std::fs::read_link(path).unwrap(),
        std::path::Path::new("missing-target")
    );
    let bytes = std::fs::read(receiver.change_store().change_path(&hash)).unwrap();
    let replay_dir = tempfile::tempdir().unwrap();
    let replay = Repository::init(replay_dir.path()).unwrap();
    for (hash, bytes) in &objects {
        replay.import_change_bytes(hash, bytes).unwrap();
    }
    replay.import_change_bytes(&hash, &bytes).unwrap();
    replay.insert_change_rec(&hash, Default::default()).unwrap();
    replay
        .materialize(replay.require_working_copy_id().unwrap())
        .unwrap();
    drop(replay);
    let _reopened = Repository::open(replay_dir.path()).unwrap();
    assert_eq!(
        std::fs::read_link(replay_dir.path().join("untouched")).unwrap(),
        std::path::Path::new("missing-target")
    );
}

#[cfg(unix)]
#[test]
fn received_legacy_attribute_record_refuses_missing_span_index() {
    use redb::ReadableMultimapTable;
    use std::os::unix::fs::PermissionsExt;

    let (dir, receiver, _) = received_legacy_history();
    let database = receiver.pristine().shared_database().unwrap();
    let txn = database.begin_write().unwrap();
    {
        let mut edits = txn
            .open_multimap_table(redb::MultimapTableDefinition::<&[u8; 32], &[u8; 40]>::new(
                "span_patch_edits_v1",
            ))
            .unwrap();
        let keys: Vec<_> = edits
            .iter()
            .unwrap()
            .map(|row| *row.unwrap().0.value())
            .collect();
        for key in keys {
            drop(edits.remove_all(&key).unwrap());
        }
    }
    txn.commit().unwrap();
    std::fs::set_permissions(
        dir.path().join("untouched"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    let before = receiver.view_set_id(receiver.current_view()).unwrap();
    assert!(receiver
        .record(
            receiver.require_working_copy_id().unwrap(),
            ChangeHeader::new("refused missing span index"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true)
        )
        .is_err());
    assert_eq!(
        receiver.view_set_id(receiver.current_view()).unwrap(),
        before
    );
}

#[test]
fn received_record_does_not_hide_corrupt_crdt_identity_in_other_representations() {
    use atomic_core::pristine::CrdtTxnT;

    for (native_span, missing_mapping) in
        [(false, false), (false, true), (true, false), (true, true)]
    {
        for operation in ["edit", "delete", "rename", "undelete"] {
            let dir = tempfile::tempdir().unwrap();
            let repo = Repository::init(dir.path()).unwrap();
            if native_span {
                let mut txn = repo.pristine().write_txn().unwrap();
                txn.put_required_capability(SPAN_RANGE_CAPABILITY).unwrap();
                txn.commit().unwrap();
            }
            std::fs::write(dir.path().join("f"), b"before\n").unwrap();
            repo.add(
                repo.require_working_copy_id().unwrap(),
                "f",
                Default::default(),
            )
            .unwrap();
            record(&repo);
            let (inode, _) = repo.get_inode_and_position("f").unwrap().unwrap();
            if operation == "undelete" {
                std::fs::remove_file(dir.path().join("f")).unwrap();
                record(&repo);
            }
            let mut txn = repo.pristine().write_txn().unwrap();
            assert!(txn.get_crdt_inode_trunk(inode.get()).unwrap().is_some());
            if missing_mapping {
                drop(txn);
                let database = repo.pristine().shared_database().unwrap();
                let txn = database.begin_write().unwrap();
                txn.open_table(atomic_core::crdt::tables::INODE_TRUNK)
                    .unwrap()
                    .remove(inode.get())
                    .unwrap();
                txn.commit().unwrap();
            } else {
                txn.put_crdt_inode_trunk(
                    inode.get(),
                    &atomic_core::crdt::TrunkId::new(atomic_core::types::NodeId::new(999), 0)
                        .to_bytes(),
                )
                .unwrap();
                txn.commit().unwrap();
            }
            match operation {
                "edit" => std::fs::write(dir.path().join("f"), b"after\n").unwrap(),
                "delete" => std::fs::remove_file(dir.path().join("f")).unwrap(),
                "rename" => {
                    std::fs::rename(dir.path().join("f"), dir.path().join("renamed")).unwrap()
                }
                "undelete" => {
                    std::fs::write(dir.path().join("f"), b"before\n").unwrap();
                    repo.add(
                        repo.require_working_copy_id().unwrap(),
                        "f",
                        Default::default(),
                    )
                    .unwrap();
                }
                _ => unreachable!(),
            }
            let before = repo.view_set_id(repo.current_view()).unwrap();
            let error = repo
                .record(
                    repo.require_working_copy_id().unwrap(),
                    ChangeHeader::new("refused corrupt identity"),
                    RecordOptions::new()
                        .with_all(true)
                        .save_to_store(true)
                        .apply_after_record(true),
                )
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("disagrees with its canonical FileAdd"),
                "{error}"
            );
            assert_eq!(repo.view_set_id(repo.current_view()).unwrap(), before);
        }
    }
}

#[test]
fn empty_legacy_file_and_repeated_projected_edits_replay_after_reopen() {
    let (dir, repo, root) = fixture(b"");
    let mut hashes = vec![root];
    for content in [b"first\n".as_slice(), b"second\n", b"", b"again\n"] {
        std::fs::write(dir.path().join("f"), content).unwrap();
        hashes.push(record(&repo));
        assert_eq!(repo.get_file_content("f").unwrap().unwrap(), content);
    }
    let receiver_dir = tempfile::tempdir().unwrap();
    let receiver = Repository::init(receiver_dir.path()).unwrap();
    for hash in &hashes {
        let bytes = std::fs::read(repo.change_store().change_path(hash)).unwrap();
        receiver.import_change_bytes(hash, &bytes).unwrap();
    }
    receiver
        .insert_change_rec(hashes.last().unwrap(), Default::default())
        .unwrap();
    drop(receiver);
    assert_eq!(
        Repository::open(receiver_dir.path())
            .unwrap()
            .get_file_content("f")
            .unwrap()
            .unwrap(),
        b"again\n"
    );
}

#[test]
fn legacy_projected_binary_edits_and_text_transitions_replay() {
    let (dir, source, root) = fixture(b"before\0\xff");
    let mut changes = vec![root];
    for bytes in [
        b"after\0\xfe".as_slice(),
        b"plain text\n",
        b"binary again\0\xff",
    ] {
        std::fs::write(dir.path().join("f"), bytes).unwrap();
        let edit = record(&source);
        let change = source.load_change(&edit).unwrap();
        assert!(change.file_ops().iter().any(|ops| matches!(
            ops.trunk_op(),
            Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { .. })
        )));
        assert_eq!(source.get_file_content("f").unwrap().unwrap(), bytes);
        changes.push(edit);

        // Check each transition independently from immutable objects, without
        // inheriting the author's CRDT caches or filesystem state.
        let receiver_dir = tempfile::tempdir().unwrap();
        let receiver = Repository::init(receiver_dir.path()).unwrap();
        for hash in &changes {
            let original = std::fs::read(source.change_store().change_path(hash)).unwrap();
            receiver.import_change_bytes(hash, &original).unwrap();
        }
        receiver
            .insert_change_rec(&edit, Default::default())
            .unwrap();
        assert_eq!(receiver.get_file_content("f").unwrap().unwrap(), bytes);
        receiver
            .materialize(receiver.require_working_copy_id().unwrap())
            .unwrap();
        assert_eq!(std::fs::read(receiver_dir.path().join("f")).unwrap(), bytes);
    }
}

#[test]
fn materialize_legacy_span_edits_without_a_typed_root() {
    let (dir, source, root) = fixture(b"before\n");
    std::fs::write(dir.path().join("f"), b"after\n").unwrap();
    let edit = record(&source);
    for sequential in [false, true] {
        let receiver_dir = tempfile::tempdir().unwrap();
        let receiver = Repository::init(receiver_dir.path()).unwrap();
        for hash in [root, edit] {
            let bytes = std::fs::read(source.change_store().change_path(&hash)).unwrap();
            receiver.import_change_bytes(&hash, &bytes).unwrap();
        }
        receiver
            .insert_change_rec(&edit, Default::default())
            .unwrap();
        assert_eq!(receiver.get_file_content("f").unwrap().unwrap(), b"after\n");
        let wc = receiver.require_working_copy_id().unwrap();
        if sequential {
            receiver.materialize_sequential(wc).unwrap();
        } else {
            receiver.materialize(wc).unwrap();
        }
        assert_eq!(
            std::fs::read(receiver_dir.path().join("f")).unwrap(),
            b"after\n"
        );
        assert_eq!(receiver.materialize(wc).unwrap().files_written, 0);
    }
}

#[test]
fn malformed_legacy_context_refuses_before_publishing_dependencies() {
    let (dir, source, root) = fixture(b"one\ntwo\n");
    std::fs::write(dir.path().join("f"), b"ONE\ntwo\n").unwrap();
    let candidate = source.load_change(&record(&source)).unwrap();
    for mode in 0..5 {
        let mut bad: Change = candidate.clone();
        bad.hashed.header = ChangeHeader::new(format!("invalid context {mode}"));
        if mode == 0 {
            for op in &mut bad.hashed.span.as_mut().unwrap().ops {
                if let SpanOp::Edit { file, .. } = op {
                    file.ordinal = 999;
                }
            }
        } else if mode == 1 {
            if let SpanOp::Edit { target, .. } = &mut bad.hashed.span.as_mut().unwrap().ops[0] {
                target.owner = atomic_core::Hash::of(b"not an authored provider");
            }
        } else if mode == 2 {
            bad.hashed.span.as_mut().unwrap().version = 2;
        } else if mode == 3 {
            bad.hashed.file_ops.clear();
        } else {
            let ops = &bad.hashed.file_ops[0];
            let Some(atomic_core::crdt::TrunkOp::ProjectedSpanEdit { file, .. }) = ops.trunk_op()
            else {
                panic!("fixture must use projected semantics");
            };
            bad.hashed.file_ops[0] = atomic_core::change::FileOps::projected_span_edit(
                ops.path().to_owned(),
                file.clone(),
                atomic_core::change::span_patch::SpanProjectionId(atomic_core::Hash::of(
                    b"wrong dependency baseline",
                )),
            );
        }
        let receiver_dir = tempfile::tempdir().unwrap();
        let receiver = Repository::init(receiver_dir.path()).unwrap();
        let bytes = std::fs::read(source.change_store().change_path(&root)).unwrap();
        receiver.import_change_bytes(&root, &bytes).unwrap();
        let before = receiver.view_set_id(receiver.current_view()).unwrap();
        match receiver.save_change(&bad) {
            Ok(hash) => assert!(
                receiver
                    .insert_change_rec(&hash, Default::default())
                    .is_err(),
                "accepted mode {mode}"
            ),
            Err(error) => assert!(
                error.to_string().contains("capability"),
                "unexpected refusal: {error}"
            ),
        }
        assert_eq!(
            receiver.view_set_id(receiver.current_view()).unwrap(),
            before
        );
    }
}

#[test]
fn legacy_reader_fence_is_present_after_projected_record_and_reopen() {
    let (dir, repo, _) = fixture(b"before\n");
    std::fs::write(dir.path().join("f"), b"after\n").unwrap();
    let hash = record(&repo);
    let patch = repo.load_change(&hash).unwrap();
    assert_eq!(
        patch.hashed.span.unwrap().version,
        atomic_core::change::span_patch::LEGACY_SOURCE_VERSION
    );
    drop(repo);
    let mut repo = Repository::open(dir.path()).unwrap();
    let txn = repo.pristine().read_txn().unwrap();
    for capability in [
        atomic_core::pristine::SPAN_LEGACY_CONTEXT_CAPABILITY,
        atomic_core::pristine::SPAN_PROJECTED_SEMANTICS_CAPABILITY,
    ] {
        assert_eq!(
            txn.required_capability_version(capability.id()).unwrap(),
            Some(1)
        );
    }
    assert!(matches!(
        atomic_core::output::crdt::output_file_via_crdt(&txn, repo.change_store(), "f"),
        Err(atomic_core::output::crdt::CrdtOutputError::SpanContextRequired(_))
    ));
    drop(txn);
    repo.undo_operation(repo.require_working_copy_id().unwrap(), None)
        .unwrap();
    assert_eq!(repo.get_file_content("f").unwrap().unwrap(), b"before\n");
    assert_eq!(std::fs::read(dir.path().join("f")).unwrap(), b"after\n");
    let txn = repo.pristine().read_txn().unwrap();
    assert_eq!(
        txn.required_capability_version(atomic_core::pristine::SPAN_LEGACY_CONTEXT_CAPABILITY.id())
            .unwrap(),
        Some(1)
    );
}

#[test]
fn legacy_projection_is_view_scoped_and_disjoint_edits_commute() {
    use atomic_repository::apply::CrossViewInsertOptions;
    let (dir, mut repo, _) = fixture(b"alpha\nbeta\ngamma\n");
    let wc = repo.require_working_copy_id().unwrap();
    repo.create_draft_view("left", "dev").unwrap();
    repo.create_draft_view("right", "dev").unwrap();
    repo.switch_view(wc, "left").unwrap();
    std::fs::write(dir.path().join("f"), b"ALPHA\nbeta\ngamma\n").unwrap();
    let left = record(&repo);
    repo.switch_view(wc, "right").unwrap();
    assert_eq!(
        repo.get_file_content("f").unwrap().unwrap(),
        b"alpha\nbeta\ngamma\n"
    );
    std::fs::write(dir.path().join("f"), b"alpha\nbeta\nGAMMA\n").unwrap();
    let right = record(&repo);
    repo.insert_from_view(CrossViewInsertOptions::new("left", "right").only_changes(vec![left]))
        .unwrap();
    assert_eq!(
        repo.get_file_content_on_view("f", "left").unwrap().unwrap(),
        b"ALPHA\nbeta\ngamma\n"
    );
    assert_eq!(
        repo.get_file_content_on_view("f", "dev").unwrap().unwrap(),
        b"alpha\nbeta\ngamma\n"
    );
    repo.insert_from_view(CrossViewInsertOptions::new("right", "left").only_changes(vec![right]))
        .unwrap();
    assert_eq!(
        repo.view_set_id("left").unwrap(),
        repo.view_set_id("right").unwrap()
    );
    for view in ["left", "right"] {
        assert_eq!(
            repo.get_file_content_on_view("f", view).unwrap().unwrap(),
            b"ALPHA\nbeta\nGAMMA\n"
        );
    }
    drop(repo);
    let repo = Repository::open(dir.path()).unwrap();
    assert_eq!(
        repo.get_file_content_on_view("f", "dev").unwrap().unwrap(),
        b"alpha\nbeta\ngamma\n"
    );
}

#[test]
fn missing_legacy_indexes_or_capabilities_never_return_stale_graph_bytes() {
    use redb::ReadableMultimapTable;
    for mode in 0..3 {
        let (dir, repo, _) = fixture(b"before\n");
        std::fs::write(dir.path().join("f"), b"after\n").unwrap();
        record(&repo);
        // Deliberate corruption of this isolated fixture only. Supported
        // operations are not allowed to remove these immutable-object fences.
        let db = repo.pristine().shared_database().unwrap();
        let txn = db.begin_write().unwrap();
        if mode == 0 {
            let mut edits = txn
                .open_multimap_table(redb::MultimapTableDefinition::<&[u8; 32], &[u8; 40]>::new(
                    "span_patch_edits_v1",
                ))
                .unwrap();
            let keys = edits
                .iter()
                .unwrap()
                .map(|row| *row.unwrap().0.value())
                .collect::<Vec<_>>();
            for key in keys {
                drop(edits.remove_all(&key).unwrap());
            }
        } else {
            let capability = if mode == 1 {
                atomic_core::pristine::SPAN_LEGACY_CONTEXT_CAPABILITY
            } else {
                atomic_core::pristine::SPAN_PROJECTED_SEMANTICS_CAPABILITY
            };
            txn.open_table(atomic_core::pristine::tables::PRISTINE_META)
                .unwrap()
                .remove(format!("required-capability/{}", capability.id()).as_str())
                .unwrap();
        }
        txn.commit().unwrap();
        assert!(
            repo.get_file_content("f").is_err(),
            "returned stale bytes after corruption {mode}"
        );
        assert!(
            repo.materialize(repo.require_working_copy_id().unwrap())
                .is_err(),
            "materialized stale bytes after corruption {mode}"
        );
        assert_eq!(std::fs::read(dir.path().join("f")).unwrap(), b"after\n");
    }
}

#[test]
fn overlapping_legacy_span_edits_refuse_without_publishing_membership() {
    use atomic_repository::apply::CrossViewInsertOptions;
    let (dir, mut repo, _) = fixture(b"before\n");
    let wc = repo.require_working_copy_id().unwrap();
    repo.create_draft_view("left", "dev").unwrap();
    repo.create_draft_view("right", "dev").unwrap();
    repo.switch_view(wc, "left").unwrap();
    std::fs::write(dir.path().join("f"), b"LEFT\n").unwrap();
    let left = record(&repo);
    repo.switch_view(wc, "right").unwrap();
    std::fs::write(dir.path().join("f"), b"RIGHT\n").unwrap();
    record(&repo);
    let before = repo.view_set_id("right").unwrap();
    assert!(repo
        .insert_from_view(CrossViewInsertOptions::new("left", "right").only_changes(vec![left]))
        .is_err());
    assert_eq!(repo.view_set_id("right").unwrap(), before);
    assert_eq!(
        repo.get_file_content_on_view("f", "right")
            .unwrap()
            .unwrap(),
        b"RIGHT\n"
    );
    assert_eq!(std::fs::read(dir.path().join("f")).unwrap(), b"RIGHT\n");
}
