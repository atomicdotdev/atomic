//! Types for the atomic-storage management API.
//!
//! These types model the JSON request/response bodies for CRUD operations
//! on workspaces, projects, and other management endpoints.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

/// Standard API response envelope from atomic-storage.
///
/// All endpoints return this wrapper. On success, `data` is populated.
/// On failure, `error` is populated.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiResponse<T> {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<T>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ApiError>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ResponseMetadata>,
}

/// Error payload returned inside an [`ApiResponse`] on failure.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApiError {
    pub code: String,
    pub message: String,
    #[serde(default)]
    pub details: Option<serde_json::Value>,
}

/// Pagination metadata returned alongside list responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResponseMetadata {
    pub page: u32,
    #[serde(alias = "per_page")]
    pub per_page: u32,
    pub total: u64,
    #[serde(alias = "total_pages")]
    pub total_pages: u32,
}

/// Visibility for workspaces and projects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

impl fmt::Display for Visibility {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Visibility::Public => write!(f, "public"),
            Visibility::Private => write!(f, "private"),
        }
    }
}

impl std::str::FromStr for Visibility {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.to_lowercase().as_str() {
            "public" => Ok(Visibility::Public),
            "private" => Ok(Visibility::Private),
            _ => Err(format!(
                "invalid visibility: '{}' (expected 'public' or 'private')",
                s
            )),
        }
    }
}

// ---------------------------------------------------------------------------
// Response types
// ---------------------------------------------------------------------------

/// Workspace returned by the management API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceInfo {
    pub id: uuid::Uuid,
    #[serde(alias = "tenant_id")]
    pub tenant_id: uuid::Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    #[serde(alias = "owner_id")]
    pub owner_id: uuid::Uuid,
    pub visibility: Visibility,
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    #[serde(alias = "updated_at")]
    pub updated_at: DateTime<Utc>,
}

/// Project returned by the management API.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInfo {
    pub id: uuid::Uuid,
    #[serde(alias = "workspace_id")]
    pub workspace_id: uuid::Uuid,
    pub name: String,
    pub slug: String,
    pub description: Option<String>,
    #[serde(alias = "default_view")]
    pub default_view: String,
    pub visibility: Visibility,
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    #[serde(alias = "updated_at")]
    pub updated_at: DateTime<Utc>,
}

/// Identity info returned by the resolve endpoint.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentityInfo {
    pub id: uuid::Uuid,
    pub name: String,
    pub status: String,
    pub created_at: DateTime<Utc>,
    /// Canonical base32-encoded Ed25519 public key (52 chars, no padding).
    ///
    /// Only present when the serving server supports public-key lookup
    /// (newer servers); older servers omit the field entirely, so it is
    /// optional for forward/backward compatibility.
    #[serde(default, alias = "public_key")]
    pub public_key: Option<String>,
}

/// An agent identity enrolled under a human identity.
///
/// Agents are never tenants: enrolling one records a key and its parent, and
/// grants nothing. Whatever the agent may do comes from the delegation
/// certificate intersected with the parent's own access.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIdentityInfo {
    pub id: uuid::Uuid,
    pub name: String,
    /// `did:atomic:...` for the agent's key.
    pub did: String,
    /// The human identity this agent acts on behalf of.
    pub parent_identity_id: uuid::Uuid,
    /// Software agent label, e.g. `urn:atomic:agent:claude-code`.
    pub software_agent: Option<String>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    /// Grants issued to this agent before this instant are rejected.
    #[serde(default)]
    pub delegations_valid_from: Option<DateTime<Utc>>,
    /// Grants a client chose to **publish**, newest first.
    ///
    /// Advisory and usually incomplete — publishing is optional, so this is a
    /// visibility aid and never the set of valid grants.
    #[serde(default)]
    pub published_delegations: Vec<DelegationInfo>,
}

/// A delegation certificate as the server holds it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationInfo {
    /// `urn:atomic:delegation:<base32>`.
    pub id: String,
    pub delegator_identity_id: uuid::Uuid,
    pub delegate_identity_id: uuid::Uuid,
    /// `active` | `expired` | `revoked` | `superseded`.
    pub status: String,
    pub issued_at: DateTime<Utc>,
    pub expires_at: Option<DateTime<Utc>>,
    /// The signed certificate itself, verbatim. Returned so a client can
    /// re-verify rather than trust the parsed fields above.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<serde_json::Value>,
}

