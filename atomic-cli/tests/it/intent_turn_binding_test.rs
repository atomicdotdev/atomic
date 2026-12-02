//! Authoring → work start → attestation → real hook recording. No fixture
//! supplies plan_id or manufactures a provenance graph/SessionTurn.
#![cfg(unix)]

use atomic_agent::turn::session::{ManagedRunStamp, SessionStore};
use atomic_repository::Repository;
use std::{
    fs,
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
};

struct Fixture {
    root: tempfile::TempDir,
    home: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            root: tempfile::tempdir().unwrap(),
            home: tempfile::tempdir().unwrap(),
        };
        fixture.run(&[
            "identity",
            "new",
            "tester",
            "--email",
            "tester@example.invalid",
            "--set-default",
        ]);
        fixture.run(&["init"]);
        fixture
    }

    fn root(&self) -> &Path {
        self.root.path()
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_atomic"));
        command
            .current_dir(self.root())
            .env("HOME", self.home.path())
            .env("ATOMIC_CONFIG_DIR", self.home.path().join(".atomic"))
            .env("ATOMIC_SERVICE", "local")
            .env("ATOMIC_NONINTERACTIVE", "1")
            .env_remove("ATOMIC_RPC")
            .env_remove("ATOMIC_SESSION_ID")
            .env_remove("ATOMIC_AGENT")
            .env_remove("ATOMIC_AGENT_VERSION")
            .env_remove("OPENCODE_SESSION_ID")
            .env_remove("ATOMIC_AGENT_IDENTITY");
        command
    }

    fn run(&self, args: &[&str]) -> String {
        success(self.command().args(args).output().unwrap())
    }

    fn hook(&self, session: &str, verb: &str) -> serde_json::Value {
        let mut child = self
            .command()
            .args(["agent", "hooks", "opencode", verb, "--foreground", "--json"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let payload = serde_json::json!({"session_id": session, "cwd": self.root(),
            "prompt": "Implement a greeting", "model": "test", "provider": "test",
            "response": "Implemented and tested a greeting"});
        child
            .stdin
            .take()
            .unwrap()
            .write_all(payload.to_string().as_bytes())
            .unwrap();
        let text = success(child.wait_with_output().unwrap());
        serde_json::from_str(text.lines().last().unwrap()).unwrap()
    }

    fn new_intent(&self) -> (String, String) {
        let output = self.run(&["intent", "new", "Implement a greeting"]);
        let id = output
            .lines()
            .find_map(|line| line.strip_prefix("Created intent: "))
            .unwrap()
            .to_string();
        let repo = Repository::open_readonly(self.root()).unwrap();
        let entry = repo.vault_intent_show(&id).unwrap();
        let frontmatter: serde_json::Value = serde_json::from_str(&entry.frontmatter_json).unwrap();
        (id, frontmatter["uid"].as_str().unwrap().to_string())
    }
}

fn success(output: Output) -> String {
    assert!(
        output.status.success(),
        "stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn ordinary_opencode_authoring_records_explicit_governing_intent() {
    for via_environment in [false, true] {
        let f = Fixture::new();
        let session = "ordinary-intent-session";
        f.hook(session, "session-start");
        f.hook(session, "user-prompt");
        let (id, uid) = f.new_intent();
        let path = f.root().join(format!(".vault/intents/{uid}/intent.md"));
        let scaffold = fs::read_to_string(&path).unwrap();
        let spine = scaffold.split(":::why").next().unwrap();
        fs::write(&path, format!("{spine}:::why\nMake the greeting usable.\n:::\n\n:::acceptance-criterion{{#{uid}-ac-1 status=unmet}}\nA greeting exists.\n:::\n\n:::task{{#{uid}-1 status=open criteria={uid}-ac-1}}\nImplement the greeting.\n::file-ref{{path=greeting.txt}}\n:::\n")).unwrap();
        f.run(&["vault", "sync"]);

        let mut start = f.command();
        start.args([
            "intent",
            "update",
            &id,
            "--status",
            "in_progress",
            "--turn",
            "1",
        ]);
        if via_environment {
            // Every adapter forwards its own session_id through the same
            // environment contract; the CLI does not inspect the agent name.
            start
                .env("ATOMIC_SESSION_ID", session)
                .env("ATOMIC_AGENT", "arbitrary-agent");
        } else {
            start.args(["--session-id", session]);
        }
        assert!(success(start.output().unwrap()).contains("Bound governing intent:"));

        let store = SessionStore::for_repo(f.root()).unwrap();
        assert!(store.load(session).unwrap().unwrap().managed_run.is_none());
        assert_eq!(
            store
                .turn_intent_binding(session, 1)
                .unwrap()
                .unwrap()
                .intent_uid,
            uid
        );
        // Work starts only after the durable declaration is observable.
        fs::write(f.root().join("greeting.txt"), "Hello, world!\n").unwrap();
        assert_eq!(
            fs::read_to_string(f.root().join("greeting.txt")).unwrap(),
            "Hello, world!\n"
        );
        let intent = fs::read_to_string(&path).unwrap()
            .replace("status=unmet", "status=met verifiedBy=\"greeting-test\" evidence=\"greeting.txt content asserted\"")
            .replace("status=open", "status=done");
        fs::write(&path, intent).unwrap();
        f.run(&["vault", "sync"]);
        f.run(&["intent", "attest", &id]);
        f.run(&["intent", "validate", &id]);
        f.run(&["intent", "update", &id, "--status", "needs-review"]);
        let stop = f.hook(session, "stop");
        assert_eq!(stop["recorded"], true);
        {
            let repo = Repository::open_readonly(f.root()).unwrap();
            let (_, turns) = repo.get_session_ledger(session).unwrap().unwrap();
            assert_eq!(turns.len(), 1);
            assert_eq!(turns[0].plan_id.as_deref(), Some(uid.as_str()));
            assert!(!turns[0].change_hashes.is_empty());
            let graph = repo
                .load_provenance_graph(&turns[0].provenance_hash)
                .unwrap();
            assert_eq!(graph.plan_id.as_deref(), Some(uid.as_str()));
            assert_eq!(graph.changes_explained, turns[0].change_hashes);
            let report = repo.intent_graph(&id, 1000).unwrap();
            assert!(
                !report.implementing_changes.is_empty(),
                "the projection must see the real binding"
            );
        }
        let hash = {
            let repo = Repository::open_readonly(f.root()).unwrap();
            let (_, turns) = repo.get_session_ledger(session).unwrap().unwrap();
            use atomic_core::types::Base32;
            turns[0].change_hashes[0].to_base32()
        };
        let review: serde_json::Value =
            serde_json::from_str(&f.run(&["review", "--change", &hash, "--json"])).unwrap();
        assert_eq!(review["changes"][0]["intent_context"]["status"], "recorded");
        assert_eq!(review["changes"][0]["intent_context"]["plan_id"], uid);
        // A late declaration may not repair an already recorded turn.
        assert!(store.bind_turn_intent(session, Some(1), &uid).is_err());
        f.hook(session, "user-prompt");
        assert!(store.turn_intent_binding(session, 2).unwrap().is_none());
        fs::write(f.root().join("greeting.txt"), "Hello again!\n").unwrap();
        f.hook(session, "stop");
        let repo = Repository::open_readonly(f.root()).unwrap();
        let (_, turns) = repo.get_session_ledger(session).unwrap().unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(
            turns[1].plan_id, None,
            "never inherit the prior turn's intent"
        );
    }
}

#[test]
fn agent_work_start_without_common_context_fails_before_status_mutation() {
    for agent in ["first-agent", "second-agent"] {
        let f = Fixture::new();
        let session = "not-inferred-by-recency";
        f.hook(session, "session-start");
        f.hook(session, "user-prompt");
        let (id, _) = f.new_intent();
        let output = f
            .command()
            .args(["intent", "update", &id, "--status", "in_progress"])
            .env("ATOMIC_AGENT", agent)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("no session context"));
        let repo = Repository::open_readonly(f.root()).unwrap();
        assert_eq!(
            repo.vault_manifest().unwrap().intents[&id].status,
            "backlog"
        );
        assert!(SessionStore::for_repo(f.root())
            .unwrap()
            .turn_intent_binding(session, 1)
            .unwrap()
            .is_none());
    }
}

#[test]
fn empty_or_foreign_session_context_cannot_update_status() {
    let f = Fixture::new();
    let session = "active-session";
    f.hook(session, "session-start");
    f.hook(session, "user-prompt");
    let (id, _) = f.new_intent();
    for context in ["", " ", "session-not-in-this-repository"] {
        let output = f
            .command()
            .args(["intent", "update", &id, "--status", "in_progress"])
            .env("ATOMIC_AGENT", "any-agent")
            .env("ATOMIC_SESSION_ID", context)
            .output()
            .unwrap();
        assert!(
            !output.status.success(),
            "unexpected success for {context:?}"
        );
        let repo = Repository::open_readonly(f.root()).unwrap();
        assert_eq!(
            repo.vault_manifest().unwrap().intents[&id].status,
            "backlog"
        );
    }
}

#[test]
fn explicit_session_selection_overrides_stale_ambient_context() {
    let f = Fixture::new();
    let session = "explicit-active-session";
    f.hook(session, "session-start");
    f.hook(session, "user-prompt");
    let (id, uid) = f.new_intent();
    success(
        f.command()
            .args([
                "intent",
                "update",
                &id,
                "--status",
                "in_progress",
                "--session-id",
                session,
            ])
            .env("ATOMIC_AGENT", "any-agent")
            .env("ATOMIC_SESSION_ID", "stale-ambient-session")
            .output()
            .unwrap(),
    );
    let store = SessionStore::for_repo(f.root()).unwrap();
    assert_eq!(
        store
            .turn_intent_binding(session, 1)
            .unwrap()
            .unwrap()
            .intent_uid,
        uid
    );
    assert!(store
        .turn_intent_binding("stale-ambient-session", 1)
        .unwrap()
        .is_none());
}

#[test]
fn binding_rejects_conflicts_stale_turns_and_concurrent_recording() {
    let f = Fixture::new();
    let session = "binding-guards";
    f.hook(session, "session-start");
    f.hook(session, "user-prompt");
    let (id, uid) = f.new_intent();
    let start = [
        "intent",
        "update",
        &id,
        "--status",
        "in_progress",
        "--session-id",
        session,
        "--turn",
        "1",
    ];
    f.run(&start);
    f.run(&start); // Idempotent retry.
    let store = SessionStore::for_repo(f.root()).unwrap();
    assert!(store.bind_turn_intent(session, Some(2), &uid).is_err());
    assert!(store
        .bind_turn_intent(session, Some(1), "01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .is_err());
    let lock = fs::OpenOptions::new()
        .write(true)
        .open(
            f.root()
                .join(format!(".atomic/sessions/{session}/turn-end.lock")),
        )
        .unwrap();
    fs2::FileExt::try_lock_exclusive(&lock).unwrap();
    assert!(store.bind_turn_intent(session, Some(1), &uid).is_err());
    drop(lock);
    assert_eq!(
        store
            .turn_intent_binding(session, 1)
            .unwrap()
            .unwrap()
            .intent_uid,
        uid
    );
    assert!(store.bind_turn_intent("../escape", Some(1), &uid).is_err());
}

#[test]
fn three_recorded_turns_keep_their_own_governing_intents_in_view_review() {
    let f = Fixture::new();
    let base = Repository::open_readonly(f.root())
        .unwrap()
        .current_view()
        .to_string();
    let session = "three-turn-agent-session";
    f.hook(session, "session-start");
    let mut expected = Vec::new();
    for turn in 1..=3 {
        f.hook(session, "user-prompt");
        let (id, uid) = f.new_intent();
        let path = f.root().join(format!(".vault/intents/{uid}/intent.md"));
        let scaffold = fs::read_to_string(&path).unwrap();
        let spine = scaffold.split(":::why").next().unwrap();
        fs::write(&path, format!("{spine}:::why\nDeliver greeting revision {turn}.\n:::\n:::acceptance-criterion{{#{uid}-ac-1 status=unmet}}\nGreeting revision {turn} exists.\n:::\n:::task{{#{uid}-1 status=open criteria={uid}-ac-1}}\nImplement revision {turn}.\n::file-ref{{path=greeting.txt}}\n:::\n")).unwrap();
        f.run(&["vault", "sync"]);
        let receipt = success(
            f.command()
                .args(["intent", "update", &id, "--status", "in_progress"])
                .env("ATOMIC_AGENT", "any-agent")
                .env("ATOMIC_SESSION_ID", session)
                .output()
                .unwrap(),
        );
        assert!(receipt.contains("Bound governing intent:"));
        let content = format!("Hello revision {turn}!\n");
        fs::write(f.root().join("greeting.txt"), &content).unwrap();
        assert_eq!(
            fs::read_to_string(f.root().join("greeting.txt")).unwrap(),
            content
        );
        let done = fs::read_to_string(&path)
            .unwrap()
            .replace(
                "status=unmet",
                "status=met verifiedBy=fixture evidence=content-assertion",
            )
            .replace("status=open", "status=done");
        fs::write(&path, done).unwrap();
        f.run(&["vault", "sync"]);
        f.run(&["intent", "update", &id, "--status", "needs-review"]);
        f.run(&["intent", "attest", &id]);
        assert_eq!(f.hook(session, "stop")["recorded"], true);
        expected.push(uid);
    }
    let view = Repository::open_readonly(f.root())
        .unwrap()
        .current_view()
        .to_string();
    let review: serde_json::Value =
        serde_json::from_str(&f.run(&["review", "--from", &view, "--to", &base, "--json"]))
            .unwrap();
    let changes = review["view_comparison"]["conformance"]["changes"]
        .as_array()
        .unwrap();
    assert_eq!(changes.len(), 3);
    let mut actual = Vec::new();
    for change in changes {
        assert_eq!(change["intent_context"]["status"], "recorded");
        actual.push(
            change["intent_context"]["plan_id"]
                .as_str()
                .unwrap()
                .to_string(),
        );
    }
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);
}

#[test]
fn status_and_corecorded_intent_file_do_not_invent_governance() {
    let f = Fixture::new();
    let session = "status-only-session";
    f.hook(session, "session-start");
    f.hook(session, "user-prompt");
    let (id, _) = f.new_intent();
    f.run(&["intent", "update", &id, "--status", "in_progress"]);
    fs::write(f.root().join("greeting.txt"), "Hello!\n").unwrap();
    assert_eq!(f.hook(session, "stop")["recorded"], true);
    let repo = Repository::open_readonly(f.root()).unwrap();
    let (_, turns) = repo.get_session_ledger(session).unwrap().unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].plan_id, None);
    assert_eq!(
        repo.load_provenance_graph(&turns[0].provenance_hash)
            .unwrap()
            .plan_id,
        None
    );
}

