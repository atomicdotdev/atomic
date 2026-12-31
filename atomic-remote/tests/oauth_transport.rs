//! Wire tests for the OAuth device-approval flow against a canned HTTP
//! server.
//!
//! Pins the request/response contract the server half implements: paths,
//! methods, the Bearer header, the contract-literal approve body, the
//! `ApiResponse` envelope, and the two hard safety behaviors — never
//! following a redirect while carrying credentials, and refusing a device
//! request whose canonical server URL names anything other than the exact
//! deployment being approved.

mod oauth_common;

use atomic_remote::oauth::DeviceAuthorizationDetails;
use oauth_common::{client, device_request_body, json, requests, serve, Response};

// ── device request fetch ─────────────────────────────────────────

#[tokio::test]
async fn get_device_request_uses_the_agreed_path_and_bearer() {
    let (base, log) = serve(|base| vec![Response::ok(device_request_body(base))]);
    let details: DeviceAuthorizationDetails = client(&base)
        .get_device_request("ABCD-1234")
        .await
        .expect("fetch");
    assert_eq!(details.client_name, "Atomic Web");
    assert_eq!(details.client_id, "client-abc");
    assert_eq!(
        details.request_id.to_string(),
        "11111111-2222-3333-4444-555555555555"
    );
    assert_eq!(details.server_url, base);

    let log = requests(&log);
    assert_eq!(log.len(), 1);
    let request = &log[0];
    assert!(
        request.starts_with("GET /oauth/device/requests/ABCD-1234 HTTP/1.1"),
        "{request}"
    );
    assert!(
        request.contains("authorization: Bearer test-jwt\r\n")
            || request.contains("Authorization: Bearer test-jwt\r\n"),
        "missing bearer header: {request}"
    );
    assert!(
        request.to_ascii_lowercase().contains("user-agent: atomic/"),
        "{request}"
    );
}

#[tokio::test]
async fn get_device_request_serves_snake_case_fields_too() {
    let (base, log) = serve(|base| {
        vec![Response::ok(
            json!({
                "success": true,
                "data": {
                    "request_id": "11111111-2222-3333-4444-555555555555",
                    "client_id": "client-abc",
                    "client_name": "Atomic Web",
                    "scope": "storage:read",
                    "server_url": base,
                    "expires_at": "2099-01-01T00:00:00Z"
                }
            })
            .to_string(),
        )]
    });
    let details = client(&base).get_device_request("ABCD-1234").await.unwrap();
    assert_eq!(details.scope, "storage:read");
    assert_eq!(details.server_url, base);
    assert_eq!(requests(&log).len(), 1);
}

#[tokio::test]
async fn approve_posts_the_contract_body() {
    let (base, log) = serve(|base| {
        vec![
            Response::ok(device_request_body(base)),
            Response::ok(json!({"success": true, "data": null}).to_string()),
        ]
    });
    let client = client(&base);
    let details = client.get_device_request("ABCD-1234").await.unwrap();
    client
        .approve_device_request("ABCD-1234", details.request_id)
        .await
        .expect("approve");

    let log = requests(&log);
    assert_eq!(log.len(), 2);
    let approve = &log[1];
    assert!(
        approve.starts_with("POST /oauth/device/requests/ABCD-1234/approve HTTP/1.1"),
        "{approve}"
    );
    assert!(
        approve.contains("authorization: Bearer test-jwt\r\n")
            || approve.contains("Authorization: Bearer test-jwt\r\n"),
        "{approve}"
    );
    // The body is checked against the contract's literal JSON
    // `{"request_id": UUID}` — not against this crate's own serialization.
    let body = approve.split("\r\n\r\n").nth(1).unwrap_or_default();
    assert_eq!(
        body.trim(),
        r#"{"request_id":"11111111-2222-3333-4444-555555555555"}"#
    );
}

#[tokio::test]
async fn deny_posts_to_the_deny_endpoint() {
    let (base, log) = serve(|base| {
        vec![
            Response::ok(device_request_body(base)),
            Response::ok(json!({"success": true, "data": null}).to_string()),
        ]
    });
    let client = client(&base);
    let details = client.get_device_request("ABCD-1234").await.unwrap();
    client
        .deny_device_request("ABCD-1234", details.request_id)
        .await
        .expect("deny");
    let log = requests(&log);
    assert!(
        log[1].starts_with("POST /oauth/device/requests/ABCD-1234/deny HTTP/1.1"),
        "{}",
        log[1]
    );
}

