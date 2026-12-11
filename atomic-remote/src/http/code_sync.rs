//! Client transport for the single `/code` git-shaped sync protocol.
//!
//! This is the client counterpart to the server's `/code` handler: all of
//! `atomic push`/`pull`/`clone` move objects and refs through **one** endpoint —
//! the remote's `base_url` (`…/projects/{slug}/code`) — using the header-
//! negotiated binary [`SyncPack`]/[`SyncWants`] format from [`atomic_objects`].
//! It replaces the per-object REST calls (`put_object`, `get_object`,
//! `put_view_ref`, …) for transport; those RESTful URLs remain only as
//! read-only WebUI surfaces.
//!
//! - [`HttpRemote::sync_push`] `POST`s a [`SyncPack`] (objects + ref CAS moves).
//! - [`HttpRemote::sync_pull`] `GET`s with a [`SyncWants`] body and decodes the
//!   returned [`SyncPack`] (the objects the client is missing + ref targets).

use atomic_objects::{
    SyncError, SyncPack, SyncWants, PROTOCOL_HEADER, PROTOCOL_SYNC_V1, SYNC_MEDIA_TYPE,
};
use reqwest::header::{CONTENT_TYPE, HeaderMap};
use reqwest::StatusCode;
use serde::Deserialize;

use super::HttpRemote;
use crate::error::{RemoteError, RemoteResult};

/// Diagnose a `/code` response that cannot be a sync pack, so a wrong URL
/// is reported as such instead of as a decode or version failure.
///
/// Returns `Some(error)` when the response proves the address is not a
/// repository code endpoint: a 404 (nothing at this path), or a 200 whose
/// body is an HTML page rather than pack bytes. Returns `None` when the
/// response could still be a legitimate pack (leave the error to the
/// decoder). The message wording is standardized in
/// [`RemoteError::InvalidRepoAddress`]'s display — this function only
/// decides *that* the address is invalid and relays facts, never prose.
fn classify_invalid_repo_address(
    url: &str,
    headers: &HeaderMap,
    status: StatusCode,
    body: &[u8],
) -> Option<RemoteError> {
    let content_type = headers
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let html = content_type.starts_with("text/html")
        || body.starts_with(b"<!doctype html")
        || body.starts_with(b"<!DOCTYPE html")
        || body.starts_with(b"<html");

    match status {
        // Nothing at this path — the URL does not address a repository.
        StatusCode::NOT_FOUND => Some(RemoteError::invalid_repo_address(
            url,
            server_error_code(body),
        )),
        // A page, not a pack: some routes answer 200 with an HTML page,
        // which used to surface as a cryptic decode (or version-mismatch)
        // failure.
        StatusCode::OK if html => Some(RemoteError::invalid_repo_address(url, None)),
        _ => None,
    }
}

/// The server's API error code (the `code` field of its JSON error
/// envelope), when the body carries one.
fn server_error_code(body: &[u8]) -> Option<String> {
    serde_json::from_str::<crate::storage_types::ApiError>(&String::from_utf8_lossy(body))
        .ok()
        .map(|e| e.code)
}

/// The server's push summary (`{ "stored", "refs_moved" }`).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PushSummary {
    /// Number of objects stored (or already present).
    #[serde(default)]
    pub stored: usize,
    /// Number of view refs moved by the CAS batch.
    #[serde(default)]
    pub refs_moved: usize,
}