#[test]
fn managed_work_item_capture_remains_available_without_a_declaration() {
    let f = Fixture::new();
    let session = "managed-intent-session";
    f.hook(session, "session-start");
    f.hook(session, "user-prompt");
    let (_, uid) = f.new_intent();
    let store = SessionStore::for_repo(f.root()).unwrap();
    let mut state = store.load(session).unwrap().unwrap();
    state.managed_run = Some(ManagedRunStamp {
        run_id: "test-managed-run".into(),
        owner_agent: "test".into(),
        owner_session_id: "owner".into(),
        work_item_id: Some(uid.clone()),
    });
    store.save(&state).unwrap();
    assert!(store
        .bind_turn_intent(session, Some(1), "01ARZ3NDEKTSV4RRFFQ69G5FAV")
        .is_err());
    fs::write(f.root().join("greeting.txt"), "Hello!\n").unwrap();
    f.hook(session, "stop");
    let repo = Repository::open_readonly(f.root()).unwrap();
    let (_, turns) = repo.get_session_ledger(session).unwrap().unwrap();
    assert_eq!(turns[0].plan_id.as_deref(), Some(uid.as_str()));
    assert!(store.turn_intent_binding(session, 1).unwrap().is_none());
}

#[test]
fn human_approval_allows_native_insert_while_coding_session_remains_open_and_unattested() {
    let f = Fixture::new();
    let base = Repository::open_readonly(f.root())
        .unwrap()
        .current_view()
        .to_string();
    let session = "approved-open-coding-session";
    f.hook(session, "session-start");
    f.hook(session, "user-prompt");
    let (id, uid) = f.new_intent();
    let path = f.root().join(format!(".vault/intents/{uid}/intent.md"));
    let scaffold = fs::read_to_string(&path).unwrap();
    let spine = scaffold.split(":::why").next().unwrap();
    fs::write(&path, format!("{spine}:::why\nDeliver the greeting.\n:::\n:::acceptance-criterion{{#{uid}-ac-1 status=unmet}}\nThe greeting exists.\n:::\n:::task{{#{uid}-1 status=open criteria={uid}-ac-1}}\nImplement greeting.\n::file-ref{{path=greeting.rs}}\n:::\n")).unwrap();
    f.run(&["vault", "sync"]);
    success(
        f.command()
            .args(["intent", "update", &id, "--status", "in_progress"])
            .env("ATOMIC_AGENT", "any-agent")
            .env("ATOMIC_SESSION_ID", session)
            .output()
            .unwrap(),
    );
    fs::write(
        f.root().join("greeting.rs"),
        "pub fn greeting() -> &'static str { \"Hello, reviewed world!\" }\n",
    )
    .unwrap();
    let done = fs::read_to_string(&path)
        .unwrap()
        .replace(
            "status=unmet",
            "status=met verifiedBy=fixture evidence=greeting.rs",
        )
        .replace("status=open", "status=done");
    fs::write(path, done).unwrap();
    f.run(&["vault", "sync"]);
    f.run(&["intent", "update", &id, "--status", "needs-review"]);
    f.run(&["intent", "attest", &id]);
    assert_eq!(f.hook(session, "stop")["recorded"], true);
    let source = Repository::open_readonly(f.root())
        .unwrap()
        .current_view()
        .to_string();
    let review = prepare_review(&f, &id);
    f.run(&["review", "publish", &review, "--approve"]);
    let store = SessionStore::for_repo(f.root()).unwrap();
    assert!(store.load(session).unwrap().unwrap().ended_at.is_none());
    let target_before = Repository::open_readonly(f.root())
        .unwrap()
        .get_view_info(&base)
        .unwrap()
        .state;
    let preview = f.run(&["insert", "--dry-run"]);
    assert!(preview.contains("Approved content verified"), "{preview}");
    assert_eq!(
        Repository::open_readonly(f.root())
            .unwrap()
            .get_view_info(&base)
            .unwrap()
            .state,
        target_before
    );
    let inserted = f.run(&["insert", "view", &source, "--to", &base]);
    assert!(inserted.contains("Approved content verified"), "{inserted}");
    let repo = Repository::open_readonly(f.root()).unwrap();
    assert_eq!(
        repo.get_file_content_on_view("greeting.rs", &base)
            .unwrap()
            .unwrap(),
        b"pub fn greeting() -> &'static str { \"Hello, reviewed world!\" }\n"
    );
    assert!(store.load(session).unwrap().unwrap().ended_at.is_none());
    let (_, turns) = repo.get_session_ledger(session).unwrap().unwrap();
    assert_eq!(
        turns.len(),
        1,
        "review and insertion did not require a second agent turn"
    );
}

