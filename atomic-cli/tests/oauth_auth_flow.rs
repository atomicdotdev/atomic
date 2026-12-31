//! End-to-end CLI tests for `atomic auth` against a canned HTTP server.
//!
//! These drive the real binary (identity creation, config, JWT minting, HTTP
//! transport, prompts) exactly as a user's device-flow approval would, and
//! pin the security-critical behaviors:
//!
//! - the identity bound to the matching named server profile resolves — even
//!   with `ATOMIC_AGENT_IDENTITY` pointing elsewhere and a *different*
//!   default identity set;
//! - the presented Bearer JWT is keyed by that human's Ed25519 key (decoded
//!   and compared against the store), never the default's;
//! - `--yes` approves on the wire;
//! - without `--yes` and with stdin closed, the command fails and **no
//!   approval request is sent**;
//! - `connections --json` and `revoke` hit the agreed paths.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};

use atomic_identity::IdentityStore;
use data_encoding::BASE64URL_NOPAD;
use serde_json::json;

/// One scripted HTTP response.
struct Response {
    status: u16,
    body: String,
}

/// Serve scripted responses sequentially (across connections and CLI
/// processes), recording each raw request. The script receives the server's
/// base URL so responses can echo it back.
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
            let reason = if response.status == 200 {
                "OK"
            } else {
                "Error"
            };
            let raw = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                response.status,
                reason,
                response.body.len(),
                response.body
            );
            let _ = stream.write_all(raw.as_bytes());
            let _ = stream.flush();
        }
    });
    (base, requests)
}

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

/// Isolated global config + identity store, a named human server profile,
/// and a decoy default identity — the layout `atomic identity register
/// <url> --identity <name> --server-name oauth-smoke` produces, plus an
/// unrelated default to prove no silent fallback.
struct Fixture {
    global: tempfile::TempDir,
    agent_identity_env: &'static str,
}

impl Fixture {
    fn new(server_url: &str) -> Self {
        let global = tempfile::tempdir().unwrap();
        let fixture = Self {
            global,
            agent_identity_env: "nonexistent-agent-must-not-be-selected",
        };
        // Two identities: the human bound to the server profile, and an
        // unrelated *default* — the one a silent fallback would wrongly pick.
        fixture.run_identity_new("smoke-human", "smoke@example.test", false);
        fixture.run_identity_new("other-human", "other@example.test", true);
        std::fs::write(
            fixture.global.path().join("config.toml"),
            format!(
                "[servers.oauth-smoke]\nurl = \"{server_url}\"\nidentity = \"smoke-human\"\ndefault_org = \"smoke-human\"\n"
            ),
        )
        .unwrap();
        fixture
    }

    fn run_identity_new(&self, name: &str, email: &str, set_default: bool) {
        let mut command = self.command(&["identity", "new", name, "--email", email]);
        if set_default {
            command.arg("--set-default");
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "identity new {name}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_atomic"));
        command
            .env("ATOMIC_CONFIG_DIR", self.global.path())
            .env("ATOMIC_AGENT_IDENTITY", self.agent_identity_env)
            .env_remove("ATOMIC_DELEGATION")
            .stdin(Stdio::null())
            .args(args);
        command
    }

    /// The base32 public key of a stored identity, for JWT `kid` checks.
    fn public_key_of(&self, name: &str) -> String {
        let store = IdentityStore::open_existing(&self.global.path().join("identities")).unwrap();
        let identity = store.load_by_name(name).unwrap();
        identity.public_key_base32()
    }
}

/// The `Authorization: Bearer` JWT of a recorded request, decoded header.
fn bearer_kid(request: &str) -> String {
    let authorization = request
        .lines()
        .find(|line| line.to_ascii_lowercase().starts_with("authorization:"))
        .expect("request carries an Authorization header");
    let token = authorization
        .rsplit_once(' ')
        .expect("bearer token")
        .1
        .trim();
    assert!(token.contains('.'), "JWT-shaped token: {token}");
    let header_json = BASE64URL_NOPAD
        .decode(token.split('.').next().unwrap().as_bytes())
        .expect("base64url header");
    let header: serde_json::Value = serde_json::from_slice(&header_json).unwrap();
    header["kid"].as_str().expect("kid").to_string()
}

fn device_request_response(base: &str) -> Response {
    Response {
        status: 200,
        body: json!({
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
        .to_string(),
    }
}

fn unit_response() -> Response {
    Response {
        status: 200,
        body: json!({"success": true, "data": null}).to_string(),
    }
}

fn requests(log: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    log.lock().unwrap().clone()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).to_string()
}

#[test]
fn connect_yes_approves_as_the_profile_bound_human() {
    let (base, log) = serve(|base| vec![device_request_response(base), unit_response()]);

    let fixture = Fixture::new(&base);
    let output = fixture
        .command(&[
            "auth",
            "connect",
            "ABCD-1234",
            "--server-url",
            &base,
            "--yes",
        ])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "stderr: {}\nstdout: {}",
        stderr(&output),
        stdout(&output)
    );

    let stdout = stdout(&output);
    // The resolved identity is displayed — the server-bound human, and how
    // it was chosen.
    assert!(stdout.contains("smoke-human"), "{stdout}");
    assert!(
        stdout.contains("bound to server profile"),
        "provenance shown: {stdout}"
    );
    // The registered client and canonical destination are displayed.
    assert!(stdout.contains("Atomic Web"), "{stdout}");
    assert!(stdout.contains(base.as_str()), "{stdout}");
    // The scope boundaries are displayed.
    assert!(stdout.contains("storage:read"), "{stdout}");
    assert!(stdout.contains("NEVER be able to"), "{stdout}");
    assert!(stdout.contains("push source code"), "{stdout}");
    // Approval recorded.
    assert!(stdout.contains("Approved"), "{stdout}");

    let log = requests(&log);
    assert_eq!(log.len(), 2, "one fetch, one approve");
    assert!(
        log[0].starts_with("GET /oauth/device/requests/ABCD-1234 HTTP/1.1"),
        "{}",
        log[0]
    );
    assert!(
        log[1].starts_with("POST /oauth/device/requests/ABCD-1234/approve HTTP/1.1"),
        "{}",
        log[1]
    );
    // The body is checked against the contract's literal JSON
    // `{"request_id": UUID}` — not against this crate's own serialization.
    let body = log[1].split("\r\n\r\n").nth(1).unwrap_or_default();
    assert_eq!(
        body.trim(),
        r#"{"request_id":"11111111-2222-3333-4444-555555555555"}"#
    );

    // The credential is the bound human's key — not the default identity's,
    // and not any agent.
    let kid = bearer_kid(&log[1]);
    assert_eq!(kid, fixture.public_key_of("smoke-human"));
    assert_ne!(kid, fixture.public_key_of("other-human"));
}

