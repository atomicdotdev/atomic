//! InitRepository is a mutation: it carries the request metadata and its
//! response echoes the request id, as the contract asks of every mutation.

use std::sync::Arc;

use libatomic::daemon::services::DaemonImpl;
use libatomic::daemon::state::DaemonState;
use libatomic::proto::daemon_service_server::DaemonService;
use libatomic::proto::{InitRepositoryRequest, RequestMeta};

#[tokio::test]
async fn init_repository_echoes_the_request_id() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("fresh");
    let daemon = DaemonImpl {
        state: Arc::new(DaemonState::new()),
    };
    let request_id = "8d2f6c1e-5f0a-4c3b-9d7e-2a1b3c4d5e6f".to_string();

    let response = daemon
        .init_repository(tonic::Request::new(InitRepositoryRequest {
            path: path.display().to_string(),
            meta: Some(RequestMeta {
                request_id: request_id.clone(),
                ..Default::default()
            }),
        }))
        .await
        .unwrap()
        .into_inner();

    assert!(response.repository.is_some());
    let meta = response
        .meta
        .expect("a mutation's response carries its metadata");
    assert_eq!(meta.request_id, request_id);
    assert!(!meta.replayed);
    assert!(path.join(".atomic").exists());
}