fn prepare_review(f: &Fixture, source_intent: &str) -> String {
    let opened: serde_json::Value =
        serde_json::from_str(&f.run(&["review", "publish", "--source", source_intent, "--json"]))
            .unwrap();
    let review = opened["review"]["intent"].as_str().unwrap();
    let review_path = f
        .root()
        .join(".vault")
        .join(opened["review"]["path"].as_str().unwrap());
    let mut prepared = String::new();
    for line in fs::read_to_string(&review_path).unwrap().lines() {
        let human = line.contains("-ac-approval ")
            || line.contains("-task-approval ")
            || line.contains("-ac-finding-")
            || line.contains("-task-finding-");
        let line = if line.starts_with(":::acceptance-criterion") && !human {
            line.replace(
                "status=unmet",
                "status=met verifiedBy=fixture evidence=assessed-retained-report",
            )
        } else if line.starts_with("::review-card{") {
            line.replace("outcome=pending", "outcome=met rationale=\"Inspected this exact criterion against recorded source\" evidence=\"retained greeting source and card\"")
        } else if line.starts_with(":::task") && !human {
            line.replace("status=open", "status=done")
        } else {
            line.to_string()
        };
        prepared.push_str(&line);
        prepared.push('\n');
    }
    fs::write(review_path, prepared).unwrap();
    f.run(&["vault", "sync"]);
    review.to_string()
}