/// The result of setting or clearing an epoch.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EpochInfo {
    pub identity_id: uuid::Uuid,
    /// `None` means the epoch was cleared — grants are governed by their own
    /// expiry alone again.
    pub delegations_valid_from: Option<DateTime<Utc>>,
}

/// Public status of a delegation, for third-party verification.
///
/// Deliberately thin: it answers "is this still good?" for someone checking a
/// change's `delegation_id` and nothing more.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DelegationStatusInfo {
    pub id: String,
    /// Whether the grant is on the server's deny-list.
    ///
    /// Deliberately the only field: the endpoint is unauthenticated, so an
    /// unknown id and a live one answer identically and nothing about scope,
    /// parties or expiry leaks.
    pub revoked: bool,
}

// ---------------------------------------------------------------------------
// Request types
// ---------------------------------------------------------------------------

/// Request body for creating a new workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateWorkspaceRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub visibility: Visibility,
}

/// Request body for updating an existing workspace.
///
/// All fields are optional — only the fields that are present (non-`None`)
/// will be sent to the server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateWorkspaceRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
}

/// Request body for creating a new project within a workspace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CreateProjectRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub default_view: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    pub visibility: Visibility,
}

/// Request body for updating an existing project.
///
/// All fields are optional — only the fields that are present (non-`None`)
/// will be sent to the server.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpdateProjectRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_view: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<Visibility>,
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -- Visibility Display / FromStr --

    #[test]
    fn visibility_display() {
        assert_eq!(Visibility::Public.to_string(), "public");
        assert_eq!(Visibility::Private.to_string(), "private");
    }

    #[test]
    fn visibility_from_str_valid() {
        assert_eq!("public".parse::<Visibility>().unwrap(), Visibility::Public);
        assert_eq!(
            "private".parse::<Visibility>().unwrap(),
            Visibility::Private
        );
        // case-insensitive
        assert_eq!("PUBLIC".parse::<Visibility>().unwrap(), Visibility::Public);
        assert_eq!(
            "Private".parse::<Visibility>().unwrap(),
            Visibility::Private
        );
    }

    #[test]
    fn visibility_from_str_invalid() {
        let err = "nope".parse::<Visibility>().unwrap_err();
        assert!(err.contains("invalid visibility"));
        assert!(err.contains("nope"));
    }

    // -- Visibility serde --

    #[test]
    fn visibility_serde_roundtrip() {
        let v = Visibility::Public;
        let json = serde_json::to_string(&v).unwrap();
        assert_eq!(json, "\"public\"");
        let back: Visibility = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);

        let v = Visibility::Private;
        let json = serde_json::to_string(&v).unwrap();
        assert_eq!(json, "\"private\"");
        let back: Visibility = serde_json::from_str(&json).unwrap();
        assert_eq!(back, v);
    }

    // -- ApiResponse envelope --

    #[test]
    fn api_response_success_roundtrip() {
        let resp = ApiResponse {
            success: true,
            data: Some("hello".to_string()),
            error: None,
            metadata: None,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: ApiResponse<String> = serde_json::from_str(&json).unwrap();
        assert!(back.success);
        assert_eq!(back.data.unwrap(), "hello");
        assert!(back.error.is_none());
    }

    #[test]
    fn api_response_error_roundtrip() {
        let resp: ApiResponse<()> = ApiResponse {
            success: false,
            data: None,
            error: Some(ApiError {
                code: "NOT_FOUND".to_string(),
                message: "workspace not found".to_string(),
                details: None,
            }),
            metadata: None,
        };
        let json = serde_json::to_string(&resp).unwrap();
        let back: ApiResponse<()> = serde_json::from_str(&json).unwrap();
        assert!(!back.success);
        let err = back.error.unwrap();
        assert_eq!(err.code, "NOT_FOUND");
        assert_eq!(err.message, "workspace not found");
    }

    #[test]
    fn api_response_camel_case_keys() {
        let resp = ApiResponse {
            success: true,
            data: Some(42u32),
            error: None,
            metadata: Some(ResponseMetadata {
                page: 1,
                per_page: 20,
                total: 100,
                total_pages: 5,
            }),
        };
        let json = serde_json::to_string(&resp).unwrap();
        assert!(json.contains("\"perPage\""));
        assert!(json.contains("\"totalPages\""));
        assert!(!json.contains("per_page"));
        assert!(!json.contains("total_pages"));
    }

    #[test]
    fn api_response_missing_optional_fields() {
        // Minimal JSON with only the required `success` field — optional
        // fields should deserialize to None.
        let json = r#"{"success":true}"#;
        let resp: ApiResponse<String> = serde_json::from_str(json).unwrap();
        assert!(resp.success);
        assert!(resp.data.is_none());
        assert!(resp.error.is_none());
        assert!(resp.metadata.is_none());
    }

    // -- CreateWorkspaceRequest --

    #[test]
    fn create_workspace_request_roundtrip() {
        let req = CreateWorkspaceRequest {
            name: "my-workspace".to_string(),
            description: Some("A workspace".to_string()),
            visibility: Visibility::Public,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"name\""));
        let back: CreateWorkspaceRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "my-workspace");
        assert_eq!(back.visibility, Visibility::Public);
    }

    #[test]
    fn create_workspace_request_no_description() {
        let req = CreateWorkspaceRequest {
            name: "ws".to_string(),
            description: None,
            visibility: Visibility::Private,
        };
        let json = serde_json::to_string(&req).unwrap();
        // description should be omitted entirely
        assert!(!json.contains("description"));
    }

    // -- UpdateWorkspaceRequest --

    #[test]
    fn update_workspace_request_skip_none() {
        let req = UpdateWorkspaceRequest {
            name: Some("new-name".to_string()),
            description: None,
            visibility: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"name\""));
        assert!(!json.contains("description"));
        assert!(!json.contains("visibility"));
    }

    #[test]
    fn update_workspace_request_empty() {
        let req = UpdateWorkspaceRequest::default();
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, "{}");
    }

    // -- CreateHookRequest / UpdateHookRequest --

    #[test]
    fn create_hook_request_omits_absent_scopes() {
        let req = CreateHookRequest {
            name: "ci".to_string(),
            url: "https://ci.example.test/hooks".to_string(),
            events: vec!["views.landed".to_string()],
            scopes: None,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(
            !json.contains("scopes"),
            "None lets the server default apply"
        );
        let back: CreateHookRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.name, "ci");
        assert!(back.scopes.is_none());
    }

    #[test]
    fn create_hook_request_carries_scopes() {
        let req = CreateHookRequest {
            name: "ci".to_string(),
            url: "https://ci.example.test/hooks".to_string(),
            events: vec!["views.landed".to_string()],
            scopes: Some(vec!["draft".to_string(), "shared".to_string()]),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("scopes"));
        let back: CreateHookRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.scopes.unwrap().len(), 2);
    }

    #[test]
    fn update_hook_request_empty_is_empty_object() {
        let req = UpdateHookRequest::default();
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, "{}", "absent fields keep their current values");
    }

    #[test]
    fn update_hook_request_partial() {
        let req = UpdateHookRequest {
            enabled: Some(false),
            ..Default::default()
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("enabled"));
        assert!(!json.contains("url"));
    }

    // -- HookInfo / HookSecretInfo / RotatedHookInfo --

    /// The server serializes snake_case; the client accepts both spellings.
    fn hook_json(secret: Option<&str>) -> String {
        let mut v = serde_json::json!({
            "id": "00000000-0000-0000-0000-0000000000aa",
            "name": "ci",
            "url": "https://ci.example.test/hooks",
            "events": ["views.landed"],
            "scopes": ["shared"],
            "enabled": true,
            "created_at": "2026-12-29T10:00:00Z",
            "updated_at": "2026-12-29T10:00:00Z"
        });
        if let Some(secret) = secret {
            v["secret"] = serde_json::json!(secret);
        }
        v.to_string()
    }

    #[test]
    fn hook_info_deserializes_snake_case_and_carries_no_secret() {
        let info: HookInfo = serde_json::from_str(&hook_json(None)).unwrap();
        assert_eq!(info.name, "ci");
        assert_eq!(info.events, vec!["views.landed".to_string()]);
        assert_eq!(info.scopes, vec!["shared".to_string()]);
        assert!(info.enabled);
        assert_eq!(info.created_at.to_rfc3339(), "2026-12-29T10:00:00+00:00");
    }

    #[test]
    fn hook_info_deserializes_camel_case() {
        let json = r#"{
            "id": "00000000-0000-0000-0000-0000000000aa",
            "name": "ci",
            "url": "https://ci.example.test/hooks",
            "events": ["views.landed"],
            "scopes": ["shared"],
            "enabled": false,
            "createdAt": "2026-12-29T10:00:00Z",
            "updatedAt": "2026-12-29T10:00:00Z"
        }"#;
        let info: HookInfo = serde_json::from_str(json).unwrap();
        assert!(!info.enabled);
    }

    #[test]
    fn hook_secret_info_carries_the_secret() {
        let info: HookSecretInfo = serde_json::from_str(&hook_json(Some("abc123"))).unwrap();
        assert_eq!(info.secret, "abc123");
        let rotated: RotatedHookInfo = serde_json::from_str(&hook_json(Some("new456"))).unwrap();
        assert_eq!(rotated.secret, "new456");
    }

    #[test]
    fn hook_secret_types_redact_secret_in_debug() {
        let info: HookSecretInfo =
            serde_json::from_str(&hook_json(Some("super_secret_create"))).unwrap();
        let debug = format!("{:?}", info);
        assert!(!debug.contains("super_secret_create"), "{debug}");
        assert!(debug.contains("[REDACTED]"), "{debug}");

        let rotated: RotatedHookInfo =
            serde_json::from_str(&hook_json(Some("super_secret_rotate"))).unwrap();
        let debug = format!("{:?}", rotated);
        assert!(!debug.contains("super_secret_rotate"), "{debug}");
        assert!(debug.contains("[REDACTED]"), "{debug}");
    }

    #[test]
    fn update_hook_request_snake_and_camel() {
        // PATCH bodies the CLI itself produces (camelCase) round-trip.
        let req = UpdateHookRequest {
            url: Some("https://ci2.example.test/hooks".to_string()),
            ..Default::default()
        };
        let json = serde_json::to_string(&req).unwrap();
        let back: UpdateHookRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.url.as_deref(), Some("https://ci2.example.test/hooks"));
    }

    // -- CreateProjectRequest --

    #[test]
    fn create_project_request_roundtrip() {
        let req = CreateProjectRequest {
            name: "my-project".to_string(),
            description: Some("A project".to_string()),
            default_view: "main".to_string(),
            kind: Some("rust".to_string()),
            visibility: Visibility::Private,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(json.contains("\"default_view\""));
        let back: CreateProjectRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.default_view, "main");
        assert_eq!(back.kind.as_deref(), Some("rust"));
    }

    #[test]
    fn create_project_request_omits_none_optionals() {
        let req = CreateProjectRequest {
            name: "proj".to_string(),
            description: None,
            default_view: "main".to_string(),
            kind: None,
            visibility: Visibility::Public,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("description"));
        assert!(!json.contains("kind"));
    }

    // -- UpdateProjectRequest --

    #[test]
    fn update_project_request_skip_none() {
        let req = UpdateProjectRequest {
            name: None,
            description: None,
            default_view: Some("dev".to_string()),
            visibility: Some(Visibility::Public),
        };
        let json = serde_json::to_string(&req).unwrap();
        assert!(!json.contains("\"name\""));
        assert!(!json.contains("description"));
        assert!(json.contains("\"default_view\""));
        assert!(json.contains("\"visibility\""));
    }

    #[test]
    fn update_project_request_empty() {
        let req = UpdateProjectRequest::default();
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, "{}");
    }

    // -- WorkspaceInfo / ProjectInfo camelCase --

    #[test]
    fn workspace_info_camel_case() {
        let json = r#"{
            "id": "00000000-0000-0000-0000-000000000001",
            "tenantId": "00000000-0000-0000-0000-000000000002",
            "name": "workspace",
            "slug": "workspace",
            "description": null,
            "ownerId": "00000000-0000-0000-0000-000000000003",
            "visibility": "public",
            "createdAt": "2025-01-01T00:00:00Z",
            "updatedAt": "2025-01-01T00:00:00Z"
        }"#;
        let ws: WorkspaceInfo = serde_json::from_str(json).unwrap();
        assert_eq!(ws.name, "workspace");
        assert_eq!(ws.visibility, Visibility::Public);

        // Re-serialize and verify camelCase keys
        let out = serde_json::to_string(&ws).unwrap();
        assert!(out.contains("tenantId"));
        assert!(out.contains("ownerId"));
        assert!(out.contains("createdAt"));
        assert!(out.contains("updatedAt"));
        assert!(!out.contains("tenant_id"));
    }

    #[test]
    fn project_info_camel_case() {
        let json = r#"{
            "id": "00000000-0000-0000-0000-000000000010",
            "workspaceId": "00000000-0000-0000-0000-000000000020",
            "name": "project",
            "slug": "project",
            "description": "desc",
            "defaultView": "main",
            "visibility": "private",
            "createdAt": "2025-06-01T12:00:00Z",
            "updatedAt": "2025-06-01T12:00:00Z"
        }"#;
        let proj: ProjectInfo = serde_json::from_str(json).unwrap();
        assert_eq!(proj.default_view, "main");
        assert_eq!(proj.visibility, Visibility::Private);

        let out = serde_json::to_string(&proj).unwrap();
        assert!(out.contains("workspaceId"));
        assert!(out.contains("defaultView"));
        assert!(!out.contains("workspace_id"));
        assert!(!out.contains("default_view"));
    }
}

