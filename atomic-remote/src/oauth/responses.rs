//! Response handling for the OAuth client.
//!
//! Split out of `oauth::mod` to keep files small: refuse redirects, read
//! and check the status, then unwrap the `ApiResponse` envelope — both the
//! data-carrying shape and the unit shape whose `data` is null. Unexpected
//! bodies are never logged whole, only a bounded preview.

use serde::de::DeserializeOwned;

use crate::error::RemoteError;
use crate::oauth::OAuthClient;
use crate::storage_types::ApiResponse;

/// How much of an undeserializable response body to quote at debug level.
///
/// Bounded — and never the whole body — because an unexpected response is
/// exactly the payload a confused or hostile endpoint controls.
const DEBUG_BODY_PREVIEW_BYTES: usize = 256;

/// Truncate `s` to at most `max` bytes without splitting a UTF-8 character.
///
/// Same shape as `storage::preview`; kept local because that one is private.
fn preview(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}… ({} bytes total)", &s[..end], s.len())
}

/// Bounded debug preview of an unexpected response body.
fn body_preview(body: &str) -> String {
    preview(body, DEBUG_BODY_PREVIEW_BYTES)
}

impl OAuthClient {
    /// Refuse redirects, check the status, and read the body. Shared by the
    /// data-carrying and unit response handlers.
    async fn preflight(&self, resp: reqwest::Response) -> Result<String, RemoteError> {
        crate::check_min_version_header(resp.headers());

        let status = resp.status();
        if status.is_redirection() {
            let location = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            return Err(RemoteError::other(format!(
                "server returned {} without following it: credentials are never \
                 re-sent to another origin{}",
                status,
                location
                    .as_ref()
                    .map(|loc| format!(" (Location: {loc})"))
                    .unwrap_or_default()
            )));
        }

        let body = resp
            .text()
            .await
            .map_err(|e| RemoteError::other(format!("failed to read response: {e}")))?;

        if !status.is_success() {
            return Err(self.parse_error_body(status.as_u16(), &body));
        }

        Ok(body)
    }

    /// Refuse redirects, check the status, unwrap [`ApiResponse<T>`].
    ///
    /// A successful `()` target parses the envelope as
    /// `ApiResponse<serde_json::Value>`, where `data: null` is acceptable.
    pub(super) async fn handle_response<T: DeserializeOwned>(
        &self,
        resp: reqwest::Response,
    ) -> Result<T, RemoteError> {
        let body = self.preflight(resp).await?;

        let api_resp: ApiResponse<T> = serde_json::from_str(&body).map_err(|e| {
            log::debug!(
                "Undeserializable response body ({} bytes): {}",
                body.len(),
                body_preview(&body)
            );
            RemoteError::other(format!("invalid response JSON: {e}"))
        })?;

        self.unwrap_success(api_resp)
    }

    /// Like [`Self::handle_response`], for endpoints whose success payload
    /// is empty: `data: null` (or absent) is the expected shape, so only
    /// `success` is required.
    pub(super) async fn handle_unit_response(
        &self,
        resp: reqwest::Response,
    ) -> Result<(), RemoteError> {
        let body = self.preflight(resp).await?;

        let api_resp: ApiResponse<serde_json::Value> =
            serde_json::from_str(&body).map_err(|e| {
                log::debug!(
                    "Undeserializable response body ({} bytes): {}",
                    body.len(),
                    body_preview(&body)
                );
                RemoteError::other(format!("invalid response JSON: {e}"))
            })?;

        self.unwrap_unit_success(api_resp)
    }

    /// Unwrap a data-carrying [`ApiResponse`].
    fn unwrap_success<T>(&self, api_resp: ApiResponse<T>) -> Result<T, RemoteError> {
        if let Some(error) = self.envelope_error(&api_resp) {
            return Err(error);
        }
        api_resp
            .data
            .ok_or_else(|| RemoteError::other("response had success=true but no data"))
    }

    /// Unwrap a unit [`ApiResponse`]: success with any (or no) data.
    fn unwrap_unit_success(
        &self,
        api_resp: ApiResponse<serde_json::Value>,
    ) -> Result<(), RemoteError> {
        if let Some(error) = self.envelope_error(&api_resp) {
            return Err(error);
        }
        Ok(())
    }

    /// The error of a failed envelope, if any.
    fn envelope_error<T>(&self, api_resp: &ApiResponse<T>) -> Option<RemoteError> {
        if api_resp.success {
            return None;
        }
        api_resp
            .error
            .as_ref()
            .map(|err| RemoteError::other(format!("{}: {}", err.code, err.message)))
            .or_else(|| Some(RemoteError::other("request failed with no error details")))
    }

    /// Map a non-2xx body to an error, preferring the server's message.
    fn parse_error_body(&self, status: u16, body: &str) -> RemoteError {
        if let Ok(api_resp) = serde_json::from_str::<ApiResponse<serde_json::Value>>(body) {
            if let Some(err) = api_resp.error {
                return self.status_error(status, err.message);
            }
        }
        if let Ok(err) = serde_json::from_str::<crate::storage_types::ApiError>(body) {
            return self.status_error(status, err.message);
        }
        RemoteError::server_error(status, format!("HTTP {status}"))
    }

    fn status_error(&self, status: u16, message: String) -> RemoteError {
        match status {
            401 => RemoteError::unauthorized(message),
            403 => RemoteError::forbidden(message),
            404 => RemoteError::not_found(message),
            409 => RemoteError::conflict(message),
            _ => RemoteError::server_error(status, message),
        }
    }
}