#[test]
fn human_only_review_approval_and_native_insertion_create_no_agent_session() {
    let f = Fixture::new();
    let base = Repository::open_readonly(f.root())
        .unwrap()
        .current_view()
        .to_string();
    f.run(&["view", "create", "human-work", "--draft", "--parent", &base]);
    f.run(&["view", "switch", "human-work"]);
    let (id, uid) = f.new_intent();
    let path = f.root().join(format!(".vault/intents/{uid}/intent.md"));
    let scaffold = fs::read_to_string(&path).unwrap();
    let spine = scaffold.split(":::why").next().unwrap();
    fs::write(&path, format!("{spine}:::why\nHuman-authored greeting.\n:::\n:::acceptance-criterion{{#{uid}-ac-1 status=unmet}}\nThe greeting exists.\n:::\n:::task{{#{uid}-1 status=open criteria={uid}-ac-1}}\nImplement greeting.\n:::\n")).unwrap();
    f.run(&["vault", "sync"]);
    f.run(&["intent", "update", &id, "--status", "in_progress"]);
    fs::write(
        f.root().join("greeting.rs"),
        "pub fn greeting() -> &'static str { \"Human-reviewed greeting.\" }\n",
    )
    .unwrap();
    let done = fs::read_to_string(&path)
        .unwrap()
        .replace(
            "status=unmet",
            "status=met verifiedBy=fixture evidence=greeting.rs",
        )
        .replace("status=open", "status=done");
    fs::write(path, done).unwrap();
    f.run(&["vault", "sync"]);
    f.run(&["intent", "update", &id, "--status", "needs-review"]);
    f.run(&["intent", "attest", &id]);
    f.run(&["add", "greeting.rs"]);
    f.run(&["record", "--all", "-m", "Human-authored change"]);
    assert!(!f.root().join(".atomic/sessions").exists());
    let review = prepare_review(&f, &id);
    f.run(&["review", "publish", &review, "--approve"]);
    let inserted = f.run(&["insert", "view", "human-work", "--to", &base]);
    assert!(inserted.contains("Approved content verified"), "{inserted}");
    assert!(!f.root().join(".atomic/sessions").exists());
    let repo = Repository::open_readonly(f.root()).unwrap();
    assert_eq!(
        repo.get_file_content_on_view("greeting.rs", &base)
            .unwrap()
            .unwrap(),
        b"pub fn greeting() -> &'static str { \"Human-reviewed greeting.\" }\n"
    );
}
