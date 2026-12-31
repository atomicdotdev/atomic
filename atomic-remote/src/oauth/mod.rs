//! Client for the Atomic OAuth device-approval and application-grant APIs.
//!
//! `atomic auth connect|connections|revoke` talk to apex-scoped endpoints on
//! an atomic-storage server. Unlike the repository protocol, these endpoints
//! authenticate with a **direct human** identity-signed Bearer JWT: the caller
//! resolves a local human identity (never an agent), mints a short-lived
//! self-signed EdDSA token (see [`crate::auth::token`]), and presents it here.
//!
//! The CLI never sees application tokens: the device flow's access/refresh
//! tokens are redeemed by the confidential UI backend, not by this client.
//! This module only reads pending requests, posts approval/denial, lists the
//! caller's grants, and revokes them — all wrapped in the standard
//! [`ApiResponse`](crate::storage_types::ApiResponse) envelope.
//!
//! # URL safety
//!
//! [`OAuthClient`] is deliberately stricter than the general storage client:
//!
//! - **Redirects are never followed.** A 3xx response is an error, because
//!   following one would re-send the Bearer credential to whatever origin the
//!   redirect names — a classic credential-leak channel. Servers that want
//!   clients elsewhere say so with a canonical URL, not a silent hop.
//! - **The server URL must be absolute `https`** (or `http` on a loopback host
//!   for development) with no userinfo, query, or fragment.
//! - **Path prefixes survive joining.** A base like `https://host/atomic/`
//!   produces `https://host/atomic/oauth/...`, and a trailing slash is
//!   optional — `Url::join` would wipe the prefix, so paths are appended
//!   segment-wise instead.
//! - **Path parameters are validated before they reach a URL.** User codes
//!   are checked against a conservative charset and grant IDs are parsed as
//!   UUIDs, so a hostile value can never steer the request path.

use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::de::DeserializeOwned;
use serde::Serialize;
// `::url` because this module has a submodule named `url`.
use ::url::Url;

use crate::error::RemoteError;

/// How long to wait for one OAuth request before giving up.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

pub mod responses;
pub mod types;
pub mod url;

pub use types::{ApplicationGrantResponse, DeviceApprovalRequest, DeviceAuthorizationDetails};
pub use url::{
    base_url_string, check_canonical_server_url, same_origin, validate_grant_id,
    validate_server_url, validate_user_code,
};

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// HTTP client for the apex-scoped OAuth device-approval endpoints.
///
/// Authenticates every request with a direct human identity-signed Bearer
/// JWT and never follows redirects (see the module docs on URL safety).
///
/// # Examples
///
/// ```ignore
/// use atomic_remote::oauth::{OAuthClient, validate_server_url};
///
/// let base = validate_server_url("https://atomic.storage")?;
/// let client = OAuthClient::new("https://atomic.storage", &jwt)?;
/// let details = client.get_device_request("ABCD-1234").await?;
/// client
///     .approve_device_request("ABCD-1234", details.request_id)
///     .await?;
/// ```
pub struct OAuthClient {
    http: reqwest::Client,
    base: Url,
}

impl OAuthClient {
    /// Create a client for `base_url` authenticated with `bearer_token`.
    ///
    /// `base_url` is validated exactly as [`validate_server_url`] does and
    /// the token is attached as `Authorization: Bearer …` on every request.
    ///
    /// # Errors
    ///
    /// [`RemoteError`] when the URL is unusable, the token cannot be used as
    /// a header value, or the HTTP client cannot be built.
    pub fn new(base_url: &str, bearer_token: &str) -> Result<Self, RemoteError> {
        let base = validate_server_url(base_url)?;

        let mut headers = HeaderMap::new();
        let mut authorization =
            HeaderValue::from_str(&format!("Bearer {}", bearer_token.trim()))
                .map_err(|e| RemoteError::other(format!("invalid bearer token: {e}")))?;
        // Marked sensitive so HTTP tracing layers redact it instead of
        // writing the caller's credential into logs.
        authorization.set_sensitive(true);
        headers.insert(AUTHORIZATION, authorization);
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(format!("atomic/{}", crate::VERSION))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| RemoteError::other(format!("failed to build HTTP client: {e}")))?;

