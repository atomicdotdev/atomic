//! The migrated service exposes the CLI's current review AST, not a legacy triage report.
use atomic_core::{change::ChangeHeader, types::Base32};
use atomic_repository::{RecordOptions, Repository, TrackingOptions};
use libatomic::atomic::review_service_server::ReviewService;
use libatomic::{
    atomic::*,
    daemon::{services_review::ReviewImpl, state::DaemonState},
    review::{ReviewReport, ReviewRequest},
};
use prost::Message;
use std::{path::PathBuf, sync::Arc};
use tonic::{Code, Request};

fn host() -> (
    tempfile::TempDir,
    PathBuf,
    Arc<DaemonState>,
    RepositoryRef,
    String,
    String,
) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    let mut repo = Repository::init(&root).unwrap();
    repo.init_vault().unwrap();
    let base = repo.current_view().to_string();
    let wc = repo.require_working_copy_id().unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn work() {}\n").unwrap();
    repo.add(wc, "lib.rs", TrackingOptions::default()).unwrap();
    let record = |repo: &Repository| {
        repo.record(
            wc,
            ChangeHeader::new("review fixture"),
            RecordOptions::new().with_all(true).enrich_kg(false),
        )
        .unwrap()
    };
    record(&repo);
    repo.create_draft_view("candidate", &base).unwrap();
    repo.switch_view(wc, "candidate").unwrap();
    std::fs::write(root.join("lib.rs"), "pub fn work() { todo!(); }\n").unwrap();
    let change = record(&repo).hash().to_base32();
    drop(repo);
    let root = root.canonicalize().unwrap();
    let state = Arc::new(DaemonState::new());
    let reference = state.register(root.clone()).repository_ref();
    (dir, root, state, reference, base, change)
}

fn options(request: &GenerateReviewRequest) -> ReviewRequest {
    ReviewRequest {
        turn: request.turn.clone(),
        intent: request.intent.clone(),
        change: request.change.clone(),
        view: request.view.clone(),
        from: request.from_view.clone(),
        to: request.to_view.clone(),
        findings: request.findings.clone(),
        risk_profile: request.risk_profile.clone(),
        session_id: request.session_id.clone(),
    }
}

