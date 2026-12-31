//! Wire tests for the OAuth grant endpoints and error/validation behavior
//! against a canned HTTP server: the grants list and revoke paths, error
//! envelope mapping, path-parameter validation, and path-prefix handling.

mod oauth_common;

use oauth_common::{client, json, requests, serve, OAuthClient, Response};

// ── grants ────────────────────────────────────────────────────────

#[tokio::test]
async fn list_grants_gets_the_oauth_grants_path() {
    let grant = json!({
        "id": "99999999-8888-7777-6666-555555555555",
        "client_id": "client-abc",
        "client_name": "Atomic Web",
        "identity_id": "11111111-1111-1111-1111-111111111111",
        "scope": "storage:read",
        "created_at": "2026-12-01T09:00:00Z",
        "expires_at": null
    });
    let (base, log) = serve(|_base| {
        vec![Response::ok(
            json!({"success": true, "data": [grant]}).to_string(),
        )]
    });
    let grants = client(&base).list_grants().await.expect("grants");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].client_name, "Atomic Web");
    assert_eq!(grants[0].expires_at, None);
    let log = requests(&log);
    assert!(
        log[0].starts_with("GET /oauth/grants HTTP/1.1"),
        "{}",
        log[0]
    );
}

#[tokio::test]
async fn revoke_posts_to_the_grant_revoke_path_with_canonical_uuid() {
    let (base, log) = serve(|_base| {
        vec![Response::ok(
            json!({"success": true, "data": null}).to_string(),
        )]
    });
    client(&base)
        .revoke_grant("99999999-8888-7777-6666-555555555555")
        .await
        .expect("revoke");
    let log = requests(&log);
    assert!(
        log[0]
            .starts_with("POST /oauth/grants/99999999-8888-7777-6666-555555555555/revoke HTTP/1.1"),
        "{}",
        log[0]
    );
    // Bodyless POST: nothing after the header block.
    assert!(
        !log[0]
            .split("\r\n\r\n")
            .nth(1)
            .unwrap_or_default()
            .contains('{'),
        "{}",
        log[0]
    );
}

#[tokio::test]
async fn revoke_rejects_a_non_uuid_grant_id_without_a_request() {
    let (base, log) = serve(|_base| vec![]);
    let err = client(&base)
        .revoke_grant("../grants")
        .await
        .expect_err("not a UUID");
    assert!(err.to_string().contains("not a UUID"), "{err}");
    assert!(requests(&log).is_empty());
}

// ── error envelope and validation ─────────────────────────────────

#[tokio::test]
async fn unauthorized_error_maps_to_an_auth_error() {
    let (base, _log) = serve(|_base| {
        vec![Response::with_status(
            401,
            json!({"success": false, "error": {"code": "UNAUTHORIZED", "message": "bad token"}})
                .to_string(),
        )]
    });
    let err = client(&base).list_grants().await.expect_err("401");
    assert!(err.is_auth_error(), "{err}");
    assert!(err.to_string().contains("bad token"), "{err}");
}

#[tokio::test]
async fn unknown_user_code_maps_to_not_found() {
    let (base, _log) = serve(|_base| {
        vec![Response::with_status(
        404,
        json!({"success": false, "error": {"code": "NOT_FOUND", "message": "no pending request for that code"}}).to_string(),
    )]
    });
    let err = client(&base)
        .get_device_request("ZZZZ-0000")
        .await
        .unwrap_err();
    assert!(err.is_not_found(), "{err}");
    assert!(err.to_string().contains("no pending request"), "{err}");
}

#[tokio::test]
async fn invalid_user_code_never_reaches_the_network() {
    let (base, log) = serve(|_base| vec![]);
    for bad in ["AB/CD", "AB CD", "../admin", "AB?CD"] {
        let err = client(&base).get_device_request(bad).await.unwrap_err();
        assert!(
            err.to_string().contains("invalid character"),
            "{bad}: {err}"
        );
    }
    assert!(requests(&log).is_empty());
}

#[tokio::test]
async fn path_prefix_and_trailing_slash_are_preserved_on_the_wire() {
    let (base, log) = serve(|_base| {
        vec![Response::ok(
            json!({"success": true, "data": []}).to_string(),
        )]
    });
    let with_prefix = format!("{base}/atomic");
    let client = OAuthClient::new(&with_prefix, "test-jwt").unwrap();
    client.list_grants().await.expect("grants");
    let log = requests(&log);
    assert!(
        log[0].starts_with("GET /atomic/oauth/grants HTTP/1.1"),
        "{}",
        log[0]
    );

    let (base2, log2) = serve(|_base| {
        vec![Response::ok(
            json!({"success": true, "data": []}).to_string(),
        )]
    });
    let with_slash = format!("{base2}/atomic/");
    let client = OAuthClient::new(&with_slash, "test-jwt").unwrap();
    client.list_grants().await.expect("grants");
    let log = requests(&log2);
    assert!(
        log[0].starts_with("GET /atomic/oauth/grants HTTP/1.1"),
        "{}",
        log[0]
    );
}

#[tokio::test]
async fn success_without_data_is_an_error_not_a_silent_ok() {
    let (base, _log) = serve(|_base| vec![Response::ok(json!({"success": true}).to_string())]);
    let err = client(&base).list_grants().await.unwrap_err();
    assert!(err.to_string().contains("no data"), "{err}");
}
