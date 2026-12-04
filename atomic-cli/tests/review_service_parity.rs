//! The CLI and migrated service render the same current review AST.
use atomic_core::{change::ChangeHeader, types::Base32};
use atomic_repository::{RecordOptions, Repository, TrackingOptions};
use libatomic::atomic::review_service_server::ReviewService;
use libatomic::{
    atomic::*,
    daemon::{services_review::ReviewImpl, state::DaemonState},
};
use std::{process::Command, sync::Arc};
use tonic::Request;

#[tokio::test]
async fn cli_and_service_ast_match_for_change_view_pair_and_legacy_cli_alias() {
    let dir = tempfile::tempdir().unwrap();
    let config = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let (base, hash) = {
        let mut repo = Repository::init(&root).unwrap();
        repo.init_vault().unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        let base = repo.current_view().to_string();
        std::fs::write(root.join("lib.rs"), "pub fn value() {}\n").unwrap();
        repo.add(wc, "lib.rs", TrackingOptions::default()).unwrap();
        let record = |repo: &Repository| {
            repo.record(
                wc,
                ChangeHeader::new("parity fixture"),
                RecordOptions::new().with_all(true).enrich_kg(false),
            )
            .unwrap()
        };
        record(&repo);
        repo.create_draft_view("candidate", &base).unwrap();
        repo.switch_view(wc, "candidate").unwrap();
        std::fs::write(root.join("lib.rs"), "pub fn value() { todo!(); }\n").unwrap();
        (base, record(&repo).hash().to_base32())
    };
    let state = Arc::new(DaemonState::new());
    let reference = state.register(root.clone()).repository_ref();
    let service = ReviewImpl { state };
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_atomic"))
            .current_dir(&root)
            .env("ATOMIC_CONFIG_DIR", config.path())
            .env("ATOMIC_SERVICE", "local")
            .env("ATOMIC_RPC", "0")
            .env_remove("ATOMIC_SESSION_ID")
            .env_remove("OPENCODE_SESSION_ID")
            .env_remove("ATOMIC_AGENT")
            .args(args)
            .output()
            .unwrap()
    };
    for (args, selection) in [
        (
            vec!["review", "--change", hash.as_str(), "--json"],
            GenerateReviewRequest {
                change: Some(hash.clone()),
                ..Default::default()
            },
        ),
        (
            vec!["review", "--view", "candidate", "--json"],
            GenerateReviewRequest {
                view: Some("candidate".into()),
                ..Default::default()
            },
        ),
        (
            vec!["review", "--from", "candidate", "--to", &base, "--json"],
            GenerateReviewRequest {
                from_view: Some("candidate".into()),
                to_view: Some(base.clone()),
                ..Default::default()
            },
        ),
        (
            vec!["triage", "review", "candidate", "--into", &base, "--json"],
            GenerateReviewRequest {
                from_view: Some("candidate".into()),
                to_view: Some(base.clone()),
                ..Default::default()
            },
        ),
    ] {
        let output = run(&args);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let response = service
            .generate_review(Request::new(GenerateReviewRequest {
                repository: Some(reference.clone()),
                ..selection
            }))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&output.stdout).unwrap(),
            serde_json::from_slice::<serde_json::Value>(&response.report.unwrap().payload).unwrap()
        );
    }
    let refused = run(&["triage", "review", "candidate", "--into", &base, "--attest"]);
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("atomic review publish"));
}