#[tokio::test]
async fn tonic_and_embedded_dispatch_return_the_same_ast() {
    let (_dir, root, state, reference, base, _change) = host();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(review_service_server::ReviewServiceServer::new(
                ReviewImpl { state },
            ))
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = stopped.await;
                },
            ),
    );
    let mut client =
        review_service_client::ReviewServiceClient::connect(format!("http://{address}"))
            .await
            .unwrap();
    let remote = client
        .generate_review(GenerateReviewRequest {
            repository: Some(reference),
            from_view: Some("candidate".into()),
            to_view: Some(base.clone()),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    let local = libatomic::LocalService::new();
    let bytes = local
        .call(
            "/atomic.DaemonService/ResolveRepository",
            &ResolveRepositoryRequest {
                path: root.to_string_lossy().into_owned(),
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let reference = ResolveRepositoryResponse::decode(bytes.as_slice())
        .unwrap()
        .repository;
    let bytes = local
        .call(
            "/atomic.ReviewService/GenerateReview",
            &GenerateReviewRequest {
                repository: reference,
                from_view: Some("candidate".into()),
                to_view: Some(base),
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let embedded = GenerateReviewResponse::decode(bytes.as_slice()).unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&remote.report.unwrap().payload).unwrap(),
        serde_json::from_slice::<serde_json::Value>(&embedded.report.unwrap().payload).unwrap()
    );
    let _ = stop.send(());
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn ast_roundtrip_keeps_stale_conformance_export_checks() {
    let (_dir, root, state, reference, _base, _change) = host();
    let intent = {
        let repo = Repository::open(&root).unwrap();
        repo.vault_intent_create(atomic_repository::IntentCreateOptions {
            title: "Original context".into(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: Some("feature".into()),
        })
        .unwrap()
        .id
    };
    let response = ReviewImpl { state }
        .generate_review(Request::new(GenerateReviewRequest {
            repository: Some(reference),
            view: Some("candidate".into()),
            ..Default::default()
        }))
        .await
        .unwrap()
        .into_inner();
    let report: ReviewReport = serde_json::from_slice(&response.report.unwrap().payload).unwrap();
    {
        let repo = Repository::open_readonly(&root).unwrap();
        assert!(libatomic::review::html::render(&repo, &report).is_ok());
    }
    {
        let repo = Repository::open(&root).unwrap();
        repo.vault_intent_update(
            &intent,
            atomic_repository::IntentUpdateOptions {
                title: Some("Changed context".into()),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
    let repo = Repository::open_readonly(&root).unwrap();
    assert!(libatomic::review::html::render(&repo, &report).is_err());
    let mut missing_pins = serde_json::to_value(report).unwrap();
    missing_pins["view_snapshot"]["conformance"]
        .as_object_mut()
        .unwrap()
        .remove("current_sources");
    assert!(serde_json::from_value::<ReviewReport>(missing_pins).is_err());
}

#[tokio::test]
async fn current_ast_matches_shared_builder_for_default_change_view_and_pair_without_mutation() {
    let (_dir, root, state, reference, base, change) = host();
    let before = std::fs::read(root.join(".atomic/atomic.redb")).unwrap();
    let service = ReviewImpl { state };
    for selection in [
        GenerateReviewRequest::default(),
        GenerateReviewRequest {
            change: Some(change.clone()),
            ..Default::default()
        },
        GenerateReviewRequest {
            view: Some("candidate".into()),
            ..Default::default()
        },
        GenerateReviewRequest {
            from_view: Some("candidate".into()),
            to_view: Some(base.clone()),
            ..Default::default()
        },
    ] {
        let request = GenerateReviewRequest {
            repository: Some(reference.clone()),
            ..selection
        };
        let expected = {
            let repo = Repository::open_readonly(&root).unwrap();
            libatomic::review::incremental::resolve(&repo, &options(&request)).unwrap()
        };
        let response = service
            .generate_review(Request::new(request))
            .await
            .unwrap()
            .into_inner();
        let bundle = response.report.unwrap();
        assert_eq!(bundle.schema, libatomic::review::REPORT_SCHEMA);
        let report: ReviewReport = serde_json::from_slice(&bundle.payload).unwrap();
        assert_eq!(
            serde_json::to_value(report).unwrap(),
            serde_json::to_value(expected).unwrap()
        );
    }
    assert_eq!(
        std::fs::read(root.join(".atomic/atomic.redb")).unwrap(),
        before
    );
    assert!(!root.join(".atomic/sessions").exists());
}

#[tokio::test]
async fn service_rejects_missing_repository_conflicting_scopes_oversize_inputs_and_foreign_session()
{
    let (_dir, _root, state, reference, _base, change) = host();
    let service = ReviewImpl { state };
    assert_eq!(
        service
            .generate_review(Request::new(GenerateReviewRequest::default()))
            .await
            .unwrap_err()
            .code(),
        Code::InvalidArgument
    );
    for selection in [
        GenerateReviewRequest {
            change: Some(change),
            view: Some("candidate".into()),
            ..Default::default()
        },
        GenerateReviewRequest {
            from_view: Some("candidate".into()),
            ..Default::default()
        },
        GenerateReviewRequest {
            findings: Some(vec![0; 1024 * 1024 + 1]),
            ..Default::default()
        },
        GenerateReviewRequest {
            risk_profile: Some(vec![0; 64 * 1024 + 1]),
            ..Default::default()
        },
        GenerateReviewRequest {
            session_id: Some("missing-session".into()),
            ..Default::default()
        },
    ] {
        let error = service
            .generate_review(Request::new(GenerateReviewRequest {
                repository: Some(reference.clone()),
                ..selection
            }))
            .await
            .unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument, "{error}");
    }
    let error = service
        .generate_review(Request::new(GenerateReviewRequest {
            repository: Some(reference),
            view: Some("missing-view".into()),
            ..Default::default()
        }))
        .await
        .unwrap_err();
    assert!(error.message().contains("missing-view"));
}

#[tokio::test]
async fn embedded_protobuf_dispatch_exposes_the_same_ast_and_retires_the_old_rpc() {
    let (_dir, root, _state, _reference, _base, _change) = host();
    let local = libatomic::LocalService::new();
    let resolved = local
        .call(
            "/atomic.DaemonService/ResolveRepository",
            &ResolveRepositoryRequest {
                path: root.to_string_lossy().into_owned(),
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let reference = ResolveRepositoryResponse::decode(resolved.as_slice())
        .unwrap()
        .repository;
    let bytes = local
        .call(
            "/atomic.ReviewService/GenerateReview",
            &GenerateReviewRequest {
                repository: reference,
                view: Some("candidate".into()),
                ..Default::default()
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    let response = GenerateReviewResponse::decode(bytes.as_slice()).unwrap();
    let report: ReviewReport = serde_json::from_slice(&response.report.unwrap().payload).unwrap();
    assert_eq!(report.selection.kind, "view");
    assert!(report.graph.is_some());
    assert_eq!(
        local
            .call("/atomic.TriageService/GenerateTriageReview", &[])
            .await
            .unwrap_err()
            .code(),
        Code::Unimplemented
    );
}
