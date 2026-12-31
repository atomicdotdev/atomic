//! Wire tests for the OAuth device-approval transport against a canned HTTP
//! server.
//!
//! Pins the exact request/response contract the server half implements:
//! paths, methods, the Bearer header, JSON bodies, the `ApiResponse`
//! envelope (including `data: null` for unit responses), error-body
//! unwrapping, and the two hard safety behaviors — never following a
//! redirect while carrying credentials, and refusing a device request whose
//! canonical server URL points at a different origin than the one serving
//! it.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use atomic_remote::oauth::{DeviceAuthorizationDetails, OAuthClient};
use serde_json::json;

/// One scripted HTTP response.
struct Response {
    status: u16,
    body: String,
    /// Extra raw header lines, e.g. `Location: https://other.test`.
    headers: Vec<String>,
}

impl Response {
    fn ok(body: String) -> Self {
        Self {
            status: 200,
            body,
            headers: Vec::new(),
        }
    }

    fn with_status(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            headers: Vec::new(),
        }
    }

    fn redirect(location: &str) -> Self {
        Self {
            status: 302,
            body: String::new(),
            headers: vec![format!("Location: {location}")],
        }
    }
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Found",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    }
}

/// Read one full HTTP request (headers plus Content-Length body).
fn read_request(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 8192];
    let header_end = loop {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            return Ok(String::from_utf8_lossy(&buf).to_string());
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = headers
        .lines()
        .find_map(|line| {
            let lower = line.to_ascii_lowercase();
            lower
                .strip_prefix("content-length:")
                .and_then(|value| value.trim().parse::<usize>().ok())
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Ok(String::from_utf8_lossy(&buf).to_string())
}

/// Serve scripted responses in order, one connection each, recording every
/// request verbatim. The script is given the server's base URL so responses
/// can echo it back (device requests carry a canonical URL the client
/// verifies). Returns the base URL and the request log.
fn serve(script: impl FnOnce(&str) -> Vec<Response>) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let base = format!("http://{}", listener.local_addr().unwrap());
    let responses = script(&base);
    let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let log = requests.clone();
    std::thread::spawn(move || {
        for response in responses {
            let (mut stream, _) = match listener.accept() {
                Ok(accepted) => accepted,
                Err(_) => break,
            };
            let request = read_request(&mut stream).unwrap_or_default();
            log.lock().unwrap().push(request);
            let mut head = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
                response.status,
                reason(response.status),
                response.body.len()
            );
            for header in &response.headers {
                head.push_str(header);
                head.push_str("\r\n");
            }
            let raw = format!("{head}\r\n{}", response.body);
            let _ = stream.write_all(raw.as_bytes());
            let _ = stream.flush();
        }
    });
    (base, requests)
}

fn client(base: &str) -> OAuthClient {
    OAuthClient::new(base, "test-jwt").expect("client")
}

/// A pending device request served as the server would render it — the
/// `ApiResponse` envelope around the details, with the canonical URL
/// matching `base`.
fn device_request_body(base: &str) -> String {
    json!({
        "success": true,
        "data": {
            "requestId": "11111111-2222-3333-4444-555555555555",
            "clientId": "client-abc",
            "clientName": "Atomic Web",
            "scope": "storage:read storage:manage",
            "serverUrl": base,
            "expiresAt": "2099-01-01T00:00:00Z"
        }
    })
    .to_string()
}

fn requests(requests: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    requests.lock().unwrap().clone()
}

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
async fn approve_posts_the_request_id_json() {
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
    let body = approve.split("\r\n\r\n").nth(1).unwrap_or_default();
    let parsed: serde_json::Value = serde_json::from_str(body).expect("json body");
    assert_eq!(
        parsed["requestId"].as_str().unwrap(),
        "11111111-2222-3333-4444-555555555555"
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