#[tokio::test]
async fn approve_error_body_is_surfaced() {
    let (base, log) = serve(|base| {
        vec![
            Response::ok(device_request_body(base)),
            Response::with_status(
                409,
                json!({"success": false, "error": {"code": "REQUEST_ALREADY_DECIDED", "message": "request no longer pending"}}).to_string(),
            ),
        ]
    });
    let client = client(&base);
    let details = client.get_device_request("ABCD-1234").await.unwrap();
    let err = client
        .approve_device_request("ABCD-1234", details.request_id)
        .await
        .expect_err("already decided");
    // The server's message is surfaced with the status (code dropped, as
    // the storage client does).
    assert!(err.to_string().contains("no longer pending"), "{err}");
    assert!(err.to_string().contains("409"), "{err}");
    assert_eq!(requests(&log).len(), 2);
}

// ── redirects and origins ─────────────────────────────────────────

#[tokio::test]
async fn a_redirect_is_refused_without_forwarding_credentials() {
    let (base, log) =
        serve(|_base| vec![Response::redirect("https://attacker.example.test/oauth")]);
    let err = client(&base)
        .get_device_request("ABCD-1234")
        .await
        .expect_err("redirect must be refused");
    assert!(err.to_string().contains("302"), "{err}");
    assert!(err.to_string().contains("attacker.example.test"), "{err}");
    assert!(
        err.to_string().contains("never"),
        "must explain the refusal: {err}"
    );
    // Exactly one request: the client did not chase the redirect.
    assert_eq!(requests(&log).len(), 1);
}

#[tokio::test]
async fn a_canonical_server_url_on_another_origin_is_refused() {
    let (base, _log) = serve(|_base| {
        vec![Response::ok(
            json!({
                "success": true,
                "data": {
                    "requestId": "11111111-2222-3333-4444-555555555555",
                    "clientId": "client-abc",
                    "clientName": "Atomic Web",
                    "scope": "storage:read",
                    "serverUrl": "https://other-origin.example.test",
                    "expiresAt": "2099-01-01T00:00:00Z"
                }
            })
            .to_string(),
        )]
    });
    let err = client(&base)
        .get_device_request("ABCD-1234")
        .await
        .expect_err("origin mismatch");
    assert!(
        err.to_string().contains("other-origin.example.test"),
        "{err}"
    );
    assert!(err.to_string().contains("refusing"), "{err}");
}

#[tokio::test]
async fn a_canonical_server_url_with_a_different_deployment_path_is_refused() {
    // Same origin, different path: a different deployment than the one the
    // user is approving against — the UI displays the canonical URL, so it
    // must be the exact deployment.
    let (base, _log) = serve(|base| {
        vec![Response::ok(
            json!({
                "success": true,
                "data": {
                    "requestId": "11111111-2222-3333-4444-555555555555",
                    "clientId": "client-abc",
                    "clientName": "Atomic Web",
                    "scope": "storage:read",
                    "serverUrl": format!("{base}/elsewhere"),
                    "expiresAt": "2099-01-01T00:00:00Z"
                }
            })
            .to_string(),
        )]
    });
    let err = client(&base)
        .get_device_request("ABCD-1234")
        .await
        .expect_err("deployment path mismatch");
    assert!(err.to_string().contains("elsewhere"), "{err}");
    assert!(err.to_string().contains("deployment path"), "{err}");
}

#[tokio::test]
async fn a_canonical_server_url_breaking_the_url_rules_is_refused() {
    // The canonical URL is held to the same rules as --server-url.
    for canonical in ["https://alice@127.0.0.1", "https://127.0.0.1?x=1"] {
        let (base, _log) = serve(|_base| {
            vec![Response::ok(
                json!({
                    "success": true,
                    "data": {
                        "requestId": "11111111-2222-3333-4444-555555555555",
                        "clientId": "client-abc",
                        "clientName": "Atomic Web",
                        "scope": "storage:read",
                        "serverUrl": canonical,
                        "expiresAt": "2099-01-01T00:00:00Z"
                    }
                })
                .to_string(),
            )]
        });
        let err = client(&base)
            .get_device_request("ABCD-1234")
            .await
            .expect_err("rule-breaking canonical URL");
        assert!(
            err.to_string().contains("canonical server URL"),
            "{canonical}: {err}"
        );
    }
}
