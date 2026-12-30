//! Full review surface, shared by embedded Node calls and transport adapters.
mod mutation;

use super::sandbox_grants::SandboxGrant;
use super::state::{repository_error, DaemonState};
use crate::{
    atomic::*,
    review::{self, workflow, ReviewError, ReviewRequest},
};
use atomic_repository::Repository;
use serde::Serialize;
use std::sync::Arc;
use tonic::{Request, Response, Status};

pub struct ReviewImpl {
    pub state: Arc<DaemonState>,
}

/// Only the in-process dispatcher can stamp this context. No network header can
/// turn a transport request into permission to use host-local signing keys.
pub(crate) fn local_request<T>(input: T) -> Request<T> {
    mutation::request(input)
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

fn bundle(schema: &str, value: &impl Serialize) -> Result<Option<VersionedBytes>, Status> {
    Ok(Some(VersionedBytes {
        schema: schema.into(),
        payload: serde_json::to_vec(value).map_err(|error| Status::internal(error.to_string()))?,
    }))
}

fn options(request: GenerateReviewRequest) -> ReviewRequest {
    ReviewRequest {
        turn: request.turn,
        intent: request.intent,
        change: request.change,
        view: request.view,
        from: request.from_view,
        to: request.to_view,
        findings: request.findings,
        risk_profile: request.risk_profile,
        session_id: request.session_id,
    }
}

impl ReviewImpl {
    async fn run<T: Send + 'static>(
        &self,
        reference: Option<RepositoryRef>,
        method: &'static str,
        write: bool,
        action: impl FnOnce(&Repository) -> Result<T, Status> + Send + 'static,
    ) -> Result<Response<T>, Status> {
        let reference = reference
            .ok_or_else(|| Status::invalid_argument("repository reference is required"))?;
        let handle = self.state.resolve(&reference)?;
        self.state.log_rpc(method, Some(&handle));
        let guard = handle.exclusive_owned().await;
        tokio::task::spawn_blocking(move || {
            // A cancelled client cannot release repository exclusion while the
            // blocking operation is still executing or materializing effects.
            let _guard = guard;
            let repo = if write {
                handle.repository()?
            } else {
                handle.repository_readonly()?
            };
            action(&repo)
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))?
        .map(Response::new)
    }
}

#[tonic::async_trait]
impl review_service_server::ReviewService for ReviewImpl {
    async fn generate_review(
        &self,
        request: Request<GenerateReviewRequest>,
    ) -> Result<Response<GenerateReviewResponse>, Status> {
        let mut request = request.into_inner();
        self.run(
            request.repository.take(),
            "GenerateReview",
            false,
            move |repo| {
                let report =
                    review::incremental::resolve(repo, &options(request)).map_err(error)?;
                Ok(GenerateReviewResponse {
                    report: bundle(review::REPORT_SCHEMA, &report)?,
                })
            },
        )
        .await
    }

    async fn render_review(
        &self,
        request: Request<RenderReviewRequest>,
    ) -> Result<Response<RenderReviewResponse>, Status> {
        let request = request.into_inner();
        let html = match ReviewOutputFormat::try_from(request.format) {
            Ok(ReviewOutputFormat::Html) => true,
            Ok(ReviewOutputFormat::Text) => false,
            _ => {
                return Err(Status::invalid_argument(
                    "select text or HTML review output",
                ))
            }
        };
        let mut selection = request.selection.unwrap_or_default();
        if selection.repository.is_some() && selection.repository != request.repository {
            return Err(Status::invalid_argument(
                "render selection belongs to another repository",
            ));
        }
        selection.repository = None;
        self.run(request.repository, "RenderReview", false, move |repo| {
            let (_, content) = workflow::render(repo, &options(selection), html, request.details)
                .map_err(error)?;
            Ok(RenderReviewResponse {
                content,
                media_type: if html {
                    "text/html; charset=utf-8"
                } else {
                    "text/plain; charset=utf-8"
                }
                .into(),
            })
        })
        .await
    }

