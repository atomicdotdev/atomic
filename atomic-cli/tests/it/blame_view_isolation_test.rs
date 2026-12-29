//! Integration tests for view-scoped `atomic blame` on CRDT-backed files.

use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use atomic_core::types::Base32;
use atomic_repository::{RecordOptions, Repository, TrackingOptions};

fn run(dir: &Path, home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_atomic"))
        .args(args)
        .current_dir(dir)
        .env("HOME", home)
        .env("ATOMIC_HOME", home.join(".atomic"))
        .env("ATOMIC_SERVICE", "local")
        .output()
        .unwrap()
}

fn record_short(repo: &Repository, message: &str) -> String {
    let wc = repo.require_working_copy_id().unwrap();
    let outcome = repo
        .record_with_message(wc, message, RecordOptions::new().with_all(true))
        .unwrap();
    outcome.hash().to_base32()[..12].to_string()
}

fn parse_short_blame(output: &Output) -> Vec<(String, usize, String)> {
    assert!(
        output.status.success(),
        "blame failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .map(|line| {
            let (head, text) = line.split_once(") ").unwrap();
            let hash = head.split_whitespace().next().unwrap().to_string();
            let number: usize = head.split_whitespace().last().unwrap().parse().unwrap();
            (hash, number, text.to_string())
        })
        .collect()
}

#[test]
fn blame_isolates_views_and_attributes_exact_hashes_and_positions() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut repo = Repository::init(dir.path()).unwrap();
    let wc = repo.require_working_copy_id().unwrap();
    let file = dir.path().join("f.txt");

    fs::write(&file, "one\ntwo\nthree\n").unwrap();
    repo.add(wc, "f.txt", TrackingOptions::default()).unwrap();
    let base = record_short(&repo, "base");

    repo.create_draft_view("other", "dev").unwrap();
    repo.switch_view(wc, "other").unwrap();
    fs::write(&file, "one\ntwo only on other\nthree\n").unwrap();
    let other = record_short(&repo, "other");

    repo.switch_view(wc, "dev").unwrap();
    fs::write(&file, "zero\none\ntwo\nthree\n").unwrap();
    let insert = record_short(&repo, "insert");
    drop(repo);

    let dev_lines = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "f.txt"],
    ));
    assert_eq!(
        dev_lines,
        vec![
            (insert.clone(), 1, "zero".to_string()),
            (base.clone(), 2, "one".to_string()),
            (base.clone(), 3, "two".to_string()),
            (base.clone(), 4, "three".to_string()),
        ]
    );

    let switch = run(dir.path(), home.path(), &["view", "switch", "other"]);
    assert!(
        switch.status.success(),
        "{}",
        String::from_utf8_lossy(&switch.stderr)
    );
    // `other` is a draft view with parent `dev`, so it inherits `insert` from
    // `dev` while keeping its own edit on line 3.
    let other_lines = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "f.txt"],
    ));
    assert_eq!(
        other_lines,
        vec![
            (insert, 1, "zero".to_string()),
            (base.clone(), 2, "one".to_string()),
            (other, 3, "two only on other".to_string()),
            (base, 4, "three".to_string()),
        ]
    );
}

#[test]
fn blame_omits_unrecorded_changes_after_re_record() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let wc = repo.require_working_copy_id().unwrap();
    let file = dir.path().join("f.txt");

    fs::write(&file, "line 1\nline 2\nline 3\nline 4\n").unwrap();
    repo.add(wc, "f.txt", TrackingOptions::default()).unwrap();
    let _base = record_short(&repo, "base");

    fs::write(&file, "line 1\nline 2 x\nline 3 x\nline 4\n").unwrap();
    let first = record_short(&repo, "first");
    drop(repo);

    let unrecord = run(dir.path(), home.path(), &["unrecord"]);
    assert!(
        unrecord.status.success(),
        "{}",
        String::from_utf8_lossy(&unrecord.stderr)
    );

    let repo = Repository::open(dir.path()).unwrap();
    let again = record_short(&repo, "again");
    drop(repo);

    assert_ne!(first, again);
    let lines = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "f.txt"],
    ));
    assert_eq!(lines.len(), 4);
    assert_eq!(
        lines
            .iter()
            .map(|(_, num, text)| (*num, text.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (1, "line 1"),
            (2, "line 2 x"),
            (3, "line 3 x"),
            (4, "line 4"),
        ]
    );
    assert!(lines.iter().all(|(hash, _, _)| hash != &first));
    assert_eq!(lines[1].0, again);
    assert_eq!(lines[2].0, again);
}