/// Request body for enrolling an agent identity.
///
/// The certificate is the load-bearing field: the server verifies its proof
/// against the *registered* public key of the caller, which is what ties the
/// agent key to a human it already knows. `publicKey` is carried separately
/// only so the server can reject a body whose two halves disagree before doing
/// crypto.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EnrollAgentRequest {
    pub name: String,
    pub email: Option<String>,
    /// Base32 Ed25519 public key of the agent.
    pub public_key: String,
    /// The signed `AgentDelegation` document.
    pub certificate: serde_json::Value,
}

/// Request body for issuing or renewing a delegation on an existing agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PushDelegationRequest {
    /// The signed `AgentDelegation` document.
    pub certificate: serde_json::Value,
}

/// Request body for revoking a delegation.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RevokeDelegationRequest {
    /// The signed `DelegationRevocation` document.
    pub revocation: serde_json::Value,
}

// ---------------------------------------------------------------------------
// Project webhook subscriptions (`atomic hook …`)
// ---------------------------------------------------------------------------

/// A webhook subscription returned by the management API.
///
/// Deliberately secret-free: the signing secret is returned only by the
/// create ([`HookSecretInfo`]) and rotate-secret ([`RotatedHookInfo`])
/// responses.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookInfo {
    pub id: uuid::Uuid,
    pub name: String,
    /// Absolute http/https destination the events are POSTed to.
    pub url: String,
    /// Subscribed event types (e.g. `views.landed`).
    pub events: Vec<String>,
    /// Subscribed view scopes (`draft`, `shared`, or both).
    pub scopes: Vec<String>,
    pub enabled: bool,
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    #[serde(alias = "updated_at")]
    pub updated_at: DateTime<Utc>,
}

