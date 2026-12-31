//! Shared canned-HTTP-server harness for the OAuth wire tests.
//!
//! Serves scripted responses sequentially over real TCP connections
//! (one connection each, `Connection: close`), recording every raw request
//! so tests can pin exact wire behavior: request line, headers, and body.
//!
//! Each test binary compiles only the subset of this module it uses, so
//! unused helpers here are expected, not dead code.
#![allow(dead_code)]

pub use std::io::{Read, Write};
pub use std::net::{TcpListener, TcpStream};
pub use std::sync::{Arc, Mutex};

pub use atomic_remote::oauth::OAuthClient;
pub use serde_json::json;

/// One scripted HTTP response.
pub struct Response {
    pub status: u16,
    pub body: String,
    /// Extra raw header lines, e.g. `Location: https://other.test`.
    pub headers: Vec<String>,
}

impl Response {
    pub fn ok(body: String) -> Self {
        Self {
            status: 200,
            body,
            headers: Vec::new(),
        }
    }

    pub fn with_status(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            headers: Vec::new(),
        }
    }

    pub fn redirect(location: &str) -> Self {
        Self {
            status: 302,
            body: String::new(),
            headers: vec![format!("Location: {location}")],
        }
    }
}

pub fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        302 => "Found",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Error",
    }
}

/// Read one full HTTP request (headers plus Content-Length body).
pub fn read_request(stream: &mut TcpStream) -> std::io::Result<String> {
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
pub fn serve(script: impl FnOnce(&str) -> Vec<Response>) -> (String, Arc<Mutex<Vec<String>>>) {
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

pub fn client(base: &str) -> OAuthClient {
    OAuthClient::new(base, "test-jwt").expect("client")
}

/// A pending device request served as the server would render it — the
/// `ApiResponse` envelope around the details, with the canonical URL
/// matching `base`.
pub fn device_request_body(base: &str) -> String {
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

pub fn requests(requests: &Arc<Mutex<Vec<String>>>) -> Vec<String> {
    requests.lock().unwrap().clone()
}
