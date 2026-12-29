//! Complete review contract through the exact byte dispatcher used by nodeatomic.
use atomic_core::{change::ChangeHeader, pristine::VaultEntryType};
use atomic_identity::{Identity, IdentityStore, KeyPair};
use atomic_repository::{
    intent_bridge as bridge, IntentCreateOptions, IntentUpdateOptions, RecordOptions, Repository,
    TrackingOptions,
};
use libatomic::atomic::review_service_server::ReviewService;
use libatomic::{
    atomic::*,
    daemon::{services_review::ReviewImpl, state::DaemonState},
    review::workflow,
    LocalService,
};
use prost::Message;
use serde_json::{json, Value};
use std::{path::PathBuf, sync::Arc};
use tonic::{Code, Request, Status};

struct Fixture {
    dir: tempfile::TempDir,
    source: String,
    view: String,
    identity: Identity,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        repo.init_vault().unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn answer() -> u8 { 42 }\n").unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        repo.add(wc, "lib.rs", TrackingOptions::default()).unwrap();
        repo.record(
            wc,
            ChangeHeader::new("review service fixture"),
            RecordOptions::new().with_all(true).enrich_kg(false),
        )
        .unwrap();
        let source = repo
            .vault_intent_create(IntentCreateOptions {
                title: "Answer is forty-two".into(),
                priority: None,
                assignee: None,
                labels: vec![],
                session_id: None,
                turn_id: None,
                kind: None,
            })
            .unwrap();
        repo.vault_intent_update(&source.id, IntentUpdateOptions {
            content: Some(format!(":::why\nExpose the answer.\n:::\n:::acceptance-criterion{{#{}-ac-1 status=met verifiedBy=fixture evidence=lib.rs}}\nThe answer is 42.\n:::\n:::task{{#{}-1 status=done criteria={}-ac-1}}\nImplement it.\n:::\n", source.uid, source.uid, source.uid)),
            status: Some("needs-review".into()), force: true, ..Default::default()
        }).unwrap();
        let pair = KeyPair::generate();
        let identity = Identity::new("review-service-fixture", &pair);
        IdentityStore::open(&repo.dot_dir().join("identities"))
            .unwrap()
            .save_with_keypair(&identity, &pair, None)
            .unwrap();
        // Only the isolated child uses a default credential store. Other tests
        // neither mutate process environment nor touch real user credentials.
        if std::env::var_os("ATOMIC_REVIEW_SERVICE_CHILD").is_some() {
            let config = PathBuf::from(std::env::var_os("ATOMIC_CONFIG_DIR").unwrap());
            IdentityStore::open(&config.join("identities"))
                .unwrap()
                .save_with_keypair(&identity, &pair, None)
                .unwrap();
        }
        let inputs = bridge::read_intent(&repo, &source.id).unwrap();
        let signed =
            atomic_canonical::lift_and_attest(&inputs.frontmatter, &inputs.body, &identity, &pair)
                .unwrap();
        let path = bridge::attestation_vault_path(&repo, &source.id).unwrap();
        repo.vault_store(
            &path,
            VaultEntryType::Attestation,
            serde_json::to_vec(&signed).unwrap(),
            json!({"sourceContentHash":bridge::source_content_hash(&inputs)}).to_string(),
        )
        .unwrap();
        repo.vault_materialize(&path).unwrap();
        Self {
            view: repo.current_view().into(),
            dir,
            source: source.id,
            identity,
        }
    }

    async fn connect(&self) -> (LocalService, RepositoryRef) {
        let service = LocalService::new();
        let response: ResolveRepositoryResponse = call(
            &service,
            "DaemonService",
            "ResolveRepository",
            &ResolveRepositoryRequest {
                path: self.dir.path().to_string_lossy().into(),
            },
        )
        .await
        .unwrap();
        (service, response.repository.unwrap())
    }

    fn finish(&self, id: &str) {
        let repo = Repository::open(self.dir.path()).unwrap();
        let inputs = bridge::read_intent(&repo, id).unwrap();
        let body = inputs.body.lines().map(|line| {
            if line.starts_with(":::task{") { line.replace("status=open", "status=done") }
            else if line.starts_with("::review-card{") { line.replace("outcome=pending", "outcome=met rationale=\"Inspected the pinned implementation against the original criterion\" evidence=\"Recorded lib.rs returns 42\"") }
            else { line.to_string() }
        }).collect::<Vec<_>>().join("\n") + "\n";
        repo.vault_intent_update(
            id,
            IntentUpdateOptions {
                content: Some(body),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();
    }
}

fn meta() -> Option<RequestMeta> {
    Some(RequestMeta {
        request_id: uuid::Uuid::new_v4().to_string(),
        observed_at: None,
    })
}

// Keep the real transport status for code/details assertions in this byte client.
#[allow(clippy::result_large_err)]
async fn call<I: Message, O: Message + Default>(
    service: &LocalService,
    group: &str,
    method: &str,
    input: &I,
) -> Result<O, Status> {
    let bytes = service
        .call(&format!("/atomic.{group}/{method}"), &input.encode_to_vec())
        .await?;
    O::decode(bytes.as_slice()).map_err(|error| Status::internal(error.to_string()))
}

async fn prepare(
    service: &LocalService,
    reference: &RepositoryRef,
    source: &str,
) -> PrepareSourceReviewResponse {
    call(
        service,
        "ReviewService",
        "PrepareSourceReview",
        &PrepareSourceReviewRequest {
            repository: Some(reference.clone()),
            source_intent: source.into(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

#[tokio::test]
async fn readonly_prepare_render_and_inspect_match_shared_rust_without_database_mutation() {
    let fixture = Fixture::new();
    let (service, reference) = fixture.connect().await;
    let database = fixture.dir.path().join(".atomic/atomic.redb");
    let before = std::fs::read(&database).unwrap();
    let prepared = prepare(&service, &reference, &fixture.source).await;
    let repo = Repository::open_readonly(fixture.dir.path()).unwrap();
    let expected = workflow::prepare(
        &repo,
        &workflow::SourceReviewRequest {
            source: fixture.source.clone(),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(prepared.subject_ref, expected.subject.urn().unwrap());
    assert_eq!(prepared.markdown, expected.template);
    assert_eq!(
        serde_json::from_slice::<Value>(&prepared.subject.unwrap().payload).unwrap(),
        serde_json::to_value(expected.subject).unwrap()
    );
    drop(repo);
    for format in [ReviewOutputFormat::Text, ReviewOutputFormat::Html] {
        let rendered: RenderReviewResponse = call(
            &service,
            "ReviewService",
            "RenderReview",
            &RenderReviewRequest {
                repository: Some(reference.clone()),
                selection: Some(GenerateReviewRequest {
                    view: Some(fixture.view.clone()),
                    ..Default::default()
                }),
                format: format as i32,
                details: false,
            },
        )
        .await
        .unwrap();
        assert!(!rendered.content.is_empty());
        assert!(rendered
            .media_type
            .starts_with(if format == ReviewOutputFormat::Html {
                "text/html"
            } else {
                "text/plain"
            }));
    }
    let inventory: InspectReviewsResponse = call(
        &service,
        "ReviewService",
        "InspectReviews",
        &InspectReviewsRequest {
            repository: Some(reference),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&inventory.inventory.unwrap().payload).unwrap(),
        json!([])
    );
    assert_eq!(std::fs::read(database).unwrap(), before);
}

#[tokio::test]
async fn tonic_reads_match_embedded_and_network_requests_cannot_gain_host_signing_authority() {
    let fixture = Fixture::new();
    let state = Arc::new(DaemonState::new());
    let reference = state
        .register(fixture.dir.path().canonicalize().unwrap())
        .repository_ref();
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
    let (local, local_reference) = fixture.connect().await;
    let prepared = prepare(&local, &local_reference, &fixture.source).await;
    let remote = client
        .prepare_source_review(PrepareSourceReviewRequest {
            repository: Some(reference.clone()),
            source_intent: fixture.source.clone(),
            ..Default::default()
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(remote.subject, prepared.subject);
    assert_eq!(remote.markdown, prepared.markdown);
    let rendered = client
        .render_review(RenderReviewRequest {
            repository: Some(reference.clone()),
            selection: Some(GenerateReviewRequest {
                view: Some(fixture.view.clone()),
                ..Default::default()
            }),
            format: ReviewOutputFormat::Text as i32,
            details: false,
        })
        .await
        .unwrap()
        .into_inner();
    assert!(rendered.media_type.starts_with("text/plain"));
    assert!(!rendered.content.is_empty());
    let denied = client
        .open_review(OpenReviewRequest {
            repository: Some(reference.clone()),
            meta: meta(),
            subject: prepared.subject.clone(),
        })
        .await
        .unwrap_err();
    assert_eq!(denied.code(), Code::PermissionDenied);
    let opened: OpenReviewResponse = call(
        &local,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(local_reference.clone()),
            meta: meta(),
            subject: prepared.subject,
        },
    )
    .await
    .unwrap();
    let opened: workflow::OpenReview =
        serde_json::from_slice(&opened.review.unwrap().payload).unwrap();
    let detail = client
        .get_review(GetReviewRequest {
            repository: Some(reference.clone()),
            review_intent: opened.intent.clone(),
        })
        .await
        .unwrap()
        .into_inner();
    let embedded: GetReviewResponse = call(
        &local,
        "ReviewService",
        "GetReview",
        &GetReviewRequest {
            repository: Some(local_reference),
            review_intent: opened.intent.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(detail, embedded);
    assert_eq!(
        client
            .approve_review(ApproveReviewRequest {
                repository: Some(reference.clone()),
                meta: meta(),
                review_intent: opened.intent,
                identity: fixture.identity.name.clone(),
                expected_subject: detail.subject_ref,
                expected_review_source_hash: detail.source_hash,
                confirm: true,
                ..Default::default()
            })
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        client
            .cancel_review_job(CancelReviewJobRequest {
                repository: Some(reference.clone()),
                meta: meta(),
                job_id: uuid::Uuid::new_v4().to_string()
            })
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    let inventory = client
        .inspect_reviews(InspectReviewsRequest {
            repository: Some(reference),
        })
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        inventory.inventory.unwrap().schema,
        workflow::INVENTORY_SCHEMA
    );
    let _ = stop.send(());
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn pinned_open_retries_are_durable_mismatches_refuse_and_get_exposes_exact_revision() {
    let fixture = Fixture::new();
    let (service, reference) = fixture.connect().await;
    let prepared = prepare(&service, &reference, &fixture.source).await;
    let request = OpenReviewRequest {
        repository: Some(reference.clone()),
        meta: meta(),
        subject: prepared.subject,
    };
    let response: OpenReviewResponse = call(&service, "ReviewService", "OpenReview", &request)
        .await
        .unwrap();
    assert!(!response.meta.as_ref().unwrap().replayed);
    let opened: workflow::OpenReview =
        serde_json::from_slice(&response.review.unwrap().payload).unwrap();
    drop(service);
    let (service, next_reference) = fixture.connect().await;
    let repeated: OpenReviewResponse = call(
        &service,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(next_reference.clone()),
            ..request.clone()
        },
    )
    .await
    .unwrap();
    assert!(repeated.meta.unwrap().replayed);
    let repeated: workflow::OpenReview =
        serde_json::from_slice(&repeated.review.unwrap().payload).unwrap();
    assert_eq!(repeated.intent, opened.intent);
    let before = std::fs::read(fixture.dir.path().join(".atomic/atomic.redb")).unwrap();
    let detail: GetReviewResponse = call(
        &service,
        "ReviewService",
        "GetReview",
        &GetReviewRequest {
            repository: Some(next_reference.clone()),
            review_intent: opened.intent.clone(),
        },
    )
    .await
    .unwrap();
    assert_eq!(detail.subject_ref, prepared.subject_ref);
    assert_eq!(
        detail.detail.as_ref().unwrap().schema,
        workflow::DETAIL_SCHEMA
    );
    let repo = Repository::open_readonly(fixture.dir.path()).unwrap();
    assert_eq!(
        detail.source_hash,
        workflow::get(&repo, &opened.intent).unwrap().source_hash
    );
    drop(repo);
    assert_eq!(
        std::fs::read(fixture.dir.path().join(".atomic/atomic.redb")).unwrap(),
        before
    );
    let mut changed = request;
    changed.repository = Some(next_reference);
    let mut subject: Value =
        serde_json::from_slice(&changed.subject.as_ref().unwrap().payload).unwrap();
    subject["report_hash"] = json!("different request");
    changed.subject.as_mut().unwrap().payload = serde_json::to_vec(&subject).unwrap();
    let result: Result<OpenReviewResponse, _> =
        call(&service, "ReviewService", "OpenReview", &changed).await;
    let status = result.unwrap_err();
    assert_eq!(status.code(), Code::AlreadyExists);
    let info = ErrorInfo::decode(status.details()).unwrap();
    assert_eq!(info.code, ErrorCode::IdempotencyMismatch as i32);
    assert_eq!(info.request_id, Some(changed.meta.unwrap().request_id));
}

#[tokio::test]
async fn stale_source_preview_cannot_create_review_work_or_overwrite_the_source() {
    let fixture = Fixture::new();
    let (service, reference) = fixture.connect().await;
    let prepared = prepare(&service, &reference, &fixture.source).await;
    {
        let repo = Repository::open(fixture.dir.path()).unwrap();
        repo.vault_intent_update(
            &fixture.source,
            IntentUpdateOptions {
                title: Some("Changed after preview".into()),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let result: Result<OpenReviewResponse, _> = call(
        &service,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(reference),
            meta: meta(),
            subject: prepared.subject,
        },
    )
    .await;
    assert!(result.unwrap_err().message().contains("changed"));
    let repo = Repository::open_readonly(fixture.dir.path()).unwrap();
    assert!(repo
        .vault_manifest()
        .unwrap()
        .intents
        .values()
        .all(|intent| intent.kind != "review"));
    assert_eq!(
        bridge::read_intent(&repo, &fixture.source)
            .unwrap()
            .frontmatter["title"],
        "Changed after preview"
    );
}

#[tokio::test]
async fn local_only_mutations_and_malformed_inputs_fail_before_using_host_credentials() {
    let service = ReviewImpl {
        state: Arc::new(DaemonState::new()),
    };
    let mut request = Request::new(ApproveReviewRequest::default());
    request
        .metadata_mut()
        .insert("authorization", "Bearer untrusted".parse().unwrap());
    assert_eq!(
        service.approve_review(request).await.unwrap_err().code(),
        Code::PermissionDenied
    );
    // A sandbox caller is an authorized principal now: the open is
    // view-scoped and attributed to the sandbox, so an empty request gets
    // as far as argument validation — permission is not the refusal.
    let mut request = Request::new(OpenReviewRequest::default());
    request.metadata_mut().insert_bin(
        "x-atomic-sandbox-token-bin",
        tonic::metadata::MetadataValue::from_bytes(b"sandbox"),
    );
    assert_eq!(
        service.open_review(request).await.unwrap_err().code(),
        Code::InvalidArgument
    );
    let mut request = Request::new(CancelReviewJobRequest::default());
    request
        .metadata_mut()
        .insert("authorization", "Bearer untrusted".parse().unwrap());
    assert_eq!(
        service.cancel_review_job(request).await.unwrap_err().code(),
        Code::PermissionDenied
    );
    // Omitting restricted credentials on a transport request is not a grant.
    assert_eq!(
        service
            .open_review(Request::new(OpenReviewRequest::default()))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    assert_eq!(
        service
            .approve_review(Request::new(ApproveReviewRequest {
                meta: meta(),
                ..Default::default()
            }))
            .await
            .unwrap_err()
            .code(),
        Code::PermissionDenied
    );
    let local = LocalService::new();
    let result: Result<OpenReviewResponse, _> = call(
        &local,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest::default(),
    )
    .await;
    assert_eq!(result.unwrap_err().code(), Code::InvalidArgument);
    let result: Result<ApproveReviewResponse, _> = call(
        &local,
        "ReviewService",
        "ApproveReview",
        &ApproveReviewRequest {
            meta: meta(),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(result.unwrap_err().code(), Code::InvalidArgument);
    assert_eq!(
        service
            .render_review(Request::new(RenderReviewRequest::default()))
            .await
            .unwrap_err()
            .code(),
        Code::InvalidArgument
    );
    let fixture = Fixture::new();
    let (local, reference) = fixture.connect().await;
    let bad = OpenReviewRequest {
        repository: Some(reference.clone()),
        meta: meta(),
        subject: Some(VersionedBytes {
            schema: workflow::SUBJECT_SCHEMA.into(),
            payload: br#"{"schema":"x","schema":"y"}"#.to_vec(),
        }),
    };
    let result: Result<OpenReviewResponse, _> =
        call(&local, "ReviewService", "OpenReview", &bad).await;
    assert_eq!(result.unwrap_err().code(), Code::InvalidArgument);
    let foreign = RenderReviewRequest {
        repository: Some(reference),
        selection: Some(GenerateReviewRequest {
            repository: Some(RepositoryRef::default()),
            ..Default::default()
        }),
        format: ReviewOutputFormat::Text as i32,
        ..Default::default()
    };
    let result: Result<RenderReviewResponse, _> =
        call(&local, "ReviewService", "RenderReview", &foreign).await;
    assert_eq!(result.unwrap_err().code(), Code::InvalidArgument);
}

#[tokio::test]
async fn rpc_binds_governed_change_reuses_signed_done_and_supports_find_and_fresh_after_drift() {
    use atomic_core::types::Base32;

    let fixture = Fixture::new();
    let repo = Repository::open(fixture.dir.path()).unwrap();
    let governed = repo.effective_history(None).unwrap().last().unwrap().hash;
    let governed_b32 = governed.to_base32();
    let graph =
        atomic_core::change::provenance_graph::ProvenanceGraph::builder("rpc-governance", "test")
            .timestamp(1)
            .plan_id(&fixture.source)
            .add_change_explained(governed)
            .build();
    let provenance_hash = atomic_core::types::Hash::of(&graph.serialize().unwrap());
    repo.publish_provenance_checkpoint(
        &graph,
        atomic_core::change::session::SessionTurn {
            session_id: "rpc-governance".into(),
            turn_number: 0,
            goal: None,
            provenance_hash,
            change_hashes: vec![governed],
            previous_provenance: None,
            timestamp: 1,
            plan_id: Some(fixture.source.clone()),
            todos: vec![],
            boundary_start: None,
            boundary_end: None,
            outcome: None,
        },
    )
    .unwrap();
    drop(repo);

    let (service, reference) = fixture.connect().await;

    // 1. PrepareSourceReview with no explicit change binds automatically to the
    // single unambiguous governed change.
    let prepared = prepare(&service, &reference, &fixture.source).await;
    assert!(prepared.existing_review.is_none());
    let subject_val: Value =
        serde_json::from_slice(&prepared.subject.as_ref().unwrap().payload).unwrap();
    assert_eq!(subject_val["report"]["selection"]["kind"], "change");
    assert_eq!(subject_val["report"]["selection"]["value"], governed_b32);

    // 2. Open and sign the review.
    let opened_resp: OpenReviewResponse = call(
        &service,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(reference.clone()),
            meta: meta(),
            subject: prepared.subject.clone(),
        },
    )
    .await
    .unwrap();
    let opened: workflow::OpenReview =
        serde_json::from_slice(&opened_resp.review.unwrap().payload).unwrap();
    assert_eq!(opened.status, "in_progress");
    assert!(!opened.reused);
    fixture.finish(&opened.intent);
    {
        let repo = Repository::open(fixture.dir.path()).unwrap();
        let store = IdentityStore::open(&repo.dot_dir().join("identities")).unwrap();
        let detail = workflow::get(&repo, &opened.intent).unwrap();
        workflow::approve(
            &repo,
            &workflow::ReviewApprovalRequest {
                review: opened.intent.clone(),
                identity: fixture.identity.name.clone(),
                expected_subject: detail.subject.urn().unwrap(),
                expected_review_source_hash: detail.source_hash,
                confirm: true,
                accepted_findings: Default::default(),
            },
            &store,
        )
        .unwrap();
    }

    // 3. FindSourceReviews and PrepareSourceReview/OpenReview for the signed-done
    // source+change return the retained signed review instead of failing "already done".
    let found_resp: FindSourceReviewsResponse = call(
        &service,
        "ReviewService",
        "FindSourceReviews",
        &FindSourceReviewsRequest {
            repository: Some(reference.clone()),
            source_intent: fixture.source.clone(),
            change: Some(governed_b32.clone()),
        },
    )
    .await
    .unwrap();
    let found: Vec<workflow::RetainedSourceReview> =
        serde_json::from_slice(&found_resp.reviews.unwrap().payload).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].intent, opened.intent);
    assert_eq!(found[0].status, "done");
    assert!(found[0].signature_verified);
    assert!(found[0].currently_applicable);
    assert_eq!(found[0].match_kind, "exact_change");

    let prepared_done: PrepareSourceReviewResponse = call(
        &service,
        "ReviewService",
        "PrepareSourceReview",
        &PrepareSourceReviewRequest {
            repository: Some(reference.clone()),
            source_intent: fixture.source.clone(),
            change: Some(governed_b32.clone()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let existing: workflow::RetainedSourceReview =
        serde_json::from_slice(&prepared_done.existing_review.unwrap().payload).unwrap();
    assert_eq!(existing.intent, opened.intent);
    let reopened_resp: OpenReviewResponse = call(
        &service,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(reference.clone()),
            meta: meta(),
            subject: prepared_done.subject,
        },
    )
    .await
    .unwrap();
    let reopened: workflow::OpenReview =
        serde_json::from_slice(&reopened_resp.review.unwrap().payload).unwrap();
    assert_eq!(reopened.intent, opened.intent);
    assert_eq!(reopened.status, "done");
    assert!(reopened.reused);

    // 4. Content drift + fresh: true prepares and opens a new review without
    // rewriting the old signed review.
    {
        let repo = Repository::open(fixture.dir.path()).unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        std::fs::write(
            fixture.dir.path().join("lib.rs"),
            "pub fn answer() -> u8 { 43 }\n",
        )
        .unwrap();
        repo.record(
            wc,
            ChangeHeader::new("content drift after approval"),
            RecordOptions::new().with_all(true).enrich_kg(false),
        )
        .unwrap();
    }
    let fresh_prepared: PrepareSourceReviewResponse = call(
        &service,
        "ReviewService",
        "PrepareSourceReview",
        &PrepareSourceReviewRequest {
            repository: Some(reference.clone()),
            source_intent: fixture.source.clone(),
            change: Some(governed_b32.clone()),
            fresh: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(fresh_prepared.existing_review.is_none());
    let fresh_opened_resp: OpenReviewResponse = call(
        &service,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(reference.clone()),
            meta: meta(),
            subject: fresh_prepared.subject,
        },
    )
    .await
    .unwrap();
    let fresh_opened: workflow::OpenReview =
        serde_json::from_slice(&fresh_opened_resp.review.unwrap().payload).unwrap();
    assert_ne!(fresh_opened.intent, opened.intent);
    assert_eq!(fresh_opened.status, "in_progress");
    assert!(!fresh_opened.reused);
}

#[tokio::test]
async fn explicit_approval_checks_pins_and_replays_without_resigning() {
    if std::env::var_os("ATOMIC_REVIEW_SERVICE_CHILD").is_none() {
        let global = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "explicit_approval_checks_pins_and_replays_without_resigning",
                "--nocapture",
            ])
            .env("ATOMIC_REVIEW_SERVICE_CHILD", "1")
            .env("ATOMIC_CONFIG_DIR", global.path())
            .env_remove("ATOMIC_SESSION_ID")
            .env_remove("ATOMIC_AGENT_IDENTITY")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let fixture = Fixture::new();
    let (service, reference) = fixture.connect().await;
    let prepared = prepare(&service, &reference, &fixture.source).await;
    let opened: OpenReviewResponse = call(
        &service,
        "ReviewService",
        "OpenReview",
        &OpenReviewRequest {
            repository: Some(reference.clone()),
            meta: meta(),
            subject: prepared.subject,
        },
    )
    .await
    .unwrap();
    let opened: workflow::OpenReview =
        serde_json::from_slice(&opened.review.unwrap().payload).unwrap();
    let old: GetReviewResponse = call(
        &service,
        "ReviewService",
        "GetReview",
        &GetReviewRequest {
            repository: Some(reference.clone()),
            review_intent: opened.intent.clone(),
        },
    )
    .await
    .unwrap();
    fixture.finish(&opened.intent);
    let stale = ApproveReviewRequest {
        repository: Some(reference.clone()),
        meta: meta(),
        review_intent: opened.intent.clone(),
        identity: fixture.identity.name.clone(),
        expected_subject: old.subject_ref.clone(),
        expected_review_source_hash: old.source_hash,
        confirm: true,
        ..Default::default()
    };
    let result: Result<ApproveReviewResponse, _> =
        call(&service, "ReviewService", "ApproveReview", &stale).await;
    assert!(result
        .unwrap_err()
        .message()
        .contains("changed since inspection"));
    let detail: GetReviewResponse = call(
        &service,
        "ReviewService",
        "GetReview",
        &GetReviewRequest {
            repository: Some(reference.clone()),
            review_intent: opened.intent.clone(),
        },
    )
    .await
    .unwrap();
    let request = ApproveReviewRequest {
        meta: meta(),
        expected_review_source_hash: detail.source_hash,
        ..stale
    };
    let approved: ApproveReviewResponse =
        call(&service, "ReviewService", "ApproveReview", &request)
            .await
            .unwrap();
    {
        // Simulate a crash after the domain approval was durable but before the
        // service retained its response. The original prepared receipt remains.
        let repo = Repository::open(fixture.dir.path()).unwrap();
        let request_id = &request.meta.as_ref().unwrap().request_id;
        let path = repo
            .vault_list("review-service-requests/", None)
            .unwrap()
            .into_iter()
            .find(|entry| {
                entry
                    .path
                    .contains(&format!("/ApproveReview/{request_id}/"))
            })
            .unwrap()
            .path;
        let old = repo.vault_retrieve(&path).unwrap().unwrap();
        let mut receipt: Value = serde_json::from_slice(&old.content_bytes).unwrap();
        receipt["response"] = Value::Null;
        receipt["response_hash"] = Value::Null;
        repo.vault_store(
            &path,
            VaultEntryType::ToolResult,
            serde_json::to_vec(&receipt).unwrap(),
            "{}".into(),
        )
        .unwrap();
    }
    let repeated: ApproveReviewResponse =
        call(&service, "ReviewService", "ApproveReview", &request)
            .await
            .unwrap();
    assert!(repeated.meta.unwrap().replayed);
    assert_eq!(approved.approval, repeated.approval);
    let original: workflow::ApprovalResult =
        serde_json::from_slice(&approved.approval.unwrap().payload).unwrap();
    // A lost service response/receipt after the domain commit also resumes the
    // same original pinned approval, rather than issuing another signature.
    let resumed: ApproveReviewResponse = call(
        &service,
        "ReviewService",
        "ApproveReview",
        &ApproveReviewRequest {
            meta: meta(),
            ..request
        },
    )
    .await
    .unwrap();
    let resumed: workflow::ApprovalResult =
        serde_json::from_slice(&resumed.approval.unwrap().payload).unwrap();
    assert_eq!(original.approval, resumed.approval);
    let repo = Repository::open_readonly(fixture.dir.path()).unwrap();
    assert_eq!(
        repo.vault_manifest().unwrap().intents[&fixture.source].status,
        "done"
    );
    assert_eq!(repo.review_workflow_approvals().unwrap().len(), 1);
    drop(repo);
    let store = IdentityStore::open_default_existing().unwrap();
    let pair = KeyPair::generate();
    let job_id = uuid::Uuid::new_v4().to_string();
    let agent = Identity::builder(format!("review-{job_id}"))
        .identity_type(atomic_identity::identity::IdentityType::Agent)
        .public_key(pair.public.clone())
        .delegated_by(fixture.identity.id)
        .build()
        .unwrap();
    store.save_with_keypair(&agent, &pair, None).unwrap();
    let delegation = atomic_identity::delegation::Delegation::new(
        &fixture.identity,
        &agent,
        atomic_identity::delegation::DelegationScope::read_only(),
    );
    let repo = Repository::open_readonly(fixture.dir.path()).unwrap();
    let dir = repo.dot_dir().join("review-jobs").join(&job_id);
    std::fs::create_dir_all(&dir).unwrap();
    let job = json!({"schema":"atomic.review-job.v1","id":job_id,"issuer":fixture.identity.name,
        "reviewer":agent.name,"reviewer_did":atomic_canonical::did::did_for_public_key(&agent.public_key),
        "delegation":delegation.id.to_base32(),"expires_at":"2030-01-01T00:00:00Z",
        "workdir":fixture.dir.path(),"runner":"retired-test-runner","scope":{"project":repo.project_id().unwrap().to_urn()},
        "credentials_retired":false,"phase":"running"});
    let mut owner = job.clone();
    owner["schema"] = json!("atomic.review-job-ownership.v1");
    owner["job"] = json!(job_id);
    let issuer_pair = store.load_keypair(&fixture.identity.id, None).unwrap();
    let owner = atomic_canonical::proof::attest_value(owner, &fixture.identity, &issuer_pair);
    std::fs::write(dir.join("owner.json"), serde_json::to_vec(&owner).unwrap()).unwrap();
    let mut forged = job.clone();
    forged["runner"] = json!("changed-after-signing");
    std::fs::write(dir.join("job.json"), serde_json::to_vec(&forged).unwrap()).unwrap();
    drop(repo);
    let cancellation = CancelReviewJobRequest {
        repository: Some(reference.clone()),
        meta: meta(),
        job_id,
    };
    let refused: Result<CancelReviewJobResponse, _> =
        call(&service, "ReviewService", "CancelReviewJob", &cancellation).await;
    assert!(refused.unwrap_err().message().contains("signed ownership"));
    assert!(store.load_keypair(&agent.id, None).is_ok());
    std::fs::write(dir.join("job.json"), serde_json::to_vec(&job).unwrap()).unwrap();
    let cancellation = CancelReviewJobRequest {
        meta: meta(),
        ..cancellation
    };
    let cancelled: CancelReviewJobResponse =
        call(&service, "ReviewService", "CancelReviewJob", &cancellation)
            .await
            .unwrap();
    let value: Value = serde_json::from_slice(&cancelled.job.as_ref().unwrap().payload).unwrap();
    assert_eq!(value["phase"], "cancelled");
    assert_eq!(value["credentials_retired"], true);
    assert!(store.load_keypair(&agent.id, None).is_err());
    assert!(store.load(&agent.id).is_ok());
    let repeated: CancelReviewJobResponse =
        call(&service, "ReviewService", "CancelReviewJob", &cancellation)
            .await
            .unwrap();
    assert!(repeated.meta.unwrap().replayed);
    assert_eq!(cancelled.job, repeated.job);
}

#[tokio::test]
#[ignore = "requires ATOMIC_REVIEW_NODE_ADDON and ATOMIC_REVIEW_NODE_PACKAGE; no runtime is installed"]
async fn node_descriptor_client_consumes_the_complete_review_surface() {
    let fixture = Fixture::new();
    let output = std::process::Command::new("node")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/review_node_smoke.mjs"
        ))
        .env("ATOMIC_REVIEW_TEST_ROOT", fixture.dir.path())
        .env("ATOMIC_REVIEW_TEST_SOURCE", &fixture.source)
        .env("ATOMIC_REVIEW_TEST_VIEW", &fixture.view)
        .env_remove("ATOMIC_SESSION_ID")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