impl HttpRemote {
    /// Push a [`SyncPack`] to the remote's `/code` endpoint.
    ///
    /// A `409 Conflict` (a divergent, non-fast-forward ref move) surfaces as a
    /// [`RemoteError::ProtocolError`] carrying the server's message, so the caller
    /// can tell the user to pull first.
    pub async fn sync_push(&self, pack: &SyncPack) -> RemoteResult<PushSummary> {
        let url = self.base_url.as_str().to_string();
        let body = pack
            .encode()
            .map_err(|e| RemoteError::protocol(format!("failed to encode sync pack: {e}")))?;
        let response = self
            .client
            .post(&url)
            .header(PROTOCOL_HEADER, PROTOCOL_SYNC_V1)
            .header(CONTENT_TYPE, SYNC_MEDIA_TYPE)
            .body(body)
            .send()
            .await
            .map_err(|e| RemoteError::connection_failed(&url, e))?;
        crate::check_min_version_header(response.headers());
        let headers = response.headers().clone();
        match response.status() {
            StatusCode::OK | StatusCode::CREATED => {
                // A 200 that is really a WebUI HTML page would silently
                // deserialize to an empty PushSummary — refuse it instead.
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|e| RemoteError::connection_failed(&url, e))?;
                if let Some(err) =
                    classify_invalid_repo_address(&url, &headers, StatusCode::OK, &bytes)
                {
                    return Err(err);
                }
                Ok(serde_json::from_slice::<PushSummary>(&bytes).unwrap_or_default())
            }
            StatusCode::CONFLICT => Err(RemoteError::protocol(
                response.text().await.unwrap_or_default(),
            )),
            StatusCode::NOT_FOUND => {
                let body = response.text().await.unwrap_or_default();
                Err(classify_invalid_repo_address(
                    &url,
                    &headers,
                    StatusCode::NOT_FOUND,
                    body.as_bytes(),
                )
                .unwrap_or_else(|| RemoteError::http(404, body)))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(RemoteError::auth_failed(
                &url,
                response.text().await.unwrap_or_default(),
            )),
            s => Err(RemoteError::http(
                s.as_u16(),
                response.text().await.unwrap_or_default(),
            )),
        }
    }

