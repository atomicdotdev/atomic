//! `atomic view split` must leave the working copy usable, driven through the
//! built binary and its in-process service.
//!
//! A split removes changes from its source view, which rewrites that view's
//! Merkle state instead of extending it. Every working-copy command re-checks
//! the registered state on entry, so these tests run follow-up commands after
//! each split rather than calling a repository helper that skips the check.
use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output, Stdio};

use atomic_core::change::{Author, ChangeHeader};
use atomic_core::types::{Base32, Hash, Merkle};
use atomic_repository::{RecordOptions, Repository, SplitOptions};
use serde_json::Value;
use tempfile::TempDir;

const REFUSAL: &str = "record, stash, or move those files aside before splitting";

fn atomic(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_atomic"))
        .args(args)
        .current_dir(root)
        .env("ATOMIC_SERVICE", "local")
        .env_remove("ATOMIC_RPC")
        .stdin(Stdio::null())
        .output()
        .unwrap()
}

fn run(root: &Path, args: &[&str]) -> String {
    let out = atomic(root, args);
    assert!(
        out.status.success(),
        "{args:?}: {}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn record(root: &Path, message: &str) -> String {
    run(
        root,
        &[
            "record",
            "-a",
            "-m",
            message,
            "--author",
            "Test <test@example.invalid>",
        ],
    );
    history(root, "dev")[0]["hash"]
        .as_str()
        .unwrap()
        .to_string()
}

fn history(root: &Path, view: &str) -> Value {
    serde_json::from_str(&run(root, &["log", "--view", view, "--format", "json"])).unwrap()
}

fn hashes(root: &Path, view: &str) -> Vec<String> {
    history(root, view)
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["hash"].as_str().unwrap().to_string())
        .collect()
}

fn view_names(root: &Path) -> String {
    run(root, &["view", "list", "--all", "--json"])
}