        Ok(Self { http, base })
    }

    /// The validated base URL every request is built from.
    pub fn base_url(&self) -> &Url {
        &self.base
    }

    /// Build the URL for an endpoint below the server root, preserving the
    /// base path prefix and tolerating a trailing slash on either side.
    fn endpoint_url(&self, segments: &[&str]) -> Result<Url, RemoteError> {
        let mut url = self.base.clone();
        let prefix = url.path().trim_end_matches('/');
        let suffix = segments
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join("/");
        let path = if suffix.is_empty() {
            prefix.to_string()
        } else {
            format!("{prefix}/{suffix}")
        };
        url.set_path(&path);
        url.set_query(None);
        url.set_fragment(None);
        Ok(url)
    }

    /// GET an endpoint and unwrap the [`ApiResponse`] envelope.
    async fn get<T: DeserializeOwned>(&self, segments: &[&str]) -> Result<T, RemoteError> {
        let url = self.endpoint_url(segments)?;
        log::debug!("GET {}", url);
        let resp = self
            .http
            .get(url.as_str())
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {e}")))?;
        self.handle_response(resp).await
    }

    /// POST an endpoint with no body, expecting an empty success payload.
    async fn post_unit(&self, segments: &[&str]) -> Result<(), RemoteError> {
        let url = self.endpoint_url(segments)?;
        log::debug!("POST {} (no body)", url);
        let resp = self
            .http
            .post(url.as_str())
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {e}")))?;
        self.handle_unit_response(resp).await
    }

    /// POST an endpoint with a JSON body, expecting an empty success
    /// payload (`ApiResponse<()>`, where `data: null` is fine).
    async fn post_unit_body<B: Serialize>(
        &self,
        segments: &[&str],
        body: &B,
    ) -> Result<(), RemoteError> {
        let url = self.endpoint_url(segments)?;
        log::debug!("POST {}", url);
        let resp = self
            .http
            .post(url.as_str())
            .json(body)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {e}")))?;
        self.handle_unit_response(resp).await
    }

    // -----------------------------------------------------------------------
    // Device approval
    // -----------------------------------------------------------------------

    /// Fetch the pending device authorization request for `user_code`.
    ///
    /// The canonical server URL in the response is verified against the
    /// origin this request went to, so the destination later displayed is
    /// guaranteed to be the one actually serving the approval.
    ///
    /// # Errors
    ///
    /// [`RemoteError`] on transport failure, a non-2xx status (the request
    /// may be unknown, already decided, or expired), a mismatched canonical
    /// URL, or an undeserializable body.
    pub async fn get_device_request(
        &self,
        user_code: &str,
    ) -> Result<DeviceAuthorizationDetails, RemoteError> {
        let code = validate_user_code(user_code)?;
        let details: DeviceAuthorizationDetails =
            self.get(&["oauth", "device", "requests", &code]).await?;
        check_canonical_server_url(&self.base, &details.server_url)?;
        Ok(details)
    }

    /// Approve the pending request `user_code` resolves to.
    ///
    /// `request_id` must be the ID from the previously fetched details — the
    /// server rejects a mismatch, keeping approval bound to exactly what was
    /// shown.
    ///
    /// # Errors
    ///
    /// [`RemoteError`] on transport failure, a non-2xx status, or an
    /// undeserializable body.
    pub async fn approve_device_request(
        &self,
        user_code: &str,
        request_id: uuid::Uuid,
    ) -> Result<(), RemoteError> {
        self.decide_device_request(user_code, request_id, "approve")
            .await
    }

    /// Deny the pending request `user_code` resolves to.
    ///
    /// # Errors
    ///
    /// [`RemoteError`] on transport failure, a non-2xx status, or an
    /// undeserializable body.
    pub async fn deny_device_request(
        &self,
        user_code: &str,
        request_id: uuid::Uuid,
    ) -> Result<(), RemoteError> {
        self.decide_device_request(user_code, request_id, "deny")
            .await
    }

    async fn decide_device_request(
        &self,
        user_code: &str,
        request_id: uuid::Uuid,
        action: &str,
    ) -> Result<(), RemoteError> {
        let code = validate_user_code(user_code)?;
        let body = DeviceApprovalRequest { request_id };
        let segments = ["oauth", "device", "requests", &code, action];
        self.post_unit_body(&segments, &body).await
    }

    // -----------------------------------------------------------------------
    // Application grants
    // -----------------------------------------------------------------------

    /// List the caller's active application grants.
    ///
    /// # Errors
    ///
    /// [`RemoteError`] on transport failure, a non-2xx status, or an
    /// undeserializable body.
    pub async fn list_grants(&self) -> Result<Vec<ApplicationGrantResponse>, RemoteError> {
        self.get(&["oauth", "grants"]).await
    }

    /// Revoke one of the caller's application grants.
    ///
    /// Revocation is idempotent for a grant the caller owns; the family of
    /// tokens under the grant is invalidated server-side.
    ///
    /// # Errors
    ///
    /// [`RemoteError`] on transport failure, a non-2xx status, or an
    /// undeserializable body.
    pub async fn revoke_grant(&self, grant_id: &str) -> Result<(), RemoteError> {
        let id = validate_grant_id(grant_id)?;
        let segments = ["oauth", "grants", &id, "revoke"];
        self.post_unit(&segments).await
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- path joining --

    fn client_for(base: &str) -> OAuthClient {
        OAuthClient::new(base, "token").unwrap()
    }

    #[test]
    fn endpoint_url_preserves_path_prefix_and_tolerates_slashes() {
        let cases = [
            (
                "https://atomic.storage",
                "https://atomic.storage/oauth/grants",
            ),
            (
                "https://atomic.storage/",
                "https://atomic.storage/oauth/grants",
            ),
            (
                "https://host.test/atomic",
                "https://host.test/atomic/oauth/grants",
            ),
            (
                "https://host.test/atomic/",
                "https://host.test/atomic/oauth/grants",
            ),
            (
                "https://host.test/atomic//",
                "https://host.test/atomic/oauth/grants",
            ),
        ];
        for (base, expected) in cases {
            let client = client_for(base);
            let url = client.endpoint_url(&["oauth", "grants"]).unwrap();
            assert_eq!(url.as_str(), expected, "base {base}");
        }
    }

    #[test]
    fn endpoint_url_joins_multi_segment_paths() {
        let client = client_for("https://atomic.storage");
        let url = client
            .endpoint_url(&["oauth", "device", "requests", "AB-12"])
            .unwrap();
        assert_eq!(
            url.as_str(),
            "https://atomic.storage/oauth/device/requests/AB-12"
        );
    }

    #[test]
    fn endpoint_url_keeps_port() {
        let client = client_for("http://localhost:8080");
        let url = client.endpoint_url(&["oauth", "grants"]).unwrap();
        assert_eq!(url.as_str(), "http://localhost:8080/oauth/grants");
    }

    #[test]
    fn client_rejects_invalid_base_and_unusable_token() {
        assert!(OAuthClient::new("http://far.example.test", "t").is_err());
        // A newline inside the token would break the header — rejected. (A
        // leading/trailing newline is trimmed away first.)
        assert!(OAuthClient::new("https://ok.test", "bad\nvalue").is_err());
        let ok = OAuthClient::new(" https://ok.test/ ", " tok ").unwrap();
        assert_eq!(ok.base_url().as_str(), "https://ok.test/");
    }
}
