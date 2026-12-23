//! Request identity lives at the service boundary. Domain operations already
//! resume pinned opens/approvals; a prepared receipt closes the crash/retry gap.
use atomic_core::pristine::VaultEntryType;
use atomic_repository::Repository;
use prost::Message;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tonic::{Request, Status};

use super::super::state::repository_error;
use crate::atomic::{RequestMeta, ResponseMeta};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema: String,
    fingerprint: String,
    response: Option<String>,
    response_hash: Option<String>,
}

#[derive(Clone, Copy)]
struct TrustedLocalReview;

pub(super) fn request<T>(input: T) -> Request<T> {
    let mut request = Request::new(input);
    request.extensions_mut().insert(TrustedLocalReview);
    request
}

pub(super) fn local<T>(request: &Request<T>) -> Result<(), Status> {
    // Transport hosts must also enforce the descriptor's LOCAL caller class.
    // Never treat restricted bearer/sandbox requests as trusted local signing.
    if request.extensions().get::<TrustedLocalReview>().is_none()
        || request.metadata().contains_key("authorization")
        || request
            .metadata()
            .contains_key("x-atomic-sandbox-token-bin")
    {
        return Err(Status::permission_denied(
            "review mutation requires a trusted local caller",
        ));
    }
    Ok(())
}

pub(super) fn metadata(meta: Option<&RequestMeta>) -> Result<&RequestMeta, Status> {
    let meta = meta.ok_or_else(|| Status::invalid_argument("request metadata is required"))?;
    let uuid = uuid::Uuid::parse_str(&meta.request_id)
        .map_err(|_| Status::invalid_argument("request_id must be a canonical UUID v4"))?;
    if uuid.get_version_num() != 4 || uuid.to_string() != meta.request_id {
        return Err(Status::invalid_argument(
            "request_id must be a canonical UUID v4",
        ));
    }
    if let Some(time) = &meta.observed_at {
        if !(-62135596800..=253402300799).contains(&time.seconds)
            || !(0..1_000_000_000).contains(&time.nanos)
        {
            return Err(Status::invalid_argument("invalid caller observation time"));
        }
    }
    Ok(meta)
}

pub(super) fn run<T: Message + Default>(
    repo: &Repository,
    method: &str,
    meta: &RequestMeta,
    input: Value,
    action: impl FnOnce() -> Result<T, Status>,
) -> Result<(T, ResponseMeta), Status> {
    let result = (|| {
        let _boundary = repo.lock_review_publication().map_err(repository_error)?;
        let root = blake3::hash(repo.root().to_string_lossy().as_bytes()).to_hex();
        let path = format!(
            "review-service-requests/{root}/{method}/{}/request.md",
            meta.request_id
        );
        let fingerprint = atomic_canonical::hash::content_hash(
            &json!({"method":method,"input":input,"observed_at":meta.observed_at.as_ref().map(|time| (time.seconds,time.nanos))}),
        );
        let old = repo.vault_retrieve(&path).map_err(repository_error)?;
        let replayed = old.is_some();
        if let Some(old) = old {
            let value = atomic_canonical::jcs::admit_document(&old.content_bytes)
                .map_err(|error| Status::data_loss(error.to_string()))?;
            let receipt: Receipt = serde_json::from_value(value)
                .map_err(|error| Status::data_loss(error.to_string()))?;
            if receipt.schema != "atomic.review.request.v1"
                || receipt.response.is_some() != receipt.response_hash.is_some()
            {
                return Err(Status::data_loss(
                    "unsupported or inconsistent review request receipt",
                ));
            }
            if receipt.fingerprint != fingerprint {
                return Err(Status::already_exists(
                    "IDEMPOTENCY_MISMATCH: request_id was used with different review inputs",
                ));
            }
            if let Some(response) = receipt.response {
                let bytes = data_encoding::BASE64
                    .decode(response.as_bytes())
                    .map_err(|error| Status::data_loss(error.to_string()))?;
                if receipt.response_hash.as_deref() != Some(blake3::hash(&bytes).to_hex().as_str())
                {
                    return Err(Status::data_loss(
                        "review request receipt response hash mismatch",
                    ));
                }
                let response = T::decode(bytes.as_slice())
                    .map_err(|error| Status::data_loss(error.to_string()))?;
                return Ok((
                    response,
                    ResponseMeta {
                        request_id: meta.request_id.clone(),
                        replayed: true,
                        snapshot: None,
                    },
                ));
            }
        } else {
            store(
                repo,
                &path,
                &Receipt {
                    schema: "atomic.review.request.v1".into(),
                    fingerprint: fingerprint.clone(),
                    response: None,
                    response_hash: None,
                },
            )?;
        }
        let response = action()?;
        let bytes = response.encode_to_vec();
        store(
            repo,
            &path,
            &Receipt {
                schema: "atomic.review.request.v1".into(),
                fingerprint,
                response: Some(data_encoding::BASE64.encode(&bytes)),
                response_hash: Some(blake3::hash(&bytes).to_hex().to_string()),
            },
        )?;
        Ok((
            response,
            ResponseMeta {
                request_id: meta.request_id.clone(),
                replayed,
                snapshot: None,
            },
        ))
    })();
    result.map_err(|status| {
        use crate::atomic::{ErrorCode, ErrorInfo};
        let mut info = ErrorInfo::decode(status.details())
            .ok()
            .filter(|info| info.code != crate::atomic::ErrorCode::Unspecified as i32)
            .unwrap_or_else(|| ErrorInfo {
                code: match status.code() {
                    tonic::Code::AlreadyExists => ErrorCode::IdempotencyMismatch,
                    tonic::Code::InvalidArgument => ErrorCode::InvalidArgument,
                    tonic::Code::FailedPrecondition => ErrorCode::PreconditionFailed,
                    tonic::Code::PermissionDenied => ErrorCode::Forbidden,
                    tonic::Code::NotFound => ErrorCode::NotFound,
                    _ => ErrorCode::Internal,
                } as i32,
                message: status.message().to_string(),
                ..Default::default()
            });
        info.request_id = Some(meta.request_id.clone());
        Status::with_details(status.code(), status.message(), info.encode_to_vec().into())
    })
}

fn store(repo: &Repository, path: &str, receipt: &Receipt) -> Result<(), Status> {
    repo.vault_store(
        path,
        VaultEntryType::ToolResult,
        serde_json::to_vec(receipt).map_err(|error| Status::internal(error.to_string()))?,
        "{}".into(),
    )
    .map(|_| ())
    .map_err(repository_error)
}
