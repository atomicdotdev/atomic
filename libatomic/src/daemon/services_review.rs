//! Recorded-source AST generation, shared by the embedded and transport services.
use super::state::{repository_error, DaemonState};
use crate::{
    atomic::*,
    review::{ReviewError, ReviewRequest},
};
use std::sync::Arc;
use tonic::{Request, Response, Status};

pub struct ReviewImpl {
    pub state: Arc<DaemonState>,
}

fn error(error: ReviewError) -> Status {
    match error {
        ReviewError::InvalidArgument { message } => Status::invalid_argument(message),
        ReviewError::ChangeNotFound { hash } => {
            Status::not_found(format!("Change not found: {hash}"))
        }
        ReviewError::Repository(error) => repository_error(error),
        other => Status::internal(other.to_string()),
    }
}

#[tonic::async_trait]
impl review_service_server::ReviewService for ReviewImpl {
    async fn generate_review(
        &self,
        request: Request<GenerateReviewRequest>,
    ) -> Result<Response<GenerateReviewResponse>, Status> {
        let request = request.into_inner();
        let reference = request
            .repository
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("repository reference is required"))?;
        let handle = self.state.resolve(reference)?;
        self.state.log_rpc("GenerateReview", Some(&handle));
        let gate_handle = handle.clone();
        let _gate = gate_handle.exclusive().await;
        let options = ReviewRequest {
            turn: request.turn,
            intent: request.intent,
            change: request.change,
            view: request.view,
            from: request.from_view,
            to: request.to_view,
            findings: request.findings,
            risk_profile: request.risk_profile,
            session_id: request.session_id,
        };
        let payload = tokio::task::spawn_blocking(move || {
            let repo = handle.repository_readonly()?;
            let report = crate::review::incremental::resolve(&repo, &options).map_err(error)?;
            serde_json::to_vec(&report)
                .map_err(|error| Status::internal(format!("review report encode: {error}")))
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))??;
        Ok(Response::new(GenerateReviewResponse {
            report: Some(VersionedBytes {
                schema: crate::review::REPORT_SCHEMA.into(),
                payload,
            }),
        }))
    }
}