    async fn prepare_source_review(
        &self,
        request: Request<PrepareSourceReviewRequest>,
    ) -> Result<Response<PrepareSourceReviewResponse>, Status> {
        let request = request.into_inner();
        self.run(
            request.repository,
            "PrepareSourceReview",
            false,
            move |repo| {
                let plan = workflow::prepare(
                    repo,
                    &workflow::SourceReviewRequest {
                        source: request.source_intent,
                        change: request.change,
                        findings: request.findings,
                        fresh: request.fresh,
                    },
                )
                .map_err(error)?;
                let existing_review = plan
                    .existing_review
                    .as_ref()
                    .map(|retained| bundle(workflow::RETAINED_SCHEMA, retained))
                    .transpose()?
                    .flatten();
                Ok(PrepareSourceReviewResponse {
                    subject_ref: plan.subject.urn().map_err(repository_error)?,
                    report_hash: plan.subject.report_hash.clone(),
                    subject: bundle(workflow::SUBJECT_SCHEMA, &plan.subject)?,
                    markdown: plan.template,
                    existing_review,
                })
            },
        )
        .await
    }

    async fn find_source_reviews(
        &self,
        request: Request<FindSourceReviewsRequest>,
    ) -> Result<Response<FindSourceReviewsResponse>, Status> {
        let request = request.into_inner();
        if request.source_intent.trim().is_empty() {
            return Err(Status::invalid_argument("source intent is required"));
        }
        self.run(
            request.repository,
            "FindSourceReviews",
            false,
            move |repo| {
                let reviews = workflow::find_source_reviews(
                    repo,
                    &request.source_intent,
                    request.change.as_deref(),
                )
                .map_err(error)?;
                Ok(FindSourceReviewsResponse {
                    reviews: bundle(workflow::LOOKUP_SCHEMA, &reviews)?,
                })
            },
        )
        .await
    }

    async fn get_review(
        &self,
        request: Request<GetReviewRequest>,
    ) -> Result<Response<GetReviewResponse>, Status> {
        let request = request.into_inner();
        if request.review_intent.trim().is_empty() {
            return Err(Status::invalid_argument("review intent is required"));
        }
        self.run(request.repository, "GetReview", false, move |repo| {
            let detail = workflow::get(repo, &request.review_intent).map_err(error)?;
            Ok(GetReviewResponse {
                subject_ref: detail.subject.urn().map_err(repository_error)?,
                source_hash: detail.source_hash.clone(),
                detail: bundle(workflow::DETAIL_SCHEMA, &detail)?,
            })
        })
        .await
    }

    async fn inspect_reviews(
        &self,
        request: Request<InspectReviewsRequest>,
    ) -> Result<Response<InspectReviewsResponse>, Status> {
        self.run(
            request.into_inner().repository,
            "InspectReviews",
            false,
            move |repo| {
                Ok(InspectReviewsResponse {
                    inventory: bundle(
                        workflow::INVENTORY_SCHEMA,
                        &workflow::inspect(repo).map_err(error)?,
                    )?,
                })
            },
        )
        .await
    }

    async fn open_review(
        &self,
        request: Request<OpenReviewRequest>,
    ) -> Result<Response<OpenReviewResponse>, Status> {
        // A sandbox principal opens the review on its own granted view —
        // the materialization is view-scoped and attributed to the sandbox,
        // never to a host credential. The human approval (ApproveReview)
        // below remains trusted-local only.
        let sandbox_scoped = request
            .metadata()
            .contains_key("x-atomic-sandbox-token-bin")
            || request.extensions().get::<SandboxGrant>().is_some();
        if !sandbox_scoped {
            mutation::local(&request)?;
        }
        let request = request.into_inner();
        mutation::metadata(request.meta.as_ref())?;
        let subject = request
            .subject
            .ok_or_else(|| Status::invalid_argument("pinned review subject is required"))?;
        if subject.schema != workflow::SUBJECT_SCHEMA
            || subject.payload.len() > workflow::MAX_DOCUMENT_BYTES
        {
            return Err(Status::invalid_argument(
                "unsupported or oversized review subject",
            ));
        }
        let subject: workflow::ReviewSubject = tokio::task::spawn_blocking(move || {
            let admitted = atomic_canonical::jcs::admit_document(&subject.payload)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
            serde_json::from_value(admitted)
                .map_err(|error| Status::invalid_argument(error.to_string()))
        })
        .await
        .map_err(|error| Status::internal(error.to_string()))??;
        let meta = request.meta.expect("validated metadata");
        self.run(request.repository, "OpenReview", true, move |repo| {
            let (mut response, response_meta) = mutation::run(
                repo,
                "OpenReview",
                &meta,
                serde_json::to_value(&subject)
                    .map_err(|error| Status::invalid_argument(error.to_string()))?,
                || {
                    let opened = workflow::open(repo, &subject).map_err(error)?;
                    Ok(OpenReviewResponse {
                        review: bundle(workflow::OPEN_SCHEMA, &opened)?,
                        meta: None,
                    })
                },
            )?;
            response.meta = Some(response_meta);
            Ok(response)
        })
        .await
    }