/// Every user file in the working copy, by relative path.
fn files(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let relative = path.strip_prefix(root).unwrap();
            if relative.starts_with(".atomic") {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else if !relative.to_string_lossy().starts_with('.') {
                out.insert(
                    relative.to_string_lossy().into_owned(),
                    std::fs::read(&path).unwrap(),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

fn clean(root: &Path) -> bool {
    run(root, &["status", "--short"]).trim().is_empty()
}

/// The view this working copy is registered against, the state it expects
/// that view to be at, and the state the view is really at.
fn registration(root: &Path) -> (String, Merkle, Merkle) {
    let repo = Repository::open(root).unwrap();
    let working_copy = repo.require_working_copy_id().unwrap();
    let view = repo.desired_view_name(working_copy).unwrap();
    let expected = repo
        .working_copy_record(working_copy)
        .unwrap()
        .desired_state;
    let actual = repo.get_view_info(&view).unwrap().state;
    (view, expected, actual)
}

fn assert_registered_on(root: &Path, view: &str) {
    let (registered, expected, actual) = registration(root);
    assert_eq!(registered, view);
    assert_eq!(expected, actual, "registration must follow '{view}'");
}

/// `dev` with a base change and one independent change adding `work.txt`.
fn fixture() -> (TempDir, String) {
    let dir = TempDir::new().unwrap();
    drop(Repository::init(dir.path()).unwrap());
    std::fs::write(dir.path().join("base.txt"), "base\n").unwrap();
    record(dir.path(), "base");
    std::fs::write(dir.path().join("work.txt"), "important work\n").unwrap();
    let work = record(dir.path(), "work");
    (dir, work)
}

#[test]
fn split_out_of_the_checked_out_view_keeps_the_working_copy_usable() {
    let (dir, work) = fixture();
    let root = dir.path();

    run(root, &["view", "split", "wip", "--last", "1", "--confirm"]);

    // The source was reconciled and every later command still enters.
    assert_registered_on(root, "dev");
    assert!(!root.join("work.txt").exists());
    assert!(clean(root));
    assert_eq!(hashes(root, "wip"), vec![work.clone()]);
    assert!(!hashes(root, "dev").contains(&work));
    run(root, &["doctor", "check"]);

    run(root, &["view", "switch", "wip"]);
    assert_registered_on(root, "wip");
    assert_eq!(
        std::fs::read(root.join("work.txt")).unwrap(),
        b"important work\n"
    );
    assert!(clean(root));

    run(root, &["view", "switch", "dev"]);
    assert_registered_on(root, "dev");
    assert!(!root.join("work.txt").exists());
    assert_eq!(std::fs::read(root.join("base.txt")).unwrap(), b"base\n");
    assert!(clean(root));
    run(root, &["doctor", "check"]);
}

#[test]
fn split_with_switch_enters_the_draft_and_returns() {
    let (dir, work) = fixture();
    let root = dir.path();

    run(
        root,
        &[
            "view",
            "split",
            "wip",
            "--last",
            "1",
            "--confirm",
            "--switch",
        ],
    );

    assert_registered_on(root, "wip");
    assert_eq!(
        std::fs::read(root.join("work.txt")).unwrap(),
        b"important work\n"
    );
    assert!(clean(root));
    assert_eq!(hashes(root, "wip"), vec![work.clone()]);
    assert!(!hashes(root, "dev").contains(&work));

    run(root, &["view", "switch", "dev"]);
    assert_registered_on(root, "dev");
    assert!(!root.join("work.txt").exists());
    assert!(clean(root));

    run(root, &["view", "switch", "wip"]);
    assert_registered_on(root, "wip");
    assert!(root.join("work.txt").exists());
    assert!(clean(root));
    run(root, &["doctor", "check"]);
}

/// Without `materialize` the split leaves the files alone: the moved change's
/// file stays on disk as unrecorded work, and the registration still follows.
#[test]
fn split_without_materialize_moves_the_registration_and_keeps_the_files() {
    let (dir, work) = fixture();
    let root = dir.path();
    {
        let mut repo = Repository::open(root).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        let outcome = repo
            .split_view(
                working_copy,
                SplitOptions::new("wip", vec![Hash::from_base32(work.as_bytes()).unwrap()]),
            )
            .unwrap();
        assert!(!outcome.working_copy_updated);
    }

    assert_registered_on(root, "dev");
    assert_eq!(
        std::fs::read(root.join("work.txt")).unwrap(),
        b"important work\n"
    );
    let status = run(root, &["status", "--short"]);
    assert!(status.contains("work.txt"), "{status}");
    run(root, &["doctor", "check"]);

    // Once the leftover file is out of the way the switch round trip works.
    std::fs::remove_file(root.join("work.txt")).unwrap();
    assert!(clean(root));
    run(root, &["view", "switch", "wip"]);
    assert_registered_on(root, "wip");
    assert_eq!(
        std::fs::read(root.join("work.txt")).unwrap(),
        b"important work\n"
    );
    run(root, &["view", "switch", "dev"]);
    assert_registered_on(root, "dev");
    assert!(!root.join("work.txt").exists());
    assert!(clean(root));
}

/// Splitting out of a view that is not checked out is membership only: this
/// working copy's registration, files and status stay exactly as they were.
#[test]
fn split_out_of_another_view_leaves_this_working_copy_alone() {
    let (dir, _work) = fixture();
    let root = dir.path();
    run(root, &["view", "create", "side", "--switch"]);
    std::fs::write(root.join("side.txt"), "side\n").unwrap();
    run(
        root,
        &[
            "record",
            "-a",
            "-m",
            "side",
            "--author",
            "Test <test@example.invalid>",
        ],
    );
    let side = hashes(root, "side")[0].clone();
    run(root, &["view", "switch", "dev"]);
    std::fs::write(root.join("base.txt"), "unrecorded\n").unwrap();
    let before = files(root);
    let registered = registration(root);

    run(
        root,
        &[
            "view",
            "split",
            "wip",
            "--from",
            "side",
            "--last",
            "1",
            "--confirm",
        ],
    );

    assert_eq!(hashes(root, "wip"), vec![side.clone()]);
    assert!(!hashes(root, "side").contains(&side));
    assert_eq!(files(root), before);
    assert_eq!(registration(root), registered);
    assert!(run(root, &["status", "--short"]).contains("base.txt"));
    run(root, &["doctor", "check"]);
}

#[test]
fn split_then_insert_back_restores_the_source() {
    let (dir, work) = fixture();
    let root = dir.path();
    let state = registration(root).2;
    let membership = hashes(root, "dev");
    let before = files(root);

    run(root, &["view", "split", "wip", "--last", "1", "--confirm"]);
    assert_ne!(registration(root).2, state);
    run(root, &["insert", &work, "--deps"]);

    // The moved change was the newest, so the round trip restores the exact
    // sequence — and with it the same state, membership and files.
    assert_registered_on(root, "dev");
    assert_eq!(registration(root).2, state);
    assert_eq!(hashes(root, "dev"), membership);
    assert_eq!(files(root), before);
    assert!(clean(root));
    run(root, &["doctor", "check"]);
}

#[test]
fn splitting_a_middle_change_and_inserting_it_back_restores_the_files() {
    let (dir, work) = fixture();
    let root = dir.path();
    std::fs::write(root.join("later.txt"), "later\n").unwrap();
    record(root, "later");
    let mut membership = hashes(root, "dev");
    membership.sort();
    let before = files(root);

    run(root, &["view", "split", "wip", &work, "--confirm"]);
    assert!(!root.join("work.txt").exists());
    assert!(root.join("later.txt").exists());
    run(root, &["insert", &work, "--deps"]);

    // The sequence differs (the change is re-appended), the closure does not.
    assert_registered_on(root, "dev");
    let mut after = hashes(root, "dev");
    after.sort();
    assert_eq!(after, membership);
    assert_eq!(files(root), before);
    assert!(clean(root));
    run(root, &["doctor", "check"]);
}

#[test]
fn splitting_independent_changes_in_opposite_orders_gives_the_same_files() {
    let mut projections = Vec::new();
    for order in [["a", "b"], ["b", "a"]] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        drop(Repository::init(root).unwrap());
        std::fs::write(root.join("base.txt"), "base\n").unwrap();
        record(root, "base");
        let mut changes = BTreeMap::new();
        for name in ["a", "b"] {
            std::fs::write(root.join(format!("{name}.txt")), format!("{name}\n")).unwrap();
            changes.insert(name, record(root, name));
        }

        for name in order {
            let draft = format!("only-{name}");
            run(
                root,
                &["view", "split", &draft, &changes[name], "--confirm"],
            );
            assert_registered_on(root, "dev");
            assert!(clean(root));
        }
        run(root, &["doctor", "check"]);

        // The same closures render the same files whatever the split order.
        let mut projection = BTreeMap::new();
        for view in ["dev", "only-a", "only-b"] {
            run(root, &["view", "switch", view]);
            assert_registered_on(root, view);
            assert!(clean(root));
            projection.insert(view, files(root));
        }
        assert_eq!(
            projection["dev"].keys().collect::<Vec<_>>(),
            vec!["base.txt"]
        );
        assert_eq!(
            projection["only-a"].keys().collect::<Vec<_>>(),
            vec!["a.txt", "base.txt"]
        );
        assert_eq!(
            projection["only-b"].keys().collect::<Vec<_>>(),
            vec!["b.txt", "base.txt"]
        );
        projections.push(projection);
    }
    assert_eq!(projections[0], projections[1]);
}

#[test]
fn dirty_working_copy_refuses_the_split_before_anything_changes() {
    for switch in [false, true] {
        for untracked in [false, true] {
            let (dir, _work) = fixture();
            let root = dir.path();
            if untracked {
                std::fs::write(root.join("scratch.txt"), "untracked\n").unwrap();
            } else {
                // An edit to the very file the split would delete.
                std::fs::write(root.join("work.txt"), "unrecorded edit\n").unwrap();
            }
            let files_before = files(root);
            let history_before = history(root, "dev");
            let views_before = view_names(root);
            let registration_before = registration(root);

            let mut args = vec!["view", "split", "wip", "--last", "1", "--confirm"];
            if switch {
                args.push("--switch");
            }
            let out = atomic(root, &args);
            assert!(!out.status.success(), "must refuse {args:?}");
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(stderr.contains("unrecorded changes"), "{stderr}");
            assert!(stderr.contains(REFUSAL), "{stderr}");
            assert!(!stderr.contains("appears to be a bug"), "{stderr}");

            assert_eq!(files(root), files_before);
            assert_eq!(history(root, "dev"), history_before);
            assert_eq!(view_names(root), views_before);
            assert_eq!(registration(root), registration_before);
            assert_registered_on(root, "dev");
            assert!(!run(root, &["status", "--short"]).trim().is_empty());

            // A preview never touches the working copy, so it is not refused.
            run(root, &["view", "split", "wip", "--last", "1", "--dry-run"]);
            assert_eq!(files(root), files_before);
            assert_eq!(view_names(root), views_before);
        }
    }
}

#[test]
fn dirty_working_copy_refusal_reaches_direct_repository_callers() {
    let (dir, work) = fixture();
    let root = dir.path();
    std::fs::write(root.join("work.txt"), "unrecorded edit\n").unwrap();
    let mut repo = Repository::open(root).unwrap();
    let working_copy = repo.require_working_copy_id().unwrap();
    let mut options = SplitOptions::new("wip", vec![Hash::from_base32(work.as_bytes()).unwrap()]);
    options.materialize = true;

    let error = repo.split_view(working_copy, options).unwrap_err();

    assert!(matches!(
        error,
        atomic_repository::RepositoryError::SplitWouldDiscardWork
    ));
    assert!(error.to_string().contains(REFUSAL));
    assert!(!repo.view_exists("wip").unwrap());
    assert_eq!(
        std::fs::read(root.join("work.txt")).unwrap(),
        b"unrecorded edit\n"
    );
}

/// An unresolved conflict is recorded state while its canonical render is
/// untouched; once the user edits the markers it is their work.
#[test]
fn untouched_conflict_does_not_block_a_split_but_an_edited_one_does() {
    for edited in [false, true] {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        drop(Repository::init(root).unwrap());
        std::fs::write(root.join("base.txt"), "base\n").unwrap();
        record(root, "base");
        for (view, content) in [("left", "left\n"), ("right", "right\n")] {
            run(root, &["view", "create", view, "--switch"]);
            std::fs::write(root.join("same.txt"), content).unwrap();
            run(
                root,
                &[
                    "record",
                    "-a",
                    "-m",
                    view,
                    "--author",
                    "Test <test@example.invalid>",
                ],
            );
            run(root, &["view", "switch", "dev"]);
        }
        // Inserting a view moves its own changes, so read the hash first.
        let right = hashes(root, "right")[0].clone();
        for source in ["left", "right"] {
            run(root, &["insert", "view", source, "--allow-conflicts"]);
        }
        let conflicted = std::fs::read(root.join("same.txt")).unwrap();
        assert!(run(root, &["conflicts", "--short"]).contains("same.txt"));
        if edited {
            std::fs::write(root.join("same.txt"), "half resolved\n").unwrap();
        }

        let out = atomic(root, &["view", "split", "wip", &right, "--confirm"]);

        if edited {
            assert!(!out.status.success());
            assert!(String::from_utf8_lossy(&out.stderr).contains(REFUSAL));
            assert_eq!(
                std::fs::read(root.join("same.txt")).unwrap(),
                b"half resolved\n"
            );
            assert!(hashes(root, "dev").contains(&right));
            assert!(!view_names(root).contains("\"wip\""));
        } else {
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            assert_registered_on(root, "dev");
            assert_ne!(std::fs::read(root.join("same.txt")).unwrap(), conflicted);
            assert_eq!(std::fs::read(root.join("same.txt")).unwrap(), b"left\n");
            assert!(clean(root));
            run(root, &["doctor", "check"]);
        }
    }
}

/// Splitting a conflict's resolution out re-exposes both claimants: the path
/// must be rendered with its markers again, never dropped or settled silently.
#[test]
fn splitting_a_resolution_out_renders_the_name_conflict_again() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    drop(Repository::init(root).unwrap());
    std::fs::write(root.join("base.txt"), "base\n").unwrap();
    record(root, "base");
    for (view, content) in [("left", "left\n"), ("right", "right\n")] {
        run(root, &["view", "create", view, "--switch"]);
        std::fs::write(root.join("same.txt"), content).unwrap();
        run(
            root,
            &[
                "record",
                "-a",
                "-m",
                view,
                "--author",
                "Test <test@example.invalid>",
            ],
        );
        run(root, &["view", "switch", "dev"]);
    }
    for source in ["left", "right"] {
        run(root, &["insert", "view", source, "--allow-conflicts"]);
    }
    let conflicted = std::fs::read(root.join("same.txt")).unwrap();
    std::fs::write(root.join("same.txt"), "resolved\n").unwrap();
    let resolution = record(root, "resolve");
    assert!(clean(root));

    run(root, &["view", "split", "wip", &resolution, "--confirm"]);

    assert_registered_on(root, "dev");
    assert_eq!(std::fs::read(root.join("same.txt")).unwrap(), conflicted);
    assert!(run(root, &["conflicts", "--short"]).contains("same.txt"));
    run(root, &["doctor", "check"]);

    run(root, &["view", "switch", "wip"]);
    assert_eq!(std::fs::read(root.join("same.txt")).unwrap(), b"resolved\n");
    assert!(clean(root));
    run(root, &["view", "switch", "dev"]);
    assert_eq!(std::fs::read(root.join("same.txt")).unwrap(), conflicted);
}

/// Splitting a rename out must give the file its graph-backed source path
/// back: on disk, in `status`, and in the derived path indexes.
#[test]
fn splitting_a_rename_out_restores_the_source_path() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    drop(Repository::init(root).unwrap());
    std::fs::write(root.join("a.txt"), "content\n").unwrap();
    record(root, "base");
    std::fs::rename(root.join("a.txt"), root.join("b.txt")).unwrap();
    let rename = record(root, "rename a to b");
    assert!(clean(root));

    run(root, &["view", "split", "wip", &rename, "--confirm"]);

    assert_registered_on(root, "dev");
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"content\n");
    assert!(!root.join("b.txt").exists());
    assert!(clean(root));
    run(root, &["doctor", "check"]);

    run(root, &["view", "switch", "wip"]);
    assert_eq!(std::fs::read(root.join("b.txt")).unwrap(), b"content\n");
    assert!(!root.join("a.txt").exists());
    assert!(clean(root));
    run(root, &["doctor", "check"]);

    run(root, &["view", "switch", "dev"]);
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"content\n");
    assert!(!root.join("b.txt").exists());
    assert!(clean(root));
    run(root, &["doctor", "check"]);
}

