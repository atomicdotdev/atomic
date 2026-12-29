//! Real source analysis -> criterion worklist -> explicit signed card approval.

use std::{collections::BTreeMap, path::Path, process::Command};

use atomic_core::{change::ChangeHeader, pristine::VaultEntryType};
use atomic_identity::{Identity, IdentityStore, KeyPair};
use atomic_repository::{
    intent_bridge, IntentCreateOptions, IntentUpdateOptions, RecordOptions, Repository,
    TrackingOptions,
};
use serde_json::{json, Value};

fn cli(root: &Path, global: &Path, args: &[&str]) -> Value {
    let output = Command::new(env!("CARGO_BIN_EXE_atomic"))
        .current_dir(root)
        .env("ATOMIC_CONFIG_DIR", global)
        .env("ATOMIC_SERVICE", "local")
        .env_remove("ATOMIC_SESSION_ID")
        .env_remove("ATOMIC_AGENT")
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&output.stdout)))
}

fn fixture(evidence: &str) -> (tempfile::TempDir, tempfile::TempDir, String, String, String) {
    let root = tempfile::tempdir().unwrap();
    let global = tempfile::tempdir().unwrap();
    let repo = Repository::init(root.path()).unwrap();
    repo.init_vault().unwrap();
    let wc = repo.require_working_copy_id().unwrap();
    std::fs::write(root.path().join("lib.rs"), "pub fn answer() -> u8 { 42 }\n").unwrap();
    repo.add(wc, "lib.rs", TrackingOptions::default()).unwrap();
    repo.record(
        wc,
        ChangeHeader::new("source evidence"),
        RecordOptions::new()
            .with_all(true)
            .save_to_store(true)
            .apply_after_record(true)
            .enrich_kg(false),
    )
    .unwrap();
    let created = repo
        .vault_intent_create(IntentCreateOptions {
            title: "Review this criterion, not every catalog card".into(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    repo.vault_intent_update(&created.id,IntentUpdateOptions {
        content:Some(format!(":::why\nKeep the recorded function maintainable.\n:::\n:::acceptance-criterion{{#{}-ac-1 status=met verifiedBy=fixture evidence={}}}\nThe recorded implementation is suitable for the stated contract.\n:::\n:::task{{#{}-1 status=done criteria={}-ac-1}}\nImplement the function.\n::file-ref{{path=lib.rs}}\n:::\n",created.uid,serde_json::to_string(evidence).unwrap(),created.uid,created.uid)),
        status:Some("needs-review".into()),force:true,..Default::default()
    }).unwrap();
    let pair = KeyPair::generate();
    let identity = Identity::new("reviewer", &pair);
    let mut store = IdentityStore::open(&global.path().join("identities")).unwrap();
    store.save_with_keypair(&identity, &pair, None).unwrap();
    store.set_default(&identity.id).unwrap();
    IdentityStore::open(&repo.dot_dir().join("identities"))
        .unwrap()
        .save(&identity)
        .unwrap();
    let inputs = intent_bridge::read_intent(&repo, &created.id).unwrap();
    let signed =
        atomic_canonical::lift_and_attest(&inputs.frontmatter, &inputs.body, &identity, &pair)
            .unwrap();
    let attestation = intent_bridge::attestation_vault_path(&repo, &created.id).unwrap();
    repo.vault_store(
        &attestation,
        VaultEntryType::Attestation,
        serde_json::to_vec(&signed).unwrap(),
        json!({"sourceContentHash":intent_bridge::source_content_hash(&inputs)}).to_string(),
    )
    .unwrap();
    repo.vault_materialize(&attestation).unwrap();
    // Synthetic protocol fixture: declare the change's governance explicitly.
    // No file-path overlap is used to manufacture ownership in production.
    let hash = repo.effective_history(None).unwrap().last().unwrap().hash;
    let graph = atomic_core::change::provenance_graph::ProvenanceGraph::builder(
        "criterion-fixture",
        "test",
    )
    .timestamp(1)
    .plan_id(&created.id)
    .add_change_explained(hash)
    .build();
    let provenance_hash = atomic_core::types::Hash::of(&graph.serialize().unwrap());
    repo.publish_provenance_checkpoint(
        &graph,
        atomic_core::change::session::SessionTurn {
            session_id: "criterion-fixture".into(),
            turn_number: 0,
            goal: None,
            provenance_hash,
            change_hashes: vec![hash],
            previous_provenance: None,
            timestamp: 1,
            plan_id: Some(created.id.clone()),
            todos: vec![],
            boundary_start: None,
            boundary_end: None,
            outcome: None,
        },
    )
    .unwrap();
    let view = repo.current_view().to_string();
    (
        root,
        global,
        created.id,
        format!("urn:atomic:ac:{}-ac-1", created.uid),
        view,
    )
}

#[test]
fn generated_draft_and_human_approval_preserve_exact_original_criterion_card_links() {
    let (root, global, work, criterion, _view) = fixture("lib.rs");
    let preview = cli(
        root.path(),
        global.path(),
        &[
            "review",
            "publish",
            "--source",
            &work,
            "--dry-run",
            "--json",
        ],
    );
    let cards = preview["subject"]["criterion_review"]["cards"]
        .as_array()
        .unwrap();
    assert_eq!(cards.len(), 1);
    assert!(cards
        .iter()
        .all(|card| card["assessment"]["reviewedCriterion"] == criterion
            && card["assessment"]["reviewOutcome"] == "pending"
            && card["assessment"].get("approvedBy").is_none()));
    assert!(!preview["template"]
        .as_str()
        .unwrap()
        .contains("Assess the anti_slop"));
    let published = cli(
        root.path(),
        global.path(),
        &["review", "publish", "--source", &work, "--json"],
    );
    let review = published["review"]["intent"].as_str().unwrap().to_string();
    {
        let repo = Repository::open(root.path()).unwrap();
        let inputs = intent_bridge::read_intent(&repo, &review).unwrap();
        let mut body = String::new();
        for line in inputs.body.lines() {
            let line = if line.starts_with("::review-card{") {
                line.replace("outcome=pending","outcome=met rationale=\"Inspected the retained observation against this exact criterion\" evidence=\"retained card and recorded lib.rs\"")
            } else if line.starts_with(":::task{")
                && !line.contains("-task-approval ")
                && !line.contains("-task-finding-")
            {
                line.replace("status=open", "status=done")
            } else {
                line.into()
            };
            body.push_str(&line);
            body.push('\n');
        }
        repo.vault_intent_update(
            &review,
            IntentUpdateOptions {
                content: Some(body),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let approved = cli(
        root.path(),
        global.path(),
        &["review", "publish", &review, "--approve", "--json"],
    );
    assert_eq!(approved["status"], "approved");
    let repo = Repository::open_readonly(root.path()).unwrap();
    let approvals = repo.review_workflow_approvals().unwrap();
    let approval = &approvals[0];
    assert_eq!(approval["coverageComplete"], true);
    assert_eq!(
        approval["criterionReviews"].as_array().unwrap().len(),
        cards.len()
    );
    assert!(
        approval["criterionReviews"]
            .as_array()
            .unwrap()
            .iter()
            .all(|card| card["criterion"] == criterion
                && card["approvedBy"] == approval["approvedBy"])
    );
    let node = intent_bridge::lift(&intent_bridge::read_intent(&repo, &review).unwrap()).unwrap();
    let typed: BTreeMap<_, _> = node
        .has_task
        .iter()
        .filter_map(|task| {
            task.review_card
                .as_ref()
                .map(|card| (task.id.clone(), card))
        })
        .collect();
    assert_eq!(typed.len(), cards.len());
    assert!(typed
        .values()
        .all(|card| card.approved_by.as_deref() == approval["approvedBy"].as_str()));
    assert_eq!(repo.vault_manifest().unwrap().intents[&work].status, "done");
}

#[test]
fn missing_machine_observations_do_not_remove_the_original_criterion_obligation() {
    let (root, global, work, _criterion, _view) = fixture("no-observation-and-no-source-path");
    let result = cli(
        root.path(),
        global.path(),
        &[
            "review",
            "publish",
            "--source",
            &work,
            "--dry-run",
            "--json",
        ],
    );
    assert!(!result["subject"]["criterion_review"]["diagnostics"]
        .as_array()
        .unwrap()
        .is_empty());
    let cards = result["subject"]["criterion_review"]["cards"]
        .as_array()
        .unwrap();
    assert_eq!(cards.len(), 1);
    assert!(cards[0]["result"]["observations"]
        .as_array()
        .unwrap()
        .is_empty());
    assert_eq!(
        result["template"]
            .as_str()
            .unwrap()
            .matches(":::task{")
            .count(),
        1
    );
    let repo = Repository::open_readonly(root.path()).unwrap();
    assert!(repo
        .vault_manifest()
        .unwrap()
        .intents
        .values()
        .all(|summary| summary.kind != "review"));
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&work].status,
        "needs-review"
    );
}

#[test]
fn reopen_cli_recovers_unsigned_done_deadlock_end_to_end() {
    let (root, global, work, _criterion, _view) = fixture("src/lib.rs:1");
    let opened = cli(
        root.path(),
        global.path(),
        &["review", "publish", "--source", &work, "--json"],
    );
    let review = opened["review"]["intent"].as_str().unwrap().to_string();
    let review_path = opened["review"]["path"].as_str().unwrap().to_string();

    // Complete agent review-card checks.
    {
        let repo = Repository::open(root.path()).unwrap();
        let entry = repo.vault_intent_show(&review).unwrap();
        let mut updated = String::new();
        for line in String::from_utf8_lossy(&entry.content_bytes).lines() {
            if line.trim_start().starts_with(":::task{") {
                updated.push_str(&line.replace("status=open", "status=done"));
            } else if line.trim_start().starts_with("::review-card{") {
                updated.push_str(line.strip_suffix('}').unwrap());
                updated.push_str(
                    " outcome=met rationale=\"Verified end-to-end\" evidence=\"src/lib.rs:1\"}",
                );
            } else {
                updated.push_str(line);
            }
            updated.push('\n');
        }
        repo.vault_intent_update(
            &review,
            IntentUpdateOptions {
                content: Some(updated),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
    }

    // `atomic intent update <REVIEW> --status done` is refused by the CLI.
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_atomic"));
    cmd.current_dir(root.path())
        .env("ATOMIC_CONFIG_DIR", global.path())
        .args(["intent", "update", &review, "--status", "done"]);
    let out = cmd.output().unwrap();
    assert!(
        !out.status.success(),
        "intent update --status done on review must fail"
    );
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--approve"),
        "expected --approve guidance: {stderr}"
    );

    // Simulate a legacy deadlocked repo where the review intent was marked `done` unsigned.
    {
        let repo = Repository::open(root.path()).unwrap();
        let entry = repo.vault_intent_show(&review).unwrap();
        let mut fm: serde_json::Map<String, Value> =
            serde_json::from_str(&entry.frontmatter_json).unwrap();
        fm.insert("status".into(), serde_json::json!("done"));
        let new_fm = serde_json::to_string(&fm).unwrap();
        repo.vault_store(
            &review_path,
            atomic_core::pristine::VaultEntryType::Intent,
            entry.content_bytes,
            new_fm,
        )
        .unwrap();
        repo.vault_materialize(&review_path).unwrap();
        repo.vault_record_working_copy().unwrap();
    }

    // `atomic review publish <REV> --approve` fails with `--reopen <REV>` hint.
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_atomic"));
    cmd.current_dir(root.path())
        .env("ATOMIC_CONFIG_DIR", global.path())
        .args(["review", "publish", &review, "--approve", "--json"]);
    let out = cmd.output().unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains(&format!("--reopen {review}")),
        "expected --reopen hint: {stderr}"
    );

    // Recover with `atomic review publish --reopen <REV> --json`.
    let reopened = cli(
        root.path(),
        global.path(),
        &["review", "publish", "--reopen", &review, "--json"],
    );
    assert_eq!(reopened["status"], "reopened");
    assert_eq!(reopened["result"]["status"], "in_progress");

    // Explicit approval now succeeds end-to-end!
    let approved = cli(
        root.path(),
        global.path(),
        &["review", "publish", &review, "--approve", "--json"],
    );
    assert_eq!(approved["status"], "approved");
}

#[test]
fn cli_source_review_defaults_to_governed_change_falls_back_to_view_reuses_signed_done_and_supports_fresh_after_drift(
) {
    use atomic_core::types::Base32;

    // 1. Governed change: `--source` with no `--change` binds to that exact change.
    let (root, global, work, _criterion, _view) = fixture("lib.rs");
    let governed = {
        let repo = Repository::open_readonly(root.path()).unwrap();
        repo.effective_history(None)
            .unwrap()
            .last()
            .unwrap()
            .hash
            .to_base32()
    };
    let preview = cli(
        root.path(),
        global.path(),
        &[
            "review",
            "publish",
            "--source",
            &work,
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(preview["subject"]["report"]["selection"]["kind"], "change");
    assert_eq!(preview["subject"]["report"]["selection"]["value"], governed);

    // 2. Open and sign the change-pinned review.
    let published = cli(
        root.path(),
        global.path(),
        &["review", "publish", "--source", &work, "--json"],
    );
    let review = published["review"]["intent"].as_str().unwrap().to_string();
    {
        let repo = Repository::open(root.path()).unwrap();
        let inputs = intent_bridge::read_intent(&repo, &review).unwrap();
        let body = inputs
            .body
            .lines()
            .map(|line| {
                if line.starts_with("::review-card{") {
                    line.replace(
                        "outcome=pending",
                        "outcome=met rationale=\"Verified change-pinned review\" evidence=\"lib.rs\"",
                    )
                } else if line.starts_with(":::task{") {
                    line.replace("status=open", "status=done")
                } else {
                    line.into()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        repo.vault_intent_update(
            &review,
            IntentUpdateOptions {
                content: Some(body),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let approved = cli(
        root.path(),
        global.path(),
        &["review", "publish", &review, "--approve", "--json"],
    );
    assert_eq!(approved["status"], "approved");

    // 3. After approval, opening the same source+change returns the retained signed
    // review rather than failing with "already done".
    let reopened = cli(
        root.path(),
        global.path(),
        &[
            "review", "publish", "--source", &work, "--change", &governed, "--json",
        ],
    );
    assert_eq!(reopened["status"], "done");
    assert_eq!(reopened["reused"], true);
    assert_eq!(reopened["currently_applicable"], true);
    assert_eq!(reopened["review"]["intent"], review);

    // 4. --reopen still refuses verified signed approvals.
    let reopen_out = Command::new(env!("CARGO_BIN_EXE_atomic"))
        .current_dir(root.path())
        .env("ATOMIC_CONFIG_DIR", global.path())
        .env("ATOMIC_SERVICE", "local")
        .args(["review", "publish", "--reopen", &work])
        .output()
        .unwrap();
    assert!(!reopen_out.status.success());
    assert!(String::from_utf8_lossy(&reopen_out.stderr).contains("verified signed review approval"));

    // 5. After recorded content drift, `--fresh` opens a new review while old approval stays intact.
    {
        let repo = Repository::open(root.path()).unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        std::fs::write(root.path().join("lib.rs"), "pub fn answer() -> u8 { 99 }\n").unwrap();
        repo.record(
            wc,
            ChangeHeader::new("post-approval content drift"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true)
                .enrich_kg(false),
        )
        .unwrap();
    }
    let fresh = cli(
        root.path(),
        global.path(),
        &["review", "publish", "--source", &work, "--fresh", "--json"],
    );
    assert_eq!(fresh["status"], "in_progress");
    assert_ne!(fresh["review"]["intent"], review);
    assert_eq!(
        Repository::open_readonly(root.path())
            .unwrap()
            .review_workflow_approvals()
            .unwrap()
            .len(),
        1
    );

    // 6. Ungoverned human-authored work with no plan_id still falls back to view snapshot.
    let ungoverned_root = tempfile::tempdir().unwrap();
    let ungoverned_global = tempfile::tempdir().unwrap();
    let ungoverned_work = {
        let repo = Repository::init(ungoverned_root.path()).unwrap();
        repo.init_vault().unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        std::fs::write(
            ungoverned_root.path().join("human.rs"),
            "pub fn human() -> u8 { 7 }\n",
        )
        .unwrap();
        repo.add(wc, "human.rs", TrackingOptions::default())
            .unwrap();
        repo.record(
            wc,
            ChangeHeader::new("human change without plan_id"),
            RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true)
                .enrich_kg(false),
        )
        .unwrap();
        let created = repo
            .vault_intent_create(IntentCreateOptions {
                title: "Human-authored work".into(),
                priority: None,
                assignee: None,
                labels: vec![],
                session_id: None,
                turn_id: None,
                kind: None,
            })
            .unwrap();
        repo.vault_intent_update(
            &created.id,
            IntentUpdateOptions {
                content: Some(format!(
                    ":::why\nHuman work without agent governance.\n:::\n:::acceptance-criterion{{#{}-ac-1 status=met verifiedBy=human evidence=human.rs}}\nFunction returns 7.\n:::\n:::task{{#{}-1 status=done criteria={}-ac-1}}\nImplement human.rs.\n:::\n",
                    created.uid, created.uid, created.uid
                )),
                status: Some("needs-review".into()),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
        created.id
    };
    let view_preview = cli(
        ungoverned_root.path(),
        ungoverned_global.path(),
        &[
            "review",
            "publish",
            "--source",
            &ungoverned_work,
            "--dry-run",
            "--json",
        ],
    );
    assert_eq!(
        view_preview["subject"]["report"]["selection"]["kind"],
        "view"
    );
}