    async fn approve_review(
        &self,
        request: Request<ApproveReviewRequest>,
    ) -> Result<Response<ApproveReviewResponse>, Status> {
        mutation::local(&request)?;
        let request = request.into_inner();
        mutation::metadata(request.meta.as_ref())?;
        if !request.confirm
            || request.identity.trim().is_empty()
            || request.review_intent.trim().is_empty()
            || request.expected_subject.is_empty()
            || request.expected_review_source_hash.is_empty()
        {
            return Err(Status::invalid_argument("approval requires explicit human confirmation, local identity and exact review pins"));
        }
        let input = workflow::ReviewApprovalRequest {
            review: request.review_intent,
            identity: request.identity,
            expected_subject: request.expected_subject,
            expected_review_source_hash: request.expected_review_source_hash,
            confirm: request.confirm,
            accepted_findings: request.accepted_findings.into_iter().collect(),
        };
        let meta = request.meta.expect("validated metadata");
        self.run(request.repository, "ApproveReview", true, move |repo| {
            let (mut response, response_meta) = mutation::run(
                repo,
                "ApproveReview",
                &meta,
                serde_json::to_value(&input)
                    .map_err(|error| Status::invalid_argument(error.to_string()))?,
                || {
                    let store = atomic_identity::IdentityStore::open_default_existing()
                        .map_err(|error| Status::failed_precondition(error.to_string()))?;
                    let approved = workflow::approve(repo, &input, &store).map_err(error)?;
                    Ok(ApproveReviewResponse {
                        approval: bundle(workflow::APPROVAL_SCHEMA, &approved)?,
                        meta: None,
                    })
                },
            )?;
            response.meta = Some(response_meta);
            Ok(response)
        })
        .await
    }

    async fn cancel_review_job(
        &self,
        request: Request<CancelReviewJobRequest>,
    ) -> Result<Response<CancelReviewJobResponse>, Status> {
        mutation::local(&request)?;
        let request = request.into_inner();
        mutation::metadata(request.meta.as_ref())?;
        let id = uuid::Uuid::parse_str(&request.job_id)
            .map_err(|_| Status::invalid_argument("legacy job_id must be a UUID"))?
            .to_string();
        let meta = request.meta.expect("validated metadata");
        self.run(request.repository, "CancelReviewJob", true, move |repo| {
            let (mut response, response_meta) = mutation::run(
                repo,
                "CancelReviewJob",
                &meta,
                serde_json::json!({"job_id":id}),
                || {
                    let store = atomic_identity::IdentityStore::open_default_existing()
                        .map_err(|error| Status::failed_precondition(error.to_string()))?;
                    let job = review::legacy_job::cancel(repo, &id, &store).map_err(error)?;
                    Ok(CancelReviewJobResponse {
                        job: bundle(workflow::JOB_SCHEMA, &job)?,
                        meta: None,
                    })
                },
            )?;
            response.meta = Some(response_meta);
            Ok(response)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelling_review_request_does_not_release_blocking_repository_guard() {
        let dir = tempfile::tempdir().unwrap();
        drop(Repository::init(dir.path()).unwrap());
        let state = Arc::new(DaemonState::new());
        let handle = state.register(dir.path().canonicalize().unwrap());
        let reference = handle.repository_ref();
        let (started, observed) = tokio::sync::oneshot::channel();
        let (release, wait) = std::sync::mpsc::channel();
        let task = tokio::spawn(async move {
            ReviewImpl { state }
                .run(Some(reference), "ReviewGuardTest", false, move |_repo| {
                    let _ = started.send(());
                    wait.recv().unwrap();
                    Ok(())
                })
                .await
        });
        observed.await.unwrap();
        task.abort();
        let _ = task.await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), handle.exclusive())
                .await
                .is_err()
        );
        release.send(()).unwrap();
        let _guard = handle.exclusive().await;
    }
}
