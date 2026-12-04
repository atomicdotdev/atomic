//! State-only view review and read-only compatibility with signed legacy decisions.
use atomic_canonical::review_decision::{self, Disposition, ReviewDecision, ReviewEvaluation};
use atomic_core::{change::ChangeHeader, types::Hash};
use atomic_identity::{Identity, IdentityStore, KeyPair};
use atomic_repository::{RecordOptions, Repository, TrackingOptions};
use serde_json::{json, Value};
use std::process::{Command, Output};

struct Fixture {
    root: tempfile::TempDir,
    global: tempfile::TempDir,
    base: String,
}

impl Fixture {
    fn new(callers: usize) -> Self {
        let root = tempfile::tempdir().unwrap();
        let global = tempfile::tempdir().unwrap();
        let mut repo = Repository::init(root.path()).unwrap();
        repo.init_vault().unwrap();
        let base = repo.current_view().to_owned();
        let wc = repo.require_working_copy_id().unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        std::fs::write(
            root.path().join("src/lib.rs"),
            "mod consumers;\npub fn work(a:i32) {}\n",
        )
        .unwrap();
        std::fs::write(
            root.path().join("src/consumers.rs"),
            (0..callers)
                .map(|index| format!("pub fn consumer_{index}() {{ crate::work(1); }}\n"))
                .collect::<String>(),
        )
        .unwrap();
        repo.add(wc, "src", TrackingOptions::default()).unwrap();
        repo.add(wc, ".vault", TrackingOptions::default()).unwrap();
        record(&repo);
        repo.create_draft_view("draft", &base).unwrap();
        repo.switch_view(wc, "draft").unwrap();
        std::fs::write(
            root.path().join("src/lib.rs"),
            "mod consumers;\npub fn work(a:i32,b:i32) { todo!(); }\n",
        )
        .unwrap();
        record(&repo);
        Self { root, global, base }
    }

    fn run(&self, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_atomic"))
            .current_dir(self.root.path())
            .env("ATOMIC_CONFIG_DIR", self.global.path())
            .env("ATOMIC_SERVICE", "local")
            .env("PATH", self.global.path().join("no-executables"))
            .env("ATOMIC_SESSION_ID", "../must-not-be-used")
            .env_remove("OPENAI_API_KEY")
            .env_remove("ANTHROPIC_API_KEY")
            .env_remove("GITHUB_TOKEN")
            .args(args)
            .output()
            .unwrap()
    }

