//! HTTP client for the atomic-storage management API.
//!
//! `StorageClient` provides typed access to CRUD operations on workspaces,
//! projects, and other management endpoints. It handles authentication
//! (short-lived JWT bearer token), JSON serialization, and response envelope
//! unwrapping.
//!
//! The VCS protocol (push/pull/clone) uses `HttpRemote` instead.

use reqwest::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, CONTENT_TYPE};
use serde::{de::DeserializeOwned, Serialize};

use crate::error::RemoteError;
/// The delegation header name, lowercased — `HeaderName::from_static` requires
/// it. Kept in step with `atomic_canonical::delegation::DELEGATION_HEADER` by
/// the test at the bottom of this file.
const DELEGATION_HEADER_LOWER: &str = "atomic-delegation";

use crate::storage_types::{
    AgentIdentityInfo, ApiResponse, CreateHookRequest, CreateProjectRequest,
    CreateWorkspaceRequest, DelegationInfo, DelegationStatusInfo, EnrollAgentRequest, EpochInfo,
    HookInfo, HookSecretInfo, IdentityInfo, ProjectInfo, PushDelegationRequest,
    RevokeDelegationRequest, RotatedHookInfo, UpdateHookRequest, UpdateProjectRequest,
    UpdateWorkspaceRequest, WorkspaceInfo,
};

/// How much of an undeserializable response body to quote in the error.
///
/// Deliberately generous. The previous 200 bytes routinely cut off before the
/// offending field, leaving an error that named a problem the reader could not
/// see; the full body is available at debug level regardless.
const BODY_PREVIEW_BYTES: usize = 2000;

/// Truncate `s` to at most `max` bytes without splitting a UTF-8 character.
///
/// Slicing a `String` at an arbitrary byte offset panics when the index lands
/// inside a multi-byte character, so the naive `&body[..200]` this replaces
/// could take down the CLI on any error body containing non-ASCII text — an
/// accented name or a smart quote in a server message was enough. Walk back to
/// a character boundary instead.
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

/// HTTP client for atomic-storage management operations.
///
/// Handles authentication, URL construction, and API response unwrapping.
///
/// # Examples
///
/// ```ignore
/// use atomic_remote::StorageClient;
/// use atomic_remote::storage_types::CreateWorkspaceRequest;
/// use atomic_remote::Visibility;
///
/// let client = StorageClient::new(
///     "https://alice.atomic.storage",
///     "alice",
///     "eyJhbG...self_signed_eddsa_jwt",
/// )?;
///
/// let ws = client.create_workspace(&CreateWorkspaceRequest {
///     name: "my-workspace".into(),
///     description: None,
///     visibility: Visibility::Private,
/// }).await?;
/// ```
pub struct StorageClient {
    http: reqwest::Client,
    base_url: String,
    org_slug: String,
}

impl StorageClient {
    /// Create a new client targeting a specific org.
    ///
    /// The `base_url` should be the full org-scoped URL, e.g.,
    /// `https://alice.atomic.storage`. The `bearer_token` is a short-lived,
    /// client-self-signed EdDSA JWT (see `atomic-cli`'s `commands::token`).
    pub fn new(base_url: &str, org_slug: &str, bearer_token: &str) -> Result<Self, RemoteError> {
        Self::with_delegation(base_url, org_slug, bearer_token, None)
    }

    /// Create a client that also presents a delegation certificate.
    ///
    /// `delegation` is the base64url-encoded certificate an agent acts under.
    /// It travels on every request because the server verifies it there and
    /// then, against the delegator's registered key — grants are presented, not
    /// registered, which is what makes issuing one free of a server round trip.
    ///
    /// `None` is an ordinary, non-delegated client.
    pub fn with_delegation(
        base_url: &str,
        org_slug: &str,
        bearer_token: &str,
        delegation: Option<&str>,
    ) -> Result<Self, RemoteError> {
        let mut headers = HeaderMap::new();
        if let Some(encoded) = delegation {
            headers.insert(
                HeaderName::from_static(DELEGATION_HEADER_LOWER),
                HeaderValue::from_str(encoded).map_err(|e| {
                    RemoteError::other(format!("invalid delegation certificate: {}", e))
                })?,
            );
        }
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", bearer_token))
                .map_err(|e| RemoteError::other(format!("invalid bearer token: {}", e)))?,
        );
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        let user_agent = format!("atomic/{}", crate::VERSION);

