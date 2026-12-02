#![cfg(unix)]
//! Real CLI boundaries: an agent that runs a plain `git commit` inside a
//! managed session on a shim-enabled repository.
//!
//! The session view is a Draft, so Git sits on a detached HEAD at the view's
//! projection commit. When the commit holds exactly the turn's work (verified
//! commit-time capture, no worktree remainder, and the same paths the turn
//! would record) the turn records it as the agent's change and the commit
//! becomes the view's projection. Anything less exact keeps the durable
//! refusal and records nothing, so `atomic git shim reconcile` can still
//! import the commit.
use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output, Stdio},
};

const SESSION: &str = "commit-agent";
const GIT_AUTHOR: &str = "Bridge Test";

struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    /// A Git repository with one commit on `main`, imported into Atomic with
    /// the shim enabled and reconciled (HEAD attached to `main`).
    fn new() -> Self {
        Self::with_base_files(&[])
    }

    /// [`Fixture::new`] with more files in the base commit.
    fn with_base_files(files: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Self { dir };
        fixture.git(&["init", "-q", "-b", "main"]);
        fs::write(fixture.root().join("tracked.txt"), b"base\n").unwrap();
        fixture.git(&["add", "tracked.txt"]);
        for (path, content) in files {
            fixture.write(path, content);
            fixture.git(&["add", path]);
        }
        fixture.git(&["commit", "-q", "-m", "base"]);
        fixture.atomic(&["git", "import", "--no-vault"]);
        let key = fixture.root().join(".atomic/test-binding.key");
        fs::write(&key, "11".repeat(32)).unwrap();
        fixture.atomic(&[
            "git",
            "shim",
            "enable",
            "--no-refspecs",
            "--binding-key-file",
            key.to_str().unwrap(),
        ]);
        fixture.atomic(&["git", "shim", "reconcile"]);
        assert!(
            fixture.root().join(".git/hooks/pre-commit").exists(),
            "shim enable installs the commit-time capture dispatcher"
        );
        fixture
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn with_env(&self, mut command: Command) -> Command {
        command
            .current_dir(self.root())
            .env("ATOMIC_SERVICE", "local")
            .env("ATOMIC_CONFIG_DIR", self.root().join(".git/test-config"))
            .env("ATOMIC_NONINTERACTIVE", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", GIT_AUTHOR)
            .env("GIT_AUTHOR_EMAIL", "bridge@example.invalid")
            .env("GIT_COMMITTER_NAME", GIT_AUTHOR)
            .env("GIT_COMMITTER_EMAIL", "bridge@example.invalid");
        command
    }

    fn atomic_output(&self, args: &[&str]) -> Output {
        self.with_env(Command::new(env!("CARGO_BIN_EXE_atomic")))
            .args(args)
            .output()
            .unwrap()
    }

    fn atomic(&self, args: &[&str]) -> String {
        let out = self.atomic_output(args);
        assert!(out.status.success(), "atomic {args:?}: {}", combined(&out));
        String::from_utf8(out.stdout).unwrap()
    }

    /// Run the real `git` binary, so the shim's hook dispatchers fire.
    fn git(&self, args: &[&str]) -> String {
        let out = self
            .with_env(Command::new("git"))
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {}", combined(&out));
        String::from_utf8(out.stdout).unwrap().trim().to_string()
    }

    /// Run one agent hook, optionally with extra environment (failpoints).
    fn hook_output_with(&self, verb: &str, env: &[(&str, &str)]) -> Output {
        let payload = serde_json::json!({"session_id": SESSION, "cwd": self.root(),
            "prompt": "Fix the tracked file and commit it", "model": "test", "provider": "test",
            "response": "Committed the fix", "turn_duration_ms": 10});
        let mut command = self.with_env(Command::new(env!("CARGO_BIN_EXE_atomic")));
        for (name, value) in env {
            command.env(name, value);
        }
        let mut child = command
            .args(["agent", "hooks", "opencode", verb, "--foreground", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn hook_output(&self, verb: &str) -> Output {
        self.hook_output_with(verb, &[])
    }

    fn hook(&self, verb: &str) -> Output {
        let out = self.hook_output(verb);
        assert!(out.status.success(), "hook {verb}: {}", combined(&out));
        out
    }

    /// Start the session and open a turn. Returns the session's Draft view.
    fn start_turn(&self) -> String {
        self.hook("session-start");
        self.hook("user-prompt");
        let view = fs::read_to_string(self.root().join(".atomic/current_view")).unwrap();
        view.trim().to_string()
    }

    fn write(&self, path: &str, content: &str) {
        let full = self.root().join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, content).unwrap();
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn head_is_detached(&self) -> bool {
        !self
            .with_env(Command::new("git"))
            .args(["symbolic-ref", "-q", "HEAD"])
            .output()
            .unwrap()
            .status
            .success()
    }

    fn view_ref(&self, view: &str) -> String {
        self.git(&["rev-parse", &format!("refs/atomic/views/{view}")])
    }

    fn session_json(&self) -> serde_json::Value {
        let path = self.root().join(format!(".atomic/sessions/{SESSION}.json"));
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    /// The change hashes the session recorded so far.
    fn recorded_hashes(&self) -> Vec<String> {
        self.session_json()["recorded_change_hashes"]
            .as_array()
            .map(|hashes| {
                hashes
                    .iter()
                    .filter_map(|hash| hash.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Delete the session's commit-time captures: the evidence that binds
    /// a commit to a turn.
    #[cfg(feature = "adoption-test-injection")]
    fn remove_captures(&self) {
        let captures = self
            .root()
            .join(format!(".atomic/sessions/{SESSION}/captures"));
        fs::remove_dir_all(captures).unwrap();
    }

    fn session_is_incomplete(&self) -> bool {
        !self.session_json()["status"]["incomplete"].is_null()
    }

    fn is_anchored(&self) -> bool {
        self.atomic_output(&["status", "--short"]).status.success()
    }

    /// End the turn expecting the durable refusal: the hook fails, nothing is
    /// recorded, the session is marked incomplete and Git is left untouched.
    fn assert_stop_refuses(&self, expected_head: &str) {
        let stop = self.hook_output("stop");
        assert!(!stop.status.success(), "must refuse: {}", combined(&stop));
        let result = hook_json(&stop);
        assert_eq!(result["recorded"], false, "{result}");
        assert!(!result["incomplete"].is_null(), "{result}");
        assert!(self.recorded_hashes().is_empty(), "nothing is recorded");
        assert!(self.session_is_incomplete(), "the refusal is durable");
        assert_eq!(
            self.head(),
            expected_head,
            "Git is left as the agent left it"
        );
    }

    /// After a refusal the commit is still plain Git work that reconcile
    /// imports, exactly as before any commit was ever absorbed.
    fn assert_reconcile_imports(&self) {
        let out = self.atomic(&["git", "shim", "reconcile"]);
        assert!(!out.contains("Adopted Git HEAD"), "{out}");
        assert!(self.is_anchored(), "reconcile re-anchors the workspace");
        self.atomic(&["git", "shim", "verify"]);
    }
}

fn combined(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// The last JSON document a `--json` hook printed on stdout.
fn hook_json(out: &Output) -> serde_json::Value {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .unwrap_or_else(|| panic!("no JSON hook result in: {stdout}"));
    serde_json::from_str(line).unwrap()
}

// ---------------------------------------------------------------------------
// The exact case: the commit is absorbed into the turn.
// ---------------------------------------------------------------------------

#[test]
fn agent_git_commit_is_recorded_as_the_agents_turn() {
    let f = Fixture::new();
    let view = f.start_turn();
    assert!(f.head_is_detached(), "a session view is a detached Draft");

    f.write("tracked.txt", "agent fix\n");
    f.git(&["commit", "-q", "-am", "fix: the agent's own commit"]);
    let agent_commit = f.head();

    let stop = f.hook("stop");
    let result = hook_json(&stop);
    assert_eq!(result["recorded"], true, "the turn is recorded: {result}");
    assert!(result["incomplete"].is_null(), "no refusal: {result}");
    let change = result["change_hash"].as_str().unwrap().to_string();

    // Git keeps the agent's commit: it is the view's projection now.
    assert_eq!(f.head(), agent_commit, "HEAD stays on the agent's commit");
    assert!(f.head_is_detached());
    assert_eq!(f.view_ref(&view), agent_commit);
    assert_eq!(
        f.git(&["log", "-1", "--format=%s"]),
        "fix: the agent's own commit"
    );
    assert!(
        f.git(&["for-each-ref", "refs/atomic/wip"]).is_empty(),
        "an absorbed commit leaves no refusal evidence behind"
    );

    // Atomic is anchored again and agrees with Git.
    assert!(f.atomic(&["status", "--short"]).trim().is_empty());
    f.atomic(&["git", "shim", "verify"]);

    // The one recorded change is the session's, not the Git author's.
    assert_eq!(f.recorded_hashes(), vec![change.clone()]);
    assert!(!f.session_is_incomplete());
    let log = f.atomic(&["log"]);
    assert!(log.contains(&change[..12]), "{log}");
    assert!(
        !log.contains(GIT_AUTHOR),
        "the recorded change must not be attributed to the Git author: {log}"
    );
}

#[test]
fn a_staged_then_committed_change_is_absorbed_like_commit_all() {
    // `git add` + `git commit` commits from the primary index; `git commit
    // -a` (the other tests) commits from a temporary one. Both are exact,
    // including new files, nested paths and a deletion.
    let f = Fixture::new();
    f.write("old.txt", "to be deleted\n");
    f.git(&["add", "old.txt"]);
    f.git(&["commit", "-q", "-m", "second base file"]);
    f.atomic(&["git", "shim", "reconcile"]);

    f.start_turn();
    f.write("tracked.txt", "agent fix\n");
    f.write("src/nested/added.txt", "new file\n");
    fs::remove_file(f.root().join("old.txt")).unwrap();
    f.git(&["add", "-A"]);
    f.git(&["commit", "-q", "-m", "fix: staged then committed"]);
    let agent_commit = f.head();

    let stop = f.hook("stop");
    assert_eq!(hook_json(&stop)["recorded"], true);
    assert_eq!(f.head(), agent_commit);
    assert!(f.atomic(&["status", "--short"]).trim().is_empty());
    f.atomic(&["git", "shim", "verify"]);
}

#[test]
fn the_session_keeps_working_after_an_absorbed_commit() {
    let f = Fixture::new();
    let view = f.start_turn();
    f.write("tracked.txt", "agent fix\n");
    f.git(&["commit", "-q", "-am", "fix: first"]);
    let agent_commit = f.head();
    f.hook("stop");

    // A later turn that does not commit records and projects as usual, on
    // top of the adopted commit.
    f.hook("user-prompt");
    f.write("tracked.txt", "agent fix\nsecond turn\n");
    let stop = f.hook("stop");
    assert_eq!(hook_json(&stop)["recorded"], true);
    assert_eq!(
        f.git(&["rev-parse", "HEAD^"]),
        agent_commit,
        "the next projection builds on the adopted commit"
    );

    // A third turn commits again: absorbed on top of that projection.
    f.hook("user-prompt");
    f.write("tracked.txt", "agent fix\nsecond turn\nthird turn\n");
    f.git(&["commit", "-q", "-am", "fix: third"]);
    let third = f.head();
    let stop = f.hook("stop");
    assert_eq!(hook_json(&stop)["recorded"], true);
    assert_eq!(f.head(), third);
    assert_eq!(f.view_ref(&view), third);
    assert_eq!(f.recorded_hashes().len(), 3);
    assert!(f.atomic(&["status", "--short"]).trim().is_empty());
    f.atomic(&["git", "shim", "verify"]);

    // The view can be published to a branch that carries both agent commits.
    f.atomic(&["git", "shim", "publish", &view, "--branch", "agent-fix"]);
    let published = f.git(&["log", "--format=%s", "agent-fix"]);
    assert!(published.contains("fix: first"), "{published}");
    assert!(published.contains("fix: third"), "{published}");

    // Ending the session succeeds and leaves an attestation.
    f.hook("session-end");
    let session = f.session_json();
    assert_eq!(session["status"], "ended", "{session}");
    assert!(!session["last_attestation"].is_null(), "{session}");
}

// ---------------------------------------------------------------------------
// Anything less exact keeps the durable refusal and records nothing.
// ---------------------------------------------------------------------------

#[test]
fn a_commit_with_uncommitted_remainder_keeps_the_durable_refusal() {
    let f = Fixture::new();
    f.start_turn();
    f.write("tracked.txt", "committed part\n");
    f.git(&["commit", "-q", "-am", "partial"]);
    let agent_commit = f.head();
    f.write("tracked.txt", "committed part\nuncommitted remainder\n");

    f.assert_stop_refuses(&agent_commit);
    assert_eq!(
        fs::read(f.root().join("tracked.txt")).unwrap(),
        b"committed part\nuncommitted remainder\n",
        "no byte is lost"
    );
}

#[test]
fn a_commit_without_the_shim_capture_hook_keeps_the_durable_refusal() {
    let f = Fixture::new();
    f.start_turn();
    // Without the pre-commit dispatcher there is no commit-time capture, so
    // nothing proves the commit formed inside this turn.
    fs::remove_file(f.root().join(".git/hooks/pre-commit")).unwrap();
    f.write("tracked.txt", "agent fix\n");
    f.git(&["commit", "-q", "-am", "uncaptured"]);

    f.assert_stop_refuses(&f.head());
    f.assert_reconcile_imports();
}

#[test]
fn two_commits_in_one_turn_keep_the_durable_refusal() {
    // Each capture binds one commit to the HEAD it formed on. Only the latest
    // attempt is verified, against the turn's starting HEAD, so a chain of
    // commits is not proven exact and stays refused (not absorbed, not lost).
    let f = Fixture::new();
    f.start_turn();
    f.write("tracked.txt", "step one\n");
    f.git(&["commit", "-q", "-am", "step one"]);
    f.write("added.txt", "step two\n");
    f.git(&["add", "added.txt"]);
    f.git(&["commit", "-q", "-m", "step two"]);

    f.assert_stop_refuses(&f.head());
    assert_eq!(f.git(&["log", "--format=%s", "-2"]), "step two\nstep one");
    f.assert_reconcile_imports();
}

#[test]
fn a_commit_with_a_path_the_turn_would_not_record_keeps_the_durable_refusal() {
    // The turn recorder never auto-adds dot-prefixed paths or build outputs.
    // A commit that contains one is not the turn's exact content: absorbing
    // it would record only part of the commit and leave both sides moved.
    for skipped in [".gitignore", ".github/workflows/ci.yml", "build/output.txt"] {
        let f = Fixture::new();
        f.start_turn();
        f.write("tracked.txt", "agent fix\n");
        f.write(skipped, "generated\n");
        f.git(&["add", "-A"]);
        f.git(&["commit", "-q", "-m", "fix plus a path Atomic skips"]);

        f.assert_stop_refuses(&f.head());
        // The old, recoverable state: Git moved alone, reconcile imports it.
        f.assert_reconcile_imports();
        assert!(f.root().join(skipped).exists(), "{skipped} is kept");
    }
}

#[test]
fn a_commit_with_an_executable_file_keeps_the_durable_refusal() {
    let f = Fixture::new();
    f.start_turn();
    f.write("run.sh", "#!/bin/sh\necho ok\n");
    fs::set_permissions(f.root().join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
    f.git(&["add", "run.sh"]);
    f.git(&["commit", "-q", "-m", "add a script"]);

    f.assert_stop_refuses(&f.head());
}

#[test]
fn a_commit_that_replaces_a_file_with_a_directory_keeps_the_durable_refusal() {
    // One Atomic change does not record a directory in place of a file: the
    // turn would record the removal and lose what the commit adds under it.
    let f = Fixture::new();
    f.start_turn();
    fs::remove_file(f.root().join("tracked.txt")).unwrap();
    f.write("tracked.txt/inner.txt", "now a directory\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-q", "-m", "file becomes a directory"]);

    f.assert_stop_refuses(&f.head());
    f.assert_reconcile_imports();
}

#[test]
fn a_commit_that_replaces_a_directory_with_a_file_keeps_the_durable_refusal() {
    let f = Fixture::with_base_files(&[("docs/guide.txt", "guide\n")]);
    f.start_turn();
    fs::remove_dir_all(f.root().join("docs")).unwrap();
    f.write("docs", "now a file\n");
    f.git(&["add", "-A"]);
    f.git(&["commit", "-q", "-m", "directory becomes a file"]);

    f.assert_stop_refuses(&f.head());
    f.assert_reconcile_imports();
}

#[test]
fn an_amended_commit_keeps_the_durable_refusal() {
    // Amending rewrites the view's projection commit instead of building on
    // it: HEAD is no longer a child of the turn's starting HEAD.
    let f = Fixture::new();
    f.start_turn();
    f.write("tracked.txt", "amended into the base\n");
    f.git(&["commit", "-q", "-a", "--amend", "-m", "rewritten base"]);

    f.assert_stop_refuses(&f.head());
}

#[test]
fn a_commit_on_a_new_branch_keeps_the_durable_refusal() {
    let f = Fixture::new();
    f.start_turn();
    f.git(&["switch", "-q", "-c", "agent-branch"]);
    f.write("tracked.txt", "agent fix\n");
    f.git(&["commit", "-q", "-am", "fix on a branch"]);
    assert!(!f.head_is_detached());

    f.assert_stop_refuses(&f.head());
}

#[test]
fn an_empty_commit_records_nothing() {
    let f = Fixture::new();
    f.start_turn();
    f.git(&["commit", "-q", "--allow-empty", "-m", "nothing changed"]);

    let stop = f.hook_output("stop");
    assert_eq!(hook_json(&stop)["recorded"], false, "{}", combined(&stop));
    assert!(f.recorded_hashes().is_empty());
}

// ---------------------------------------------------------------------------
// A commit made outside any turn, and interrupted adoptions.
// ---------------------------------------------------------------------------

#[test]
fn reconcile_does_not_adopt_a_commit_git_made_alone() {
    // Adoption needs both sides at the same content. A commit made outside
    // any turn moves Git alone, so reconcile imports it as before.
    let f = Fixture::new();
    f.start_turn();
    f.write("tracked.txt", "agent fix\n");
    f.git(&["commit", "-q", "-am", "fix: absorbed"]);
    f.hook("stop");
    f.write("tracked.txt", "agent fix\nforeign edit\n");
    f.git(&["commit", "-q", "-am", "foreign"]);
    let foreign = f.head();

    f.assert_reconcile_imports();
    assert_eq!(f.head(), foreign);
}

#[test]
fn reconcile_does_not_import_an_absorbed_commit_again() {
    // An absorbed commit carries no Atomic trailer and no import marker, but
    // the checkpoint names it as the view's projection. A later import walks
    // through it: only the commits Git made alone are imported, and the
    // agent's change is not doubled by a Git-authored copy.
    let f = Fixture::new();
    f.start_turn();
    f.write("tracked.txt", "agent fix\n");
    f.git(&["commit", "-q", "-am", "fix: absorbed"]);
    f.hook("stop");
    f.hook("user-prompt");
    f.write("tracked.txt", "agent fix\nstep one\n");
    f.git(&["commit", "-q", "-am", "step one"]);
    f.write("tracked.txt", "agent fix\nstep one\nstep two\n");
    f.git(&["commit", "-q", "-am", "step two"]);
    let refused = f.hook_output("stop");
    assert!(!refused.status.success(), "{}", combined(&refused));

    let reconciled = f.atomic(&["git", "shim", "reconcile"]);
    assert!(reconciled.contains("Imported 2 changes"), "{reconciled}");
    assert_eq!(f.recorded_hashes().len(), 1, "the absorbed turn is kept");
    assert!(f.is_anchored());
    f.atomic(&["git", "shim", "verify"]);
}

// The crash-injection seam is compiled only with the opt-in
// `adoption-test-injection` feature; shipping builds ignore the variable.
#[cfg(feature = "adoption-test-injection")]
mod interrupted {
    use super::*;

    /// Record the turn, then die before its commit is adopted.
    fn interrupt_adoption(f: &Fixture) -> (String, String) {
        let view = f.start_turn();
        f.write("tracked.txt", "agent fix\n");
        f.git(&["commit", "-q", "-am", "fix: interrupted"]);
        let agent_commit = f.head();
        let interrupted = f.hook_output_with("stop", &[("ATOMIC_FAIL_PROJECTION_BEFORE_REF", "1")]);
        assert!(!interrupted.status.success(), "{}", combined(&interrupted));
        assert_eq!(f.recorded_hashes().len(), 1, "the content was recorded");
        assert!(!f.is_anchored(), "unanchored until the commit is adopted");
        assert_eq!(f.head(), agent_commit);
        (view, agent_commit)
    }

    #[test]
    fn an_interrupted_adoption_is_recovered_by_reconcile() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_adoption(&f);

        // Both sides moved to the same content: reconcile adopts the commit.
        let reconciled = f.atomic(&["git", "shim", "reconcile"]);
        assert!(reconciled.contains("Adopted Git HEAD"), "{reconciled}");
        assert_eq!(f.head(), agent_commit);
        assert_eq!(f.view_ref(&view), agent_commit);
        assert!(f.atomic(&["status", "--short"]).trim().is_empty());
        f.atomic(&["git", "shim", "verify"]);
        assert!(!f.session_is_incomplete());
    }

    #[test]
    fn an_interrupted_adoption_is_completed_by_the_next_turn() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_adoption(&f);

        // No manual step: the next turn start completes the adoption.
        f.hook("user-prompt");
        assert_eq!(f.view_ref(&view), agent_commit);
        assert!(f.is_anchored());
        f.write("tracked.txt", "agent fix\nnext turn\n");
        let stop = f.hook("stop");
        assert_eq!(hook_json(&stop)["recorded"], true);
        assert_eq!(f.git(&["rev-parse", "HEAD^"]), agent_commit);
        assert_eq!(f.recorded_hashes().len(), 2);
        assert!(!f.session_is_incomplete());
        f.atomic(&["git", "shim", "verify"]);
    }

    #[test]
    fn an_interrupted_adoption_is_completed_by_the_session_end() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_adoption(&f);

        f.hook("session-end");
        assert_eq!(f.view_ref(&view), agent_commit);
        let session = f.session_json();
        assert_eq!(session["status"], "ended", "{session}");
        assert!(!session["last_attestation"].is_null(), "{session}");
    }

    #[test]
    fn an_interrupted_adoption_without_its_capture_is_not_adopted() {
        // The recorded turn alone is not enough: the commit-time capture
        // must still authenticate the commit. Without it Git HEAD is an
        // unexplained commit that merely has the view's content.
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_adoption(&f);
        f.remove_captures();

        let reconciled = f.atomic_output(&["git", "shim", "reconcile"]);
        assert!(!reconciled.status.success(), "{}", combined(&reconciled));
        assert_ne!(f.view_ref(&view), agent_commit, "nothing is adopted");
        assert_eq!(f.head(), agent_commit);
    }

    /// Record the turn, then die before the session is saved with it: the
    /// change is in the session view, the session still has the turn open.
    fn interrupt_after_record(f: &Fixture) -> (String, String) {
        let view = f.start_turn();
        f.write("tracked.txt", "agent fix\n");
        f.git(&["commit", "-q", "-am", "fix: interrupted"]);
        let agent_commit = f.head();
        let interrupted = f.hook_output_with("stop", &[("ATOMIC_FAIL_TURN_END_AFTER_RECORD", "1")]);
        assert!(!interrupted.status.success(), "{}", combined(&interrupted));
        assert!(f.recorded_hashes().is_empty(), "the session was not saved");
        assert!(!f.session_is_incomplete());
        assert!(!f.is_anchored(), "unanchored until the commit is adopted");
        assert_eq!(f.head(), agent_commit);
        (view, agent_commit)
    }

    /// The interrupted turn is finished: its change is the session's, its
    /// commit is the view's projection, and nothing is left to repair.
    fn assert_turn_finished(f: &Fixture, view: &str, agent_commit: &str) {
        assert_eq!(f.recorded_hashes().len(), 1, "the turn keeps its change");
        assert_eq!(f.head(), agent_commit);
        assert_eq!(f.view_ref(view), agent_commit);
        assert!(!f.session_is_incomplete());
        assert!(f.atomic(&["status", "--short"]).trim().is_empty());
        f.atomic(&["git", "shim", "verify"]);
    }

    #[test]
    fn a_turn_interrupted_after_its_record_is_finished_by_a_retried_stop() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_after_record(&f);

        let stop = f.hook("stop");
        assert_eq!(hook_json(&stop)["recorded"], true, "{}", combined(&stop));
        assert_turn_finished(&f, &view, &agent_commit);
    }

    #[test]
    fn a_turn_interrupted_after_its_record_is_finished_by_the_session_end() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_after_record(&f);

        f.hook("session-end");
        assert_turn_finished(&f, &view, &agent_commit);
        let session = f.session_json();
        assert_eq!(session["status"], "ended", "{session}");
        assert!(!session["last_attestation"].is_null(), "{session}");
    }

    #[test]
    fn a_turn_interrupted_after_its_record_is_recovered_by_reconcile() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_after_record(&f);

        let reconciled = f.atomic(&["git", "shim", "reconcile"]);
        assert!(reconciled.contains("Adopted Git HEAD"), "{reconciled}");
        assert_eq!(f.view_ref(&view), agent_commit);
        // The turn itself is still open; its own end finishes it.
        f.hook("stop");
        assert_turn_finished(&f, &view, &agent_commit);
    }

    #[test]
    fn a_turn_interrupted_after_its_record_does_not_block_the_next_turn() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_after_record(&f);

        // No manual step: the next prompt adopts the commit and goes on.
        f.hook("user-prompt");
        assert_eq!(f.view_ref(&view), agent_commit);
        assert!(f.is_anchored());
        f.write("tracked.txt", "agent fix\nnext turn\n");
        f.git(&["commit", "-q", "-am", "next turn"]);
        let stop = f.hook("stop");
        assert_eq!(hook_json(&stop)["recorded"], true, "{}", combined(&stop));
        assert_eq!(f.git(&["rev-parse", "HEAD^"]), agent_commit);
        assert!(!f.session_is_incomplete());
        f.atomic(&["git", "shim", "verify"]);
    }

    #[test]
    fn a_turn_interrupted_after_its_record_is_not_adopted_without_its_capture() {
        let f = Fixture::new();
        let (view, agent_commit) = interrupt_after_record(&f);
        f.remove_captures();

        let reconciled = f.atomic_output(&["git", "shim", "reconcile"]);
        assert!(!reconciled.status.success(), "{}", combined(&reconciled));
        assert_ne!(f.view_ref(&view), agent_commit, "nothing is adopted");
        assert_eq!(f.head(), agent_commit);
    }
}