#[test]
fn blame_follows_current_view_path_across_other_view_rename() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut repo = Repository::init(dir.path()).unwrap();
    let wc = repo.require_working_copy_id().unwrap();
    let file = dir.path().join("f.txt");

    fs::write(&file, "line 1\nline 2\n").unwrap();
    repo.add(wc, "f.txt", TrackingOptions::default()).unwrap();
    let base = record_short(&repo, "base");
    repo.create_draft_view("other", "dev").unwrap();
    repo.switch_view(wc, "other").unwrap();
    drop(repo);

    let mv = run(dir.path(), home.path(), &["mv", "f.txt", "g.txt"]);
    assert!(
        mv.status.success(),
        "{}",
        String::from_utf8_lossy(&mv.stderr)
    );
    let repo = Repository::open(dir.path()).unwrap();
    let _rename = record_short(&repo, "rename");
    drop(repo);

    // On `other`, `g.txt` is present and `f.txt` is absent.
    let other_g = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "g.txt"],
    ));
    assert_eq!(
        other_g,
        vec![
            (base.clone(), 1, "line 1".to_string()),
            (base.clone(), 2, "line 2".to_string()),
        ]
    );
    let other_f = run(dir.path(), home.path(), &["blame", "--short", "f.txt"]);
    assert!(!other_f.status.success());

    // Back on `dev`, `f.txt` is still present and `g.txt` does not exist.
    let switch = run(dir.path(), home.path(), &["view", "switch", "dev"]);
    assert!(
        switch.status.success(),
        "{}",
        String::from_utf8_lossy(&switch.stderr)
    );
    let dev_f = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "f.txt"],
    ));
    assert_eq!(
        dev_f,
        vec![
            (base.clone(), 1, "line 1".to_string()),
            (base, 2, "line 2".to_string()),
        ]
    );
    let dev_g = run(dir.path(), home.path(), &["blame", "--short", "g.txt"]);
    assert!(!dev_g.status.success());
}

#[test]
fn blame_isolates_sibling_views_creating_same_path() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut repo = Repository::init(dir.path()).unwrap();
    let wc = repo.require_working_copy_id().unwrap();

    fs::write(dir.path().join("seed.txt"), "seed\n").unwrap();
    repo.add(wc, "seed.txt", TrackingOptions::default())
        .unwrap();
    let _seed = record_short(&repo, "seed");

    repo.create_draft_view("a", "dev").unwrap();
    repo.create_draft_view("b", "dev").unwrap();

    repo.switch_view(wc, "a").unwrap();
    fs::write(dir.path().join("f.txt"), "from a\n").unwrap();
    repo.add(wc, "f.txt", TrackingOptions::default()).unwrap();
    let a_hash = record_short(&repo, "a_add");

    repo.switch_view(wc, "b").unwrap();
    fs::write(dir.path().join("f.txt"), "from b\n").unwrap();
    repo.add(wc, "f.txt", TrackingOptions::default()).unwrap();
    let b_hash = record_short(&repo, "b_add");
    drop(repo);

    // On `b`, `f.txt` belongs to `b`.
    let b_lines = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "f.txt"],
    ));
    assert_eq!(b_lines, vec![(b_hash, 1, "from b".to_string())]);

    // On `a`, `f.txt` belongs to `a` (even though `b` created `f.txt` later).
    let switch_a = run(dir.path(), home.path(), &["view", "switch", "a"]);
    assert!(switch_a.status.success());
    let a_lines = parse_short_blame(&run(
        dir.path(),
        home.path(),
        &["blame", "--short", "f.txt"],
    ));
    assert_eq!(a_lines, vec![(a_hash, 1, "from a".to_string())]);

    // On `dev`, `f.txt` was never created and must fail closed.
    let switch_dev = run(dir.path(), home.path(), &["view", "switch", "dev"]);
    assert!(switch_dev.status.success());
    let dev_f = run(dir.path(), home.path(), &["blame", "--short", "f.txt"]);
    assert!(!dev_f.status.success());
}

#[test]
fn blame_fails_closed_on_deleted_and_other_view_only_files() {
    let dir = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut repo = Repository::init(dir.path()).unwrap();
    let wc = repo.require_working_copy_id().unwrap();

    fs::write(dir.path().join("f.txt"), "line 1\nline 2\n").unwrap();
    repo.add(wc, "f.txt", TrackingOptions::default()).unwrap();
    let _base = record_short(&repo, "base");

    repo.create_draft_view("other", "dev").unwrap();
    repo.switch_view(wc, "other").unwrap();
    fs::write(dir.path().join("only_other.txt"), "only on other\n").unwrap();
    repo.add(wc, "only_other.txt", TrackingOptions::default())
        .unwrap();
    let _other_only = record_short(&repo, "only_other");

    repo.switch_view(wc, "dev").unwrap();
    fs::remove_file(dir.path().join("f.txt")).unwrap();
    let _del = record_short(&repo, "delete_f");
    drop(repo);

    let deleted = run(dir.path(), home.path(), &["blame", "--short", "f.txt"]);
    assert!(
        !deleted.status.success(),
        "expected deleted file to fail closed, got stdout: {}",
        String::from_utf8_lossy(&deleted.stdout)
    );

    let absent = run(
        dir.path(),
        home.path(),
        &["blame", "--short", "only_other.txt"],
    );
    assert!(
        !absent.status.success(),
        "expected other-view-only file to fail closed, got stdout: {}",
        String::from_utf8_lossy(&absent.stdout)
    );
}