/// A webhook subscription together with its signing secret — the create
/// response. The secret is shown **once**; store it securely.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookSecretInfo {
    pub id: uuid::Uuid,
    pub name: String,
    pub url: String,
    pub events: Vec<String>,
    pub scopes: Vec<String>,
    pub enabled: bool,
    /// HMAC-SHA256 signing secret (hex). Not shown again — use
    /// rotate-secret to obtain a new one.
    pub secret: String,
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    #[serde(alias = "updated_at")]
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for HookSecretInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookSecretInfo")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("events", &self.events)
            .field("scopes", &self.scopes)
            .field("enabled", &self.enabled)
            .field("secret", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// The rotate-secret response: the subscription with its **new** signing
/// secret. The old secret stops being valid immediately.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotatedHookInfo {
    pub id: uuid::Uuid,
    pub name: String,
    pub url: String,
    pub events: Vec<String>,
    pub scopes: Vec<String>,
    pub enabled: bool,
    /// The new HMAC-SHA256 signing secret (hex). Not shown again.
    pub secret: String,
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    #[serde(alias = "updated_at")]
    pub updated_at: DateTime<Utc>,
}

impl std::fmt::Debug for RotatedHookInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RotatedHookInfo")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("url", &self.url)
            .field("events", &self.events)
            .field("scopes", &self.scopes)
            .field("enabled", &self.enabled)
            .field("secret", &"[REDACTED]")
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

/// Request body for creating a webhook subscription.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateHookRequest {
    /// URL-safe name, unique within the project.
    pub name: String,
    /// Absolute `http`/`https` destination.
    pub url: String,
    /// Event types to subscribe to (each from the supported set).
    pub events: Vec<String>,
    /// View scopes to subscribe to (`draft`, `shared`, or both). `None`
    /// lets the server apply its default (`["shared"]`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
}

/// Request body for updating a webhook subscription — every field optional;
/// absent fields keep their current values.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateHookRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub events: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scopes: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}
