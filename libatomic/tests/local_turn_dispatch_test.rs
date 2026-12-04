//! The embedded byte route must use the existing lifecycle/provenance engine,
//! not a second recorder or a CLI subprocess.
use atomic_repository::Repository;
use libatomic::atomic::provenance_service_server::ProvenanceService;
use libatomic::{
    atomic::*,
    daemon::{services_agent::ProvenanceImpl, state::DaemonState},
    LocalService,
};
use prost::Message;
use serde_json::json;
use std::sync::Arc;
use tonic::{Code, Request};

const METHOD: &str = "/atomic.ProvenanceService/DispatchTurnEvent";

async fn resolve(service: &LocalService, root: &std::path::Path) -> RepositoryRef {
    let bytes = service
        .call(
            "/atomic.DaemonService/ResolveRepository",
            &ResolveRepositoryRequest {
                path: root.to_string_lossy().into_owned(),
            }
            .encode_to_vec(),
        )
        .await
        .unwrap();
    ResolveRepositoryResponse::decode(bytes.as_slice())
        .unwrap()
        .repository
        .unwrap()
}

fn event(reference: &RepositoryRef, name: &str) -> DispatchTurnEventRequest {
    DispatchTurnEventRequest {
        repository: Some(reference.clone()),
        agent_id: "opencode".into(),
        agent_display_name: Some("OpenCode".into()),
        event: Some(TurnEventBody {
            session_id: "embedded-lifecycle".into(),
            event_type: name.into(),
            timestamp: Some(prost_types::Timestamp {
                seconds: chrono::Utc::now().timestamp(),
                nanos: 0,
            }),
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn fire(
    service: &LocalService,
    request: &DispatchTurnEventRequest,
) -> DispatchTurnEventResponse {
    DispatchTurnEventResponse::decode(
        service
            .call(METHOD, &request.encode_to_vec())
            .await
            .unwrap()
            .as_slice(),
    )
    .unwrap()
}

#[tokio::test]
async fn embedded_lifecycle_records_provenance_and_keeps_repositories_isolated() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    let base = repo.current_view().to_string();
    drop(repo);
    let other = tempfile::tempdir().unwrap();
    drop(Repository::init(other.path()).unwrap());
    let service = LocalService::new();
    let reference = resolve(&service, dir.path()).await;
    let _other = resolve(&service, other.path()).await;
    let mut start = event(&reference, "session_start");
    let request_id = uuid::Uuid::new_v4().to_string();
    start.meta = Some(RequestMeta {
        request_id: request_id.clone(),
        ..Default::default()
    });
    start.event.as_mut().unwrap().raw_json =
        Some(serde_json::to_vec(&json!({"model":"fixture-model","provider":"test"})).unwrap());
    let response = fire(&service, &start).await;
    assert!(!response.recorded);
    assert_eq!(response.meta.unwrap().request_id, request_id);
    let repo = Repository::open_readonly(dir.path()).unwrap();
    let view = repo.current_view().to_string();
    assert_ne!(view, base);
    drop(repo);
    let mut turn = event(&reference, "turn_start");
    turn.event.as_mut().unwrap().prompt = Some("Record an embedded lifecycle fixture".into());
    fire(&service, &turn).await;
    let path = dir.path().join("turn.txt");
    let mut tool = event(&reference, "pre_tool_use");
    let body = tool.event.as_mut().unwrap();
    body.tool_name = Some("Write".into());
    body.tool_use_id = Some("fixture-write".into());
    body.raw_json = Some(serde_json::to_vec(&json!({"tool_input":{"file_path":path,"content":"embedded lifecycle\n"},"tool_response":{"success":true}})).unwrap());
    fire(&service, &tool).await;
    std::fs::write(&path, "embedded lifecycle\n").unwrap();
    tool.event.as_mut().unwrap().event_type = "post_tool_use".into();
    fire(&service, &tool).await;
    let recorded = fire(&service, &event(&reference, "turn_end")).await;
    assert!(recorded.recorded, "{recorded:?}");
    assert!(recorded.files.iter().any(|path| path == "turn.txt"));
    let recorded_hash = recorded.change_hash.unwrap();
    let repo = Repository::open_readonly(dir.path()).unwrap();
    let hash = repo
        .effective_history(Some(&view))
        .unwrap()
        .last()
        .unwrap()
        .hash;
    assert_eq!(hash.0.as_slice(), recorded_hash.value.as_slice());
    assert_eq!(
        repo.get_file_content_on_view("turn.txt", &view)
            .unwrap()
            .unwrap(),
        b"embedded lifecycle\n"
    );
    let graphs = repo.find_provenance_for_change(&hash).unwrap();
    assert!(!graphs.is_empty());
    drop(repo);
    fire(&service, &event(&reference, "session_end")).await;
    assert_eq!(
        Repository::open_readonly(dir.path())
            .unwrap()
            .current_view(),
        view
    );
    let repo = Repository::open_readonly(other.path()).unwrap();
    assert_eq!(repo.current_view(), base);
    assert!(repo.effective_history(None).unwrap().is_empty());
}

#[tokio::test]
async fn embedded_dispatch_rejects_invalid_and_unsafe_inputs_without_starting_sessions() {
    let dir = tempfile::tempdir().unwrap();
    drop(Repository::init(dir.path()).unwrap());
    let service = LocalService::new();
    let reference = resolve(&service, dir.path()).await;
    assert_eq!(
        service.call(METHOD, &[0xff]).await.unwrap_err().code(),
        Code::InvalidArgument
    );
    assert_eq!(
        service.call(METHOD, &[]).await.unwrap_err().code(),
        Code::InvalidArgument
    );
    let mut requests = Vec::new();
    let mut unknown = event(&reference, "session_start");
    unknown.agent_id = "unregistered-fixture-agent".into();
    requests.push(unknown);
    let mut missing = event(&reference, "session_start");
    missing.event = None;
    requests.push(missing);
    requests.push(event(&reference, "invalid-event"));
    for id in [
        "".to_string(),
        " ".to_string(),
        "../escape".to_string(),
        "a/b".to_string(),
        "a\\b".to_string(),
        "a\0b".to_string(),
        "界".repeat(100),
    ] {
        let mut request = event(&reference, "session_start");
        request.event.as_mut().unwrap().session_id = id;
        requests.push(request);
    }
    let mut parent = event(&reference, "session_start");
    parent.event.as_mut().unwrap().parent_session_id = Some("../parent".into());
    requests.push(parent);
    for (seconds, nanos) in [
        (0, -1),
        (0, 1_000_000_000),
        (253402300800, 0),
        (-62135596801, 0),
    ] {
        let mut request = event(&reference, "session_start");
        request.event.as_mut().unwrap().timestamp = Some(prost_types::Timestamp { seconds, nanos });
        requests.push(request);
    }
    for raw in [vec![], vec![255], b"{".to_vec()] {
        let mut request = event(&reference, "session_start");
        request.event.as_mut().unwrap().raw_json = Some(raw);
        requests.push(request);
    }
    for request in requests {
        let error = service
            .call(METHOD, &request.encode_to_vec())
            .await
            .unwrap_err();
        assert_eq!(error.code(), Code::InvalidArgument, "{error}");
    }
    assert!(!dir.path().join(".atomic/sessions").exists());
    assert!(Repository::open_readonly(dir.path())
        .unwrap()
        .effective_history(None)
        .unwrap()
        .is_empty());
}

#[tokio::test]
async fn embedded_and_shared_handlers_keep_validation_errors_in_parity() {
    let dir = tempfile::tempdir().unwrap();
    drop(Repository::init(dir.path()).unwrap());
    let local = LocalService::new();
    let reference = resolve(&local, dir.path()).await;
    let state = Arc::new(DaemonState::new());
    let shared_reference = state
        .register(dir.path().canonicalize().unwrap())
        .repository_ref();
    let shared = ProvenanceImpl { state };
    let request = event(&reference, "bad-event");
    let local_error = local
        .call(METHOD, &request.encode_to_vec())
        .await
        .unwrap_err();
    let shared_error = shared
        .dispatch_turn_event(Request::new(DispatchTurnEventRequest {
            repository: Some(shared_reference),
            ..request
        }))
        .await
        .unwrap_err();
    assert_eq!(local_error.code(), shared_error.code());
    assert_eq!(local_error.message(), shared_error.message());
    assert_eq!(
        shared
            .dispatch_turn_event(Request::new(DispatchTurnEventRequest::default()))
            .await
            .unwrap_err()
            .code(),
        Code::InvalidArgument
    );
    let foreign = LocalService::new()
        .call(METHOD, &event(&reference, "session_start").encode_to_vec())
        .await
        .unwrap_err();
    assert_eq!(foreign.code(), Code::NotFound);
}