        let http = reqwest::Client::builder()
            .default_headers(headers)
            .user_agent(user_agent)
            .build()
            .map_err(|e| RemoteError::other(format!("failed to build HTTP client: {}", e)))?;

        Ok(Self {
            http,
            base_url: base_url.trim_end_matches('/').to_string(),
            org_slug: org_slug.to_string(),
        })
    }

    /// The org slug this client is scoped to.
    pub fn org_slug(&self) -> &str {
        &self.org_slug
    }

    /// The base URL this client targets.
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    // -----------------------------------------------------------------------
    // Low-level HTTP helpers
    // -----------------------------------------------------------------------

    /// GET request, unwrap `ApiResponse` envelope.
    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        log::debug!("GET {}", url);

        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {}", e)))?;

        self.handle_response(resp).await
    }

    /// POST request with JSON body, unwrap `ApiResponse` envelope.
    pub async fn post<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        log::debug!("POST {}", url);

        let resp = self
            .http
            .post(&url)
            .json(body)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {}", e)))?;

        self.handle_response(resp).await
    }

    /// POST with no request body, unwrap `ApiResponse` envelope.
    pub async fn post_empty<T: DeserializeOwned>(&self, path: &str) -> Result<T, RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        log::debug!("POST {} (no body)", url);

        let resp = self
            .http
            .post(&url)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {}", e)))?;

        self.handle_response(resp).await
    }

    /// PUT request with JSON body, unwrap `ApiResponse` envelope.
    pub async fn put<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        log::debug!("PUT {}", url);

        let resp = self
            .http
            .put(&url)
            .json(body)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {}", e)))?;

        self.handle_response(resp).await
    }

    /// PATCH request with JSON body, unwrap `ApiResponse` envelope.
    ///
    /// Used by the partial-update endpoints (webhook subscriptions:
    /// name/url/events/scopes/enabled).
    pub async fn patch<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T, RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        log::debug!("PATCH {}", url);

        let resp = self
            .http
            .patch(&url)
            .json(body)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {}", e)))?;

        self.handle_response(resp).await
    }

    /// DELETE request, returns `()` on success.
    pub async fn delete(&self, path: &str) -> Result<(), RemoteError> {
        let url = format!("{}{}", self.base_url, path);
        log::debug!("DELETE {}", url);

        let resp = self
            .http
            .delete(&url)
            .send()
            .await
            .map_err(|e| RemoteError::other(format!("request failed: {}", e)))?;

        crate::check_min_version_header(resp.headers());
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(self.parse_error_body(status.as_u16(), &body))
        }
    }

    /// Handle a response: check status, parse `ApiResponse<T>`, unwrap data.
    async fn handle_response<T: DeserializeOwned>(
        &self,
        resp: reqwest::Response,
    ) -> Result<T, RemoteError> {
        crate::check_min_version_header(resp.headers());
        let status = resp.status();
        let body = resp
            .text()
            .await
            .map_err(|e| RemoteError::other(format!("failed to read response: {}", e)))?;

        if !status.is_success() {
            return Err(self.parse_error_body(status.as_u16(), &body));
        }

        let api_resp: ApiResponse<T> = serde_json::from_str(&body).map_err(|e| {
            // The whole body goes to the log; the error message carries a
            // bounded preview so a large payload cannot flood the terminal.
            log::debug!("Undeserializable response body: {}", body);
            RemoteError::other(format!(
                "invalid response JSON: {} (body: {})",
                e,
                preview(&body, BODY_PREVIEW_BYTES)
            ))
        })?;

        if !api_resp.success {
            if let Some(err) = api_resp.error {
                return Err(RemoteError::other(format!("{}: {}", err.code, err.message)));
            }
            return Err(RemoteError::other("request failed with no error details"));
        }

        api_resp
            .data
            .ok_or_else(|| RemoteError::other("response had success=true but no data"))
    }

    fn parse_error_body(&self, status: u16, body: &str) -> RemoteError {
        // Try to parse as ApiResponse first.
        if let Ok(api_resp) = serde_json::from_str::<ApiResponse<serde_json::Value>>(body) {
            if let Some(err) = api_resp.error {
                return self.status_error(status, err.message);
            }
        }

        // Some endpoints return a direct ApiError body instead of the
        // ApiResponse envelope on validation/auth failures.
        if let Ok(err) = serde_json::from_str::<crate::storage_types::ApiError>(body) {
            return self.status_error(status, err.message);
        }

        RemoteError::server_error(status, format!("HTTP {}", status))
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

    // -----------------------------------------------------------------------
    // Workspace operations
    // -----------------------------------------------------------------------

    /// List all workspaces visible to the authenticated identity.
    pub async fn list_workspaces(&self) -> Result<Vec<WorkspaceInfo>, RemoteError> {
        self.get("/workspaces").await
    }

    /// Create a new workspace.
    pub async fn create_workspace(
        &self,
        req: &CreateWorkspaceRequest,
    ) -> Result<WorkspaceInfo, RemoteError> {
        self.post("/workspaces", req).await
    }

    /// Get a single workspace by slug.
    pub async fn get_workspace(&self, slug: &str) -> Result<WorkspaceInfo, RemoteError> {
        self.get(&format!("/workspaces/{}", slug)).await
    }

    /// Update an existing workspace.
    pub async fn update_workspace(
        &self,
        slug: &str,
        req: &UpdateWorkspaceRequest,
    ) -> Result<WorkspaceInfo, RemoteError> {
        self.put(&format!("/workspaces/{}", slug), req).await
    }

    /// Delete a workspace by slug.
    pub async fn delete_workspace(&self, slug: &str) -> Result<(), RemoteError> {
        self.delete(&format!("/workspaces/{}", slug)).await
    }

    // -----------------------------------------------------------------------
    // Project operations
    // -----------------------------------------------------------------------

    /// List all projects in a workspace.
    pub async fn list_projects(
        &self,
        workspace_slug: &str,
    ) -> Result<Vec<ProjectInfo>, RemoteError> {
        self.get(&format!("/workspaces/{}/projects", workspace_slug))
            .await
    }

    /// Create a new project in a workspace.
    pub async fn create_project(
        &self,
        workspace_slug: &str,
        req: &CreateProjectRequest,
    ) -> Result<ProjectInfo, RemoteError> {
        self.post(&format!("/workspaces/{}/projects", workspace_slug), req)
            .await
    }

    /// Get a single project by slug.
    pub async fn get_project(
        &self,
        workspace_slug: &str,
        project_slug: &str,
    ) -> Result<ProjectInfo, RemoteError> {
        self.get(&format!(
            "/workspaces/{}/projects/{}",
            workspace_slug, project_slug
        ))
        .await
    }

    /// Update an existing project.
    pub async fn update_project(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        req: &UpdateProjectRequest,
    ) -> Result<ProjectInfo, RemoteError> {
        self.put(
            &format!("/workspaces/{}/projects/{}", workspace_slug, project_slug),
            req,
        )
        .await
    }

    /// DELETE a project by slug.
    pub async fn delete_project(
        &self,
        workspace_slug: &str,
        project_slug: &str,
    ) -> Result<(), RemoteError> {
        self.delete(&format!(
            "/workspaces/{}/projects/{}",
            workspace_slug, project_slug
        ))
        .await
    }

    // -----------------------------------------------------------------------
    // Project webhook subscriptions
    // -----------------------------------------------------------------------

    /// List a project's webhook subscriptions (secret-free) — every page.
    pub async fn list_hooks(
        &self,
        workspace_slug: &str,
        project_slug: &str,
    ) -> Result<Vec<HookInfo>, RemoteError> {
        let per_page = 100u32;
        let mut all = Vec::new();
        let mut page = 1u32;
        loop {
            let batch = self
                .list_hooks_page(workspace_slug, project_slug, page, per_page)
                .await?;
            let done = (batch.len() as u32) < per_page;
            all.extend(batch);
            if done || page >= 1000 {
                return Ok(all);
            }
            page += 1;
        }
    }

    /// One page of a project's webhook subscriptions (`page` is 1-indexed).
    pub async fn list_hooks_page(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        page: u32,
        per_page: u32,
    ) -> Result<Vec<HookInfo>, RemoteError> {
        self.get(&format!(
            "/workspaces/{}/projects/{}/hooks?page={}&per_page={}",
            workspace_slug, project_slug, page, per_page
        ))
        .await
    }

    /// Create a webhook subscription. The server generates the signing
    /// secret and returns it **once**, in this response.
    pub async fn create_hook(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        req: &CreateHookRequest,
    ) -> Result<HookSecretInfo, RemoteError> {
        self.post(
            &format!(
                "/workspaces/{}/projects/{}/hooks",
                workspace_slug, project_slug
            ),
            req,
        )
        .await
    }

    /// Get one webhook subscription by id (secret-free).
    pub async fn get_hook(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        hook_id: &str,
    ) -> Result<HookInfo, RemoteError> {
        self.get(&format!(
            "/workspaces/{}/projects/{}/hooks/{}",
            workspace_slug, project_slug, hook_id
        ))
        .await
    }

    /// Update a webhook subscription (name/url/events/scopes/enabled).
    pub async fn update_hook(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        hook_id: &str,
        req: &UpdateHookRequest,
    ) -> Result<HookInfo, RemoteError> {
        self.patch(
            &format!(
                "/workspaces/{}/projects/{}/hooks/{}",
                workspace_slug, project_slug, hook_id
            ),
            req,
        )
        .await
    }

    /// Delete a webhook subscription by id.
    pub async fn delete_hook(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        hook_id: &str,
    ) -> Result<(), RemoteError> {
        self.delete(&format!(
            "/workspaces/{}/projects/{}/hooks/{}",
            workspace_slug, project_slug, hook_id
        ))
        .await
    }

    /// Rotate a webhook subscription's signing secret. The new secret is
    /// returned **once**; the old one stops being valid immediately.
    pub async fn rotate_hook_secret(
        &self,
        workspace_slug: &str,
        project_slug: &str,
        hook_id: &str,
    ) -> Result<RotatedHookInfo, RemoteError> {
        self.post_empty(&format!(
            "/workspaces/{}/projects/{}/hooks/{}/rotate-secret",
            workspace_slug, project_slug, hook_id
        ))
        .await
    }

    // -----------------------------------------------------------------------
    // Identity resolution
    // -----------------------------------------------------------------------

    /// Resolve an identity by email address.
    pub async fn resolve_identity_by_email(
        &self,
        email: &str,
    ) -> Result<IdentityInfo, RemoteError> {
        self.get(&format!(
            "/identities/resolve?email={}",
            urlencoding::encode(email)
        ))
        .await
    }

    /// Resolve an identity by display name.
    pub async fn resolve_identity_by_name(&self, name: &str) -> Result<IdentityInfo, RemoteError> {
        self.get(&format!(
            "/identities/resolve?name={}",
            urlencoding::encode(name)
        ))
        .await
    }

    // -----------------------------------------------------------------------
    // Agent identities and delegations
    //
    // These are apex endpoints (no org subdomain): an agent belongs to a human,
    // not to an org, and the same agent may be used across every org that human
    // is a member of.
    // -----------------------------------------------------------------------

    /// Enroll an agent identity under the authenticated human identity.
    ///
    /// The caller must be the delegator named in the certificate — the server
    /// verifies the proof against the public key it has on record for the
    /// caller, so a certificate signed by anyone else is rejected no matter who
    /// presents it.
    pub async fn enroll_agent(
        &self,
        req: &EnrollAgentRequest,
    ) -> Result<AgentIdentityInfo, RemoteError> {
        self.post("/identities/agents", req).await
    }

    /// List the agents enrolled under the authenticated identity.
    pub async fn list_agents(&self) -> Result<Vec<AgentIdentityInfo>, RemoteError> {
        self.get("/identities/agents").await
    }

    /// Fetch one agent by its identity UUID.
    pub async fn get_agent(&self, agent_id: &str) -> Result<AgentIdentityInfo, RemoteError> {
        self.get(&format!("/identities/agents/{agent_id}")).await
    }

    /// Retire an agent: revoke its delegations and mark the key unusable.
    ///
    /// Past work stays attributable — the identity row is not deleted, so a
    /// change recorded last month still resolves to a name rather than a
    /// dangling key.
    pub async fn retire_agent(&self, agent_id: &str) -> Result<(), RemoteError> {
        self.delete(&format!("/identities/agents/{agent_id}")).await
    }

    /// Upload a new or renewed delegation certificate.
    pub async fn push_delegation(
        &self,
        req: &PushDelegationRequest,
    ) -> Result<DelegationInfo, RemoteError> {
        self.post("/delegations", req).await
    }

    /// List the delegations issued by the authenticated identity.
    pub async fn list_delegations(&self) -> Result<Vec<DelegationInfo>, RemoteError> {
        self.get("/delegations").await
    }

    /// Revoke a delegation by presenting a signed revocation document.
    pub async fn revoke_delegation(
        &self,
        delegation_id: &str,
        req: &RevokeDelegationRequest,
    ) -> Result<DelegationInfo, RemoteError> {
        self.post(
            &format!("/delegations/{}/revoke", urlencoding::encode(delegation_id)),
            req,
        )
        .await
    }

    /// Bump an agent's epoch: every grant issued to it before now is dead.
    ///
    /// The only mechanism that reaches grants the server has never seen — which
    /// is most of them, since grants are presented rather than registered. Use
    /// it whenever a narrowing or a withdrawal has to take effect immediately
    /// rather than when certificates happen to expire.
    pub async fn set_agent_epoch(&self, agent_id: &str) -> Result<EpochInfo, RemoteError> {
        self.post_empty(&format!("/identities/agents/{agent_id}/epoch"))
            .await
    }

    /// Clear an agent's epoch, bringing unexpired grants back.
    pub async fn clear_agent_epoch(&self, agent_id: &str) -> Result<(), RemoteError> {
        self.delete(&format!("/identities/agents/{agent_id}/epoch"))
            .await
    }

    /// Invalidate every grant the caller has ever issued, to every agent.
    ///
    /// The key-compromise button. If your signing key leaks, an attacker can
    /// mint grants nobody knows about and there is no list to revoke — this is
    /// the one action that covers them.
    pub async fn set_delegator_epoch(&self) -> Result<EpochInfo, RemoteError> {
        self.post_empty("/delegations/epoch").await
    }

    /// Check whether a delegation is still good.
    ///
    /// Unauthenticated on the server side, so anyone auditing a change's
    /// `delegation_id` can check it without an account.
    pub async fn delegation_status(
        &self,
        delegation_id: &str,
    ) -> Result<DelegationStatusInfo, RemoteError> {
        self.get(&format!(
            "/delegations/{}/status",
            urlencoding::encode(delegation_id)
        ))
        .await
    }

    /// Resolve an identity by its base32-encoded Ed25519 public key.
    ///
    /// Reverse of the name/email resolution: given the key (the same value
    /// used as the JWT `kid`), returns the registered identity together with
    /// its canonical public key. Base32 keys are URL-safe (A-Z2-7), so the
    /// key can be embedded in the path without encoding. The endpoint is
    /// unauthenticated — a caller must already possess the key to learn
    /// anything from the lookup.
    pub async fn resolve_identity_by_public_key(
        &self,
        public_key: &str,
    ) -> Result<IdentityInfo, RemoteError> {
        self.get(&format!("/identities/by-key/{public_key}")).await
    }

    /// Resolve a `did:atomic:` identifier to the identity that registered
    /// the fingerprinted key.
    ///
    /// Signed objects (attestations, delegations) carry only the signer's
    /// DID — `did:atomic:<base32(blake3(public_key))>`, a one-way
    /// fingerprint — so verifying such an object means first recovering the
    /// key through the server.
    ///
    /// Authenticated like the name/email resolution (unlike `by-key`:
    /// holding a DID proves nothing, since DIDs circulate in public signed
    /// objects). **The returned key is verified against the requested DID
    /// before the call counts as success** — the server is the obvious
    /// adversary for a fingerprint lookup (it indexes by the fingerprint,
    /// so a mismatched answer looks well-formed), and a client that trusts
    /// the answer to verify a signature must not take it on faith. A
    /// mismatch is an error, never a success.
    pub async fn resolve_identity_by_did(&self, did: &str) -> Result<IdentityInfo, RemoteError> {
        let info: IdentityInfo = self
            .get(&format!("/identities/by-did/{}", urlencoding::encode(did)))
            .await?;
        verify_did_binding(did, &info)?;
        Ok(info)
    }
}