    fn json(&self, args: &[&str]) -> Value {
        let output = self.run(args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    }

    /// Synthetic historical artifact producer, deliberately not a CLI workflow.
    /// Exercises the retained wire format and insertion verification unchanged.
    fn retain_historical_decision(&self, not_ready: bool) -> (ReviewDecision, Identity) {
        let pair = KeyPair::generate();
        let identity = Identity::new("historical-reviewer", &pair);
        let mut store = IdentityStore::open(&self.global.path().join("identities")).unwrap();
        store.save_with_keypair(&identity, &pair, None).unwrap();
        store.set_default(&identity.id).unwrap();
        let repo = Repository::open(self.root.path()).unwrap();
        let path = repo.dot_dir().join("config.toml");
        let mut config = atomic_config::RepoConfig::load(&path).unwrap();
        config.git.trust.signers = vec![atomic_canonical::did::did_for_public_key(
            &identity.public_key,
        )];
        config.save(&path).unwrap();
        drop(repo);
        let mut report = review_decision::normalize_report(
            self.json(&["review", "--from", "draft", "--to", &self.base, "--json"]),
        );
        let repo = Repository::open(self.root.path()).unwrap();
        let scope = repo
            .review_decision_scope("draft", &self.base, &report)
            .unwrap();
        let gate = repo.review_decision_preflight(&scope).unwrap();
        report["publication_gate"] = json!({"allowed":gate.allowed(),"checked":gate.checked,"managed_changes":gate.managed_changes,"blocks":gate.blocks.iter().map(ToString::to_string).collect::<Vec<_>>(),"limitations":gate.limitations,"retrospective_reviews":[]});
        let issues = review_decision::issues(&report).unwrap();
        let mut evaluation =
            serde_json::to_value(ReviewEvaluation::template(&scope, &report, &issues)).unwrap();
        for pass in evaluation["passes"].as_array_mut().unwrap() {
            pass["evaluated"] = json!(true);
            pass["rationale"] =
                json!("Historical fixture explicitly evaluated this pass and its limitations");
            for issue in pass["accepted_degradations"].as_array_mut().unwrap() {
                issue["rationale"] =
                    json!("Historical bounded rollout acceptance with required follow-up");
            }
        }
        if not_ready {
            evaluation["passes"][0]["disposition"] = json!("not_ready");
            evaluation["passes"][0]["accepted_degradations"] = json!([]);
        }
        let evaluation: ReviewEvaluation = serde_json::from_value(evaluation).unwrap();
        evaluation.validate(&scope, &report, &issues).unwrap();
        let decision = ReviewDecision {
            schema: review_decision::SCHEMA.into(),
            reviewed_at: chrono::Utc::now().to_rfc3339(),
            scope,
            report_hash: review_decision::report_hash(&report),
            report,
            readiness: if issues.is_empty() {
                Disposition::Ready
            } else {
                Disposition::NotReady
            },
            issues,
            evaluation,
            independent_approval: false,
            attributed_to: atomic_canonical::did::did_for_public_key(&identity.public_key),
            public_key: identity.public_key.to_base32(),
            supersedes: vec![],
            content_hash: None,
            proof: None,
        };
        let signed = atomic_canonical::proof::attest_value(decision.value(), &identity, &pair);
        let decision = ReviewDecision::parse(&serde_json::to_vec(&signed).unwrap()).unwrap();
        repo.record_review_decision(&decision).unwrap();
        (decision, identity)
    }
}

fn record(repo: &Repository) -> Hash {
    *repo
        .record(
            repo.require_working_copy_id().unwrap(),
            ChangeHeader::new("historical review fixture"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true)
                .enrich_kg(false),
        )
        .unwrap()
        .hash()
}

#[test]
fn view_validation_is_read_only_retains_all_analysis_and_needs_no_approval() {
    let f = Fixture::new(137);
    let repo = Repository::open_readonly(f.root.path()).unwrap();
    let database = repo.dot_dir().join("atomic.redb");
    drop(repo);
    let before = std::fs::read(&database).unwrap();
    let report = f.json(&["review", "--from", "draft", "--to", &f.base, "--json"]);
    assert_eq!(std::fs::read(&database).unwrap(), before);
    assert_eq!(
        report["graph"]["risk"]["impact"][0]["issues"]
            .as_array()
            .unwrap()
            .len(),
        137
    );
    assert!(report["view_comparison"]["conformance"]["approved_reviews"].is_object());
    assert!(!f.global.path().join("identities").exists());
    let repo = Repository::open_readonly(f.root.path()).unwrap();
    assert!(repo
        .vault_manifest()
        .unwrap()
        .intents
        .values()
        .all(|intent| intent.kind != "review"));
    assert!(!repo.dot_dir().join("review-jobs").exists());
}

#[test]
fn spanning_and_legacy_generation_routes_are_removed_not_silently_redirected() {
    let f = Fixture::new(2);
    for args in [
        vec!["review", "publish", "--view", "draft", "--json"],
        vec![
            "review",
            "publish",
            "--from",
            "draft",
            "--to",
            &f.base,
            "--dry-run",
        ],
        vec!["review", "publish", "--evaluation", "old.json", "--yes"],
        vec![
            "triage",
            "publication-review",
            "prepare",
            "--review",
            "work",
            "--change",
            "hash",
        ],
        vec![
            "review",
            "publish",
            "sign",
            "--file",
            "old.json",
            "--identity",
            "reviewer",
        ],
    ] {
        assert!(!f.run(&args).status.success(), "{args:?}");
    }
    assert!(!f.global.path().join("identities").exists());
    assert!(Repository::open_readonly(f.root.path())
        .unwrap()
        .native_review_decisions()
        .unwrap()
        .is_empty());
}

#[test]
fn historical_signed_decisions_remain_inspectable_and_not_ready_still_blocks_insertion() {
    for not_ready in [false, true] {
        let f = Fixture::new(2);
        let (decision, identity) = f.retain_historical_decision(not_ready);
        let before = decision.value();
        let inspect = f.json(&["review", "publish", "inspect"]);
        assert_eq!(inspect[0]["document"], before);
        assert_eq!(inspect[0]["validation"]["currently_applicable"], true);
        atomic_canonical::proof::verify_value(&inspect[0]["document"], &identity.public_key)
            .unwrap();
        let output = f.run(&["insert", "view", "draft", "--to", &f.base]);
        assert_eq!(
            output.status.success(),
            !not_ready,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        if not_ready {
            assert!(String::from_utf8_lossy(&output.stderr).contains("not_ready"));
        }
    }
}