/// The registration is stored, not cached in a handle: a fresh open sees it.
#[test]
fn registration_survives_reopening_after_a_split() {
    let (dir, work) = fixture();
    let root = dir.path();
    let header = ChangeHeader::builder()
        .message("extra")
        .author(Author::new("Test", Some("test@example.invalid")))
        .build();
    {
        let mut repo = Repository::open(root).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(root.join("extra.txt"), "extra\n").unwrap();
        repo.add(working_copy, "extra.txt", Default::default())
            .unwrap();
        let extra = *repo
            .record(working_copy, header, RecordOptions::default())
            .unwrap()
            .hash();
        let mut options = SplitOptions::new("wip", vec![extra]);
        options.materialize = true;
        let outcome = repo.split_view(working_copy, options).unwrap();
        assert!(outcome.working_copy_updated);
        assert_eq!(outcome.files_removed, 1);
    }

    assert_registered_on(root, "dev");
    assert!(!root.join("extra.txt").exists());
    assert!(clean(root));
    assert!(hashes(root, "dev").contains(&work));
    run(root, &["view", "switch", "wip"]);
    assert_eq!(std::fs::read(root.join("extra.txt")).unwrap(), b"extra\n");
    run(root, &["view", "switch", "dev"]);
    assert_registered_on(root, "dev");
}