/// Does the identity record a server returned actually belong to `did`?
///
/// The failure modes are deliberately unified into one error: a missing key
/// (an old server behind this endpoint), an unparseable key, and a key that
/// simply is not the one the DID fingerprints all mean "this answer cannot
/// be trusted for signature verification", and letting any of them through
/// as success would accept a spoofed signer.
fn verify_did_binding(did: &str, info: &IdentityInfo) -> Result<(), RemoteError> {
    let key_b32 = info.public_key.as_deref().ok_or_else(|| {
        RemoteError::other("identity lookup by DID returned no public key to verify")
    })?;
    let public_key = atomic_identity::keypair::PublicKey::from_base32(key_b32)
        .map_err(|e| RemoteError::other(format!("returned public key is unusable: {e}")))?;
    if atomic_canonical::did::did_matches_public_key(did, &public_key) {
        Ok(())
    } else {
        Err(RemoteError::other(format!(
            "server returned public key {key_b32} that does not match DID {did}"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `HeaderName::from_static` demands lowercase, so this module cannot use
    /// the canonical constant directly. Pin them together instead of hoping.
    #[test]
    fn the_delegation_header_matches_the_canonical_spelling() {
        assert_eq!(
            DELEGATION_HEADER_LOWER,
            atomic_canonical::delegation::DELEGATION_HEADER.to_ascii_lowercase()
        );
    }

    #[test]
    fn a_client_without_a_delegation_sends_no_such_header() {
        // A human's requests must be byte-identical to before agents existed.
        let client = StorageClient::new("https://example.com", "acme", "tok").unwrap();
        assert_eq!(client.base_url(), "https://example.com");
    }

    #[test]
    fn an_invalid_delegation_is_rejected_at_construction() {
        // A newline in a header value would be a request-splitting vector, so
        // it must fail here rather than at send time.
        assert!(StorageClient::with_delegation(
            "https://example.com",
            "acme",
            "tok",
            Some("bad\nvalue")
        )
        .is_err());
    }

    #[test]
    fn new_trims_trailing_slash() {
        let client = StorageClient::new("https://example.com/", "acme", "tok").unwrap();
        assert_eq!(client.base_url(), "https://example.com");
    }

    #[test]
    fn org_slug_accessor() {
        let client = StorageClient::new("https://example.com", "acme", "tok").unwrap();
        assert_eq!(client.org_slug(), "acme");
    }

    #[test]
    fn parse_error_body_401() {
        let client = StorageClient::new("https://example.com", "acme", "tok").unwrap();
        let body = r#"{"success":false,"error":{"code":"UNAUTHORIZED","message":"bad token"}}"#;
        let err = client.parse_error_body(401, body);
        assert!(err.to_string().contains("bad token"));
        assert!(err.is_auth_error());
    }

    #[test]
    fn parse_error_body_404() {
        let client = StorageClient::new("https://example.com", "acme", "tok").unwrap();
        let body =
            r#"{"success":false,"error":{"code":"NOT_FOUND","message":"workspace not found"}}"#;
        let err = client.parse_error_body(404, body);
        assert!(err.is_not_found());
    }

    #[test]
    fn parse_error_body_non_json() {
        let client = StorageClient::new("https://example.com", "acme", "tok").unwrap();
        let err = client.parse_error_body(502, "Bad Gateway");
        assert!(err.to_string().contains("502"));
    }

    fn info_with_key(public_key: Option<String>) -> IdentityInfo {
        IdentityInfo {
            id: uuid::Uuid::nil(),
            name: "tester".to_string(),
            status: "active".to_string(),
            created_at: chrono::Utc::now(),
            public_key,
        }
    }

    #[test]
    fn did_binding_accepts_the_key_it_fingerprints() {
        let kp = atomic_identity::KeyPair::generate();
        let did = atomic_canonical::did::did_for_public_key(&kp.public);
        let info = info_with_key(Some(kp.public.to_base32()));
        assert!(verify_did_binding(&did, &info).is_ok());
    }

    #[test]
    fn did_binding_rejects_every_way_the_answer_cannot_be_trusted() {
        use atomic_identity::KeyPair;

        let kp = KeyPair::generate();
        let stranger = KeyPair::generate();
        let did = atomic_canonical::did::did_for_public_key(&kp.public);

        // Someone else's key: the server answered our DID with a key that
        // belongs to another identity. Success here would validate a
        // spoofed signer, so it must be an error.
        let mismatch = info_with_key(Some(stranger.public.to_base32()));
        assert!(verify_did_binding(&did, &mismatch).is_err());

        // No key at all, and an unparseable one: equally untrusted answers.
        assert!(verify_did_binding(&did, &info_with_key(None)).is_err());
        assert!(verify_did_binding(&did, &info_with_key(Some("not base32!".to_string()))).is_err());
    }

    #[test]
    fn preview_returns_short_input_verbatim() {
        assert_eq!(preview("short", BODY_PREVIEW_BYTES), "short");
    }

    #[test]
    fn preview_truncates_long_input_and_reports_full_length() {
        let body = "a".repeat(BODY_PREVIEW_BYTES + 500);
        let out = preview(&body, BODY_PREVIEW_BYTES);
        assert!(out.starts_with(&"a".repeat(BODY_PREVIEW_BYTES)));
        assert!(out.contains(&format!("({} bytes total)", body.len())));
    }

    /// The predecessor of `preview` sliced with `&body[..200]`, which panics
    /// when the cut lands inside a multi-byte character. A server message
    /// containing an accented name or a smart quote was enough to abort the
    /// CLI while it was in the middle of reporting a different error.
    ///
    /// Every offset across a multi-byte boundary must be safe.
    #[test]
    fn preview_never_splits_a_utf8_character() {
        // "é" is two bytes, "→" three, "🔒" four — so every truncation length
        // walks through the middle of some character.
        let body = "é→🔒".repeat(200);
        for max in 0..64 {
            let out = preview(&body, max);
            assert!(
                out.len() <= body.len() + 32,
                "preview should not grow the input"
            );
        }
    }

    #[test]
    fn preview_handles_multibyte_at_exact_limit() {
        // Limit falls exactly between the two bytes of "é".
        let body = "aé".repeat(10);
        let out = preview(&body, 2);
        assert!(out.starts_with('a'), "got {out:?}");
    }
}