#[test]
fn connect_without_yes_and_closed_stdin_fails_without_approving() {
    let (base, log) = serve(|base| vec![device_request_response(base)]);

    let fixture = Fixture::new(&base);
    let output = fixture
        .command(&["auth", "connect", "ABCD-1234", "--server-url", &base])
        .output()
        .unwrap();

    assert!(
        !output.status.success(),
        "must fail without --yes in noninteractive mode"
    );
    let stderr = stderr(&output);
    assert!(stderr.contains("--yes"), "{stderr}");
    assert!(stderr.contains("neither approved nor denied"), "{stderr}");

    // The request was displayed first…
    assert!(
        stdout(&output).contains("Atomic Web"),
        "{}",
        stdout(&output)
    );
    // …but nothing was sent besides the read-only fetch.
    let log = requests(&log);
    assert_eq!(log.len(), 1, "no approve/deny POST: {log:?}");
    assert!(log[0].starts_with("GET "), "{}", log[0]);
}

#[test]
fn connections_json_lists_grants_and_revokes_them() {
    let grant = json!({
        "id": "99999999-8888-7777-6666-555555555555",
        "clientId": "client-abc",
        "clientName": "Atomic Web",
        "identityId": "11111111-1111-1111-1111-111111111111",
        "scope": "storage:read",
        "createdAt": "2026-12-01T09:00:00Z",
        "expiresAt": null
    });
    let (base, log) = serve(|_base| {
        vec![
            Response {
                status: 200,
                body: json!({"success": true, "data": [grant]}).to_string(),
            },
            unit_response(),
        ]
    });

    let fixture = Fixture::new(&base);
    let output = fixture
        .command(&["auth", "connections", "--server-url", &base, "--json"])
        .output()
        .unwrap();
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let stdout = stdout(&output);
    let grants: serde_json::Value = serde_json::from_str(stdout.trim()).unwrap();
    let grants = grants.as_array().expect("array");
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0]["clientName"].as_str().unwrap(), "Atomic Web");
    assert_eq!(
        grants[0]["id"].as_str().unwrap(),
        "99999999-8888-7777-6666-555555555555"
    );
    assert_eq!(
        bearer_kid(&requests(&log)[0]),
        fixture.public_key_of("smoke-human")
    );

    let output = fixture
        .command(&[
            "auth",
            "revoke",
            "99999999-8888-7777-6666-555555555555",
            "--server-url",
            &base,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "stderr: {}", stderr(&output));
    let log = requests(&log);
    assert_eq!(log.len(), 2);
    assert!(
        log[1]
            .starts_with("POST /oauth/grants/99999999-8888-7777-6666-555555555555/revoke HTTP/1.1"),
        "{}",
        log[1]
    );
}

#[test]
fn connect_rejects_a_missing_explicit_identity() {
    let (base, _log) = serve(|base| vec![device_request_response(base)]);
    let fixture = Fixture::new(&base);
    let output = fixture
        .command(&[
            "auth",
            "connect",
            "ABCD-1234",
            "--server-url",
            &base,
            "--identity",
            "ghost",
            "--yes",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let stderr = stderr(&output);
    assert!(stderr.contains("ghost"), "{stderr}");
    // The default identity was NOT substituted for the explicit miss.
    assert!(
        !stdout(&output).contains("Approved"),
        "no approval: {}",
        stdout(&output)
    );
}

#[test]
fn connect_rejects_an_unsafe_server_url() {
    let (base, log) = serve(|_base| vec![]);
    let fixture = Fixture::new(&base);
    let output = fixture
        .command(&[
            "auth",
            "connect",
            "ABCD-1234",
            "--server-url",
            "http://non-loopback.example.test",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("https"), "{}", stderr(&output));
    assert!(requests(&log).is_empty(), "nothing was contacted");
}

#[test]
fn connect_rejects_a_bad_user_code_without_contacting_the_server() {
    let (base, log) = serve(|base| vec![device_request_response(base)]);
    let fixture = Fixture::new(&base);
    let output = fixture
        .command(&[
            "auth",
            "connect",
            "../admin",
            "--server-url",
            &base,
            "--identity",
            "smoke-human",
            "--yes",
        ])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(requests(&log).is_empty(), "no request for a hostile code");
}