    /// Pull from the remote's `/code` endpoint: send `wants` (which views, and
    /// the object keys already held) and decode the returned [`SyncPack`] of
    /// missing objects + current ref targets. An empty [`SyncWants::refs`] asks
    /// for every view (a full clone).
    pub async fn sync_pull(&self, wants: &SyncWants) -> RemoteResult<SyncPack> {
        let url = self.base_url.as_str().to_string();
        let body = wants
            .encode()
            .map_err(|e| RemoteError::protocol(format!("failed to encode sync wants: {e}")))?;
        let response = self
            .client
            .get(&url)
            .header(PROTOCOL_HEADER, PROTOCOL_SYNC_V1)
            .header(CONTENT_TYPE, SYNC_MEDIA_TYPE)
            .body(body)
            .send()
            .await
            .map_err(|e| RemoteError::connection_failed(&url, e))?;
        crate::check_min_version_header(response.headers());
        // Capture the server's reported min-version before consuming the body,
        // so we can include it in a version-mismatch error if decode fails.
        let server_version = crate::read_min_version_header(response.headers());
        // Classify against the full header set (the classifier runs after the
        // body is consumed), so a wrong URL is named as such instead of
        // surfacing as a decode or version failure.
        let headers = response.headers().clone();
        match response.status() {
            StatusCode::OK => {
                let bytes = response
                    .bytes()
                    .await
                    .map_err(|e| RemoteError::connection_failed(&url, e))?;
                if let Some(err) =
                    classify_invalid_repo_address(&url, &headers, StatusCode::OK, &bytes)
                {
                    return Err(err);
                }
                // Only blame versions when the client actually fails the server's
                // minimum. A client at or above the minimum (including a newer patch
                // release) that fails to decode has a real decode problem, not a
                // version mismatch. A missing header means compatibility can't be
                // established, so the mismatch framing is kept.
                let version_compatible =
                    crate::satisfies_min_version(crate::VERSION, server_version.as_deref());
                SyncPack::decode(&bytes).map_err(|e| match e {
                    SyncError::Compression(_) | SyncError::Codec(_) if !version_compatible => {
                        RemoteError::version_mismatch(crate::VERSION, server_version, e.to_string())
                    }
                    _ => RemoteError::protocol(format!("failed to decode sync pack: {e}")),
                })
            }
            StatusCode::NOT_FOUND => {
                let body = response.text().await.unwrap_or_default();
                Err(classify_invalid_repo_address(
                    &url,
                    &headers,
                    StatusCode::NOT_FOUND,
                    body.as_bytes(),
                )
                .unwrap_or_else(|| RemoteError::http(404, body)))
            }
            StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => Err(RemoteError::auth_failed(
                &url,
                response.text().await.unwrap_or_default(),
            )),
            s => Err(RemoteError::http(
                s.as_u16(),
                response.text().await.unwrap_or_default(),
            )),
        }
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                reqwest::header::HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn not_found_relays_the_server_error_code() {
        let h = headers(&[
            ("x-atomic-min-version", "0.23.0"),
            ("content-type", "application/json"),
        ]);
        let err = classify_invalid_repo_address(
            "https://host/workspaces/crm/",
            &h,
            StatusCode::NOT_FOUND,
            br#"{"code":"PROJECT_NOT_FOUND","message":"Not found."}"#,
        )
        .expect("404 is an invalid repo address");
        let msg = err.to_string();
        assert!(msg.contains("Not a valid Atomic repository address"));
        assert!(msg.contains("(server: PROJECT_NOT_FOUND)"));
        assert!(msg.contains("projects/<project>/code"));
    }

    #[test]
    fn not_found_without_a_json_envelope_uses_the_standard_message() {
        // Bare 404, empty body — the SPA catch-all's shape.
        let h = headers(&[("x-atomic-min-version", "0.23.0")]);
        let err = classify_invalid_repo_address(
            "https://host/workspaces/crm/",
            &h,
            StatusCode::NOT_FOUND,
            b"",
        )
        .expect("404 is an invalid repo address");
        let msg = err.to_string();
        assert!(msg.contains("Not a valid Atomic repository address"));
        assert!(!msg.contains("(server:"), "no envelope, no code:\n{msg}");
    }

    #[test]
    fn not_found_is_the_same_message_on_any_server() {
        // The wording must not depend on what kind of server answered —
        // standardization is the point.
        let atomic = headers(&[("x-atomic-min-version", "0.23.0")]);
        let foreign = headers(&[("content-type", "text/plain")]);
        let with_marker = classify_invalid_repo_address(
            "https://host/workspaces/crm/",
            &atomic,
            StatusCode::NOT_FOUND,
            b"",
        )
        .expect("classified");
        let without_marker = classify_invalid_repo_address(
            "https://host/workspaces/crm/",
            &foreign,
            StatusCode::NOT_FOUND,
            b"",
        )
        .expect("classified");
        assert_eq!(with_marker.to_string(), without_marker.to_string());
    }

    #[test]
    fn html_200_reports_invalid_repo_address() {
        let h = headers(&[
            ("x-atomic-min-version", "0.23.0"),
            ("content-type", "text/html; charset=utf-8"),
        ]);
        let err = classify_invalid_repo_address(
            "https://host/workspaces/crm/",
            &h,
            StatusCode::OK,
            b"<!doctype html><html><body>hi</body></html>",
        )
        .expect("HTML 200 is not a sync pack");
        let msg = err.to_string();
        assert!(msg.contains("Not a valid Atomic repository address"));
        assert!(msg.contains("projects/<project>/code"));
        assert!(!msg.contains("(server:"), "no envelope, no code:\n{msg}");
    }

    #[test]
    fn html_sniffed_from_body_when_content_type_missing() {
        // The bare-404 shape has no content-type; the same sniff applies to
        // a 200 whose HTML body arrives without one.
        let h = headers(&[("x-atomic-min-version", "0.23.0")]);
        assert!(
            classify_invalid_repo_address(
                "https://host/",
                &h,
                StatusCode::OK,
                b"<!doctype html><html></html>"
            )
            .is_some()
        );
    }

    #[test]
    fn pack_shaped_200_is_left_to_the_decoder() {
        let h = headers(&[
            ("x-atomic-min-version", "0.23.0"),
            ("content-type", "application/octet-stream"),
        ]);
        assert!(
            classify_invalid_repo_address("https://host/x/code", &h, StatusCode::OK, b"\x02bin")
                .is_none()
        );
    }
}
