//! Types for the OAuth device-approval and application-grant APIs.
//!
//! Wire shapes for the apex-scoped OAuth endpoints behind `atomic auth`:
//! the pending-request details shown before an approval, the grant list
//! behind `auth connections`, and the approve/deny body. Serialized
//! camelCase to match the rest of the storage API, with snake_case aliases
//! so either spelling of a response deserializes.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Types
// ---------------------------------------------------------------------------

/// A live pending device authorization request, as shown for approval.
///
/// Returned by `GET /oauth/device/requests/{user_code}`. Only live pending
/// requests are served; everything else is an error on the wire.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceAuthorizationDetails {
    /// Server-assigned ID of the pending request; echoed on approve/deny.
    #[serde(alias = "request_id")]
    pub request_id: uuid::Uuid,
    /// OAuth client ID of the application asking for access.
    #[serde(alias = "client_id")]
    pub client_id: String,
    /// Registered display name of that application.
    #[serde(alias = "client_name")]
    pub client_name: String,
    /// Space-separated scopes the application asked for.
    pub scope: String,
    /// The server's canonical absolute URL, for display and verification.
    #[serde(alias = "server_url")]
    pub server_url: String,
    /// When the pending request expires (RFC 3339).
    #[serde(alias = "expires_at")]
    pub expires_at: DateTime<Utc>,
}

/// One of the caller's active application grants.
///
/// Returned by `GET /oauth/grants`. Only the human's own grants are listed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApplicationGrantResponse {
    /// ID of the grant; the argument to `atomic auth revoke`.
    pub id: uuid::Uuid,
    /// OAuth client ID of the application holding the grant.
    #[serde(alias = "client_id")]
    pub client_id: String,
    /// Registered display name of that application.
    #[serde(alias = "client_name")]
    pub client_name: String,
    /// The human identity the grant is bound to.
    #[serde(alias = "identity_id")]
    pub identity_id: uuid::Uuid,
    /// Space-separated scopes actually granted.
    pub scope: String,
    /// When the grant was created (RFC 3339).
    #[serde(alias = "created_at")]
    pub created_at: DateTime<Utc>,
    /// When the grant expires, if ever (RFC 3339, nullable).
    #[serde(alias = "expires_at")]
    pub expires_at: Option<DateTime<Utc>>,
}

/// Body for approve/deny: the request ID fetched from the pending request,
/// proving the client saw the same request it is deciding on.
///
/// Serialized as `{"request_id":"…"}` exactly as the approval contract
/// specifies; the camelCase spelling is accepted on read for tolerance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceApprovalRequest {
    #[serde(alias = "requestId")]
    pub request_id: uuid::Uuid,
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST_JSON: &str = r#"{
        "request_id": "11111111-2222-3333-4444-555555555555",
        "client_id": "client-abc",
        "client_name": "Atomic Web",
        "scope": "storage:read storage:manage",
        "server_url": "https://atomic.storage",
        "expires_at": "2026-12-31T12:00:00Z"
    }"#;

    #[test]
    fn device_details_deserializes_snake_case() {
        let details: DeviceAuthorizationDetails = serde_json::from_str(REQUEST_JSON).unwrap();
        assert_eq!(
            details.request_id.to_string(),
            "11111111-2222-3333-4444-555555555555"
        );
        assert_eq!(details.client_id, "client-abc");
        assert_eq!(details.client_name, "Atomic Web");
        assert_eq!(details.scope, "storage:read storage:manage");
        assert_eq!(details.server_url, "https://atomic.storage");
        assert_eq!(details.expires_at.to_rfc3339(), "2026-12-31T12:00:00+00:00");
    }

    #[test]
    fn device_details_deserializes_camel_case() {
        let details: DeviceAuthorizationDetails = serde_json::from_str(
            r#"{
                "requestId": "11111111-2222-3333-4444-555555555555",
                "clientId": "client-abc",
                "clientName": "Atomic Web",
                "scope": "storage:read",
                "serverUrl": "https://atomic.storage",
                "expiresAt": "2026-12-31T12:00:00Z"
            }"#,
        )
        .unwrap();
        assert_eq!(details.client_id, "client-abc");
        assert_eq!(details.client_name, "Atomic Web");
    }

    #[test]
    fn device_details_tolerates_extra_fields() {
        let details: DeviceAuthorizationDetails = serde_json::from_str(
            r#"{"requestId":"11111111-2222-3333-4444-555555555555","clientId":"c","clientName":"n","scope":"s","serverUrl":"https://h","expiresAt":"2026-12-31T12:00:00Z","futureField":42}"#,
        )
        .unwrap();
        assert_eq!(details.client_id, "c");
    }

    #[test]
    fn grant_response_roundtrip_with_optional_expiry() {
        let base = r#"{
            "id": "99999999-8888-7777-6666-555555555555",
            "client_id": "client-abc",
            "client_name": "Atomic Web",
            "identity_id": "11111111-1111-1111-1111-111111111111",
            "scope": "storage:read",
            "created_at": "2026-12-01T09:00:00Z"
        }"#;
        let grant: ApplicationGrantResponse = serde_json::from_str(base).unwrap();
        assert!(grant.expires_at.is_none());

        let with_expiry = base.replace(
            "\"created_at\": \"2026-12-01T09:00:00Z\"",
            "\"created_at\": \"2026-12-01T09:00:00Z\", \"expires_at\": \"2027-01-01T00:00:00Z\"",
        );
        let grant: ApplicationGrantResponse = serde_json::from_str(&with_expiry).unwrap();
        assert_eq!(
            grant.expires_at.map(|d| d.to_rfc3339()),
            Some("2027-01-01T00:00:00+00:00".to_string())
        );
    }

    #[test]
    fn approval_request_serializes_the_contract_field() {
        let body = DeviceApprovalRequest {
            request_id: "11111111-2222-3333-4444-555555555555".parse().unwrap(),
        };
        // The contract's JSON is `{"request_id": UUID}` — asserted against a
        // literal, not against this struct's own derive.
        let json = serde_json::to_string(&body).unwrap();
        assert_eq!(
            json,
            r#"{"request_id":"11111111-2222-3333-4444-555555555555"}"#
        );
        // The camelCase spelling is tolerated on read.
        let back: DeviceApprovalRequest =
            serde_json::from_str(r#"{"requestId":"11111111-2222-3333-4444-555555555555"}"#)
                .unwrap();
        assert_eq!(back.request_id, body.request_id);
        let back: DeviceApprovalRequest = serde_json::from_str(&json).unwrap();
        assert_eq!(back.request_id, body.request_id);
    }
}
