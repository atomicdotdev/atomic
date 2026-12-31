//! URL safety for the OAuth endpoints.
//!
//! These helpers keep the client honest about where it sends a human's
//! credentials: the server URL must be absolute https (or loopback http for
//! development) with no userinfo, query, or fragment; a path prefix must
//! survive joining; path parameters (user codes, grant IDs) are validated
//! before they can steer a request path; and a canonical server URL
//! reported by the server must name the same origin the request went to.

use url::Url;

use crate::error::RemoteError;

/// Longest user code accepted (typical codes are 4–9 characters; the bound
/// only exists so a garbage argument cannot build an absurd URL).
const MAX_USER_CODE_LEN: usize = 128;

// ---------------------------------------------------------------------------
// URL handling
// ---------------------------------------------------------------------------

/// Validate and normalize an explicit server URL.
///
/// The URL must be absolute `https` (or `http` on a loopback host —
/// `localhost`, `127.0.0.0/8`, or `::1` — for development). It must carry no
/// userinfo (identity is chosen with `--identity`, never embedded in the URL
/// where it could silently disagree with it), and no query or fragment.
/// Any path prefix is preserved as-is.
///
/// The returned `Url` has an empty query/fragment and a path without a
/// trailing slash (the root path stays `/`).
///
/// # Errors
///
/// [`RemoteError::other`] with an actionable message when the URL is unusable.
pub fn validate_server_url(raw: &str) -> Result<Url, RemoteError> {
    let url = Url::parse(raw.trim()).map_err(|e| {
        RemoteError::other(format!(
            "invalid --server-url: could not parse '{raw}': {e}"
        ))
    })?;
    check_url_rules(&url, "--server-url")?;
    Ok(url)
}

/// The URL rules shared by the requested `--server-url` and the canonical
/// URL a device authorization reports: absolute `https` (or `http` on a
/// loopback host for development), no userinfo, no query, no fragment.
fn check_url_rules(url: &Url, label: &str) -> Result<(), RemoteError> {
    let invalid = |message: String| RemoteError::other(format!("invalid {label}: {message}"));
    match url.scheme() {
        "https" => {}
        "http" => {
            let host = url.host_str().unwrap_or_default();
            if !is_loopback_host(host) {
                return Err(invalid(format!(
                    "http is only allowed on loopback hosts for development; \
                     '{host}' needs https"
                )));
            }
        }
        other => {
            return Err(invalid(format!(
                "unsupported scheme '{other}' (expected https, or http on a loopback host)"
            )));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(invalid(
            "must not contain user credentials; select the identity with --identity".to_string(),
        ));
    }
    if url.query().is_some() {
        return Err(invalid("must not contain a query string".to_string()));
    }
    if url.fragment().is_some() {
        return Err(invalid("must not contain a fragment".to_string()));
    }
    Ok(())
}

/// Whether a host is loopback (development) — plain HTTP may target it.
///
/// IPv6 hosts arrive bracketed from `Url::host_str` (`[::1]`), so the
/// brackets are stripped before comparing.
fn is_loopback_host(host: &str) -> bool {
    let host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase();
    if host == "localhost" || host == "::1" {
        return true;
    }
    host.parse::<std::net::Ipv4Addr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

/// Render the base URL without a trailing slash for display and token
/// audiences: `https://host/atomic/` → `https://host/atomic`, and the root
/// path renders as the bare origin.
pub fn base_url_string(url: &Url) -> String {
    let mut rendered = url.as_str().to_string();
    while rendered.ends_with('/') {
        rendered.pop();
    }
    rendered
}

/// Whether two URLs share an origin (scheme, host, and effective port with
/// scheme-default ports normalized: `https://h` equals `https://h:443`).
pub fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && match (a.host_str(), b.host_str()) {
            (Some(a_host), Some(b_host)) => a_host.eq_ignore_ascii_case(b_host),
            _ => false,
        }
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Parse the canonical server URL reported in a device authorization and
/// check it against the URL the request actually went to.
///
/// The displayed destination must match the real one: an approval is a
/// security decision made against what the screen says, so a server whose
/// canonical URL points anywhere other than the exact deployment being
/// approved — a different origin, or the same origin with a different
/// path prefix — is refused rather than papered over. The canonical URL is
/// held to the same rules as `--server-url` itself (scheme, no userinfo,
/// query, or fragment).
///
/// # Errors
///
/// [`RemoteError::other`] when the canonical URL is malformed, breaks
/// those rules, or names a different origin or deployment path than
/// `request_base`.
pub fn check_canonical_server_url(request_base: &Url, canonical: &str) -> Result<Url, RemoteError> {
    let parsed = Url::parse(canonical.trim()).map_err(|e| {
        RemoteError::other(format!(
            "server reported an invalid canonical URL '{canonical}': {e}"
        ))
    })?;
    check_url_rules(&parsed, "canonical server URL")?;
    if !same_origin(&parsed, request_base) {
        return Err(RemoteError::other(format!(
            "server reported its canonical URL as '{canonical}', which does not match \
             the origin of '{}'; refusing to approve against a different destination",
            base_url_string(request_base)
        )));
    }
    if deployment_path(&parsed) != deployment_path(request_base) {
        return Err(RemoteError::other(format!(
            "server reported its canonical URL as '{canonical}', which does not match \
             the deployment path of '{}'; refusing to approve against a different \
             destination",
            base_url_string(request_base)
        )));
    }
    Ok(parsed)
}

/// The deployment path of a URL: its path with trailing slashes ignored, so
/// `/`, an empty path, and `/atomic` vs `/atomic/` all compare equal.
fn deployment_path(url: &Url) -> &str {
    url.path().trim_end_matches('/')
}

/// Validate a user code for use as a single URL path segment.
///
/// User codes are correlation codes generated by the server — typically
/// uppercase letters, digits, and a dash. Only those characters are safe to
/// place in a path without escaping, so anything outside
/// `[A-Za-z0-9-]` (or an empty/oversized value) is rejected here rather than
/// percent-encoded, keeping the request path exactly what the user typed.
///
/// # Errors
///
/// [`RemoteError::other`] describing why the code cannot be used.
pub fn validate_user_code(code: &str) -> Result<String, RemoteError> {
    let code = code.trim();
    if code.is_empty() {
        return Err(RemoteError::other(
            "user code is required (the code the application showed you)".to_string(),
        ));
    }
    if code.len() > MAX_USER_CODE_LEN {
        return Err(RemoteError::other(format!(
            "user code is too long ({} characters; expected at most {MAX_USER_CODE_LEN})",
            code.len()
        )));
    }
    if let Some(bad) = code
        .chars()
        .find(|c| !c.is_ascii_alphanumeric() && *c != '-')
    {
        return Err(RemoteError::other(format!(
            "user code contains an invalid character {bad:?} (allowed: letters, digits, '-')"
        )));
    }
    Ok(code.to_string())
}

/// Validate a grant ID by parsing it as a UUID, returning the canonical
/// (lowercase, hyphenated) rendering for use in a URL path.
///
/// # Errors
///
/// [`RemoteError::other`] when the ID is not a UUID.
pub fn validate_grant_id(id: &str) -> Result<String, RemoteError> {
    id.trim()
        .parse::<uuid::Uuid>()
        .map(|uuid| uuid.to_string())
        .map_err(|_| {
            RemoteError::other(format!(
                "grant ID '{id}' is not a UUID (see `atomic auth connections`)"
            ))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    // -- URL validation --

    #[test]
    fn server_url_accepts_https_and_normalizes_case() {
        let url = validate_server_url("HTTPS://Atomic.Storage/Atomic/").unwrap();
        assert_eq!(url.scheme(), "https");
        assert_eq!(url.host_str(), Some("atomic.storage"));
        assert_eq!(base_url_string(&url), "https://atomic.storage/Atomic");
    }

    #[test]
    fn server_url_accepts_loopback_http_only() {
        for host in ["localhost", "127.0.0.1", "127.0.0.8"] {
            assert!(
                validate_server_url(&format!("http://{host}:8080")).is_ok(),
                "{host}"
            );
        }
        assert!(validate_server_url("http://[::1]:9000").is_ok());
        assert!(validate_server_url("http://example.test").is_err());
        assert!(validate_server_url("http://192.168.0.1").is_err());
    }

    #[test]
    fn server_url_rejects_bad_input() {
        assert!(validate_server_url("not a url").is_err());
        assert!(validate_server_url("ftp://atomic.storage").is_err());
        assert!(validate_server_url("https://alice@atomic.storage").is_err());
        assert!(validate_server_url("https://:secret@atomic.storage").is_err());
        assert!(validate_server_url("https://atomic.storage?x=1").is_err());
        assert!(validate_server_url("https://atomic.storage#frag").is_err());
    }

    // -- origin comparison --

    #[test]
    fn same_origin_normalizes_default_ports() {
        let a = Url::parse("https://h.test").unwrap();
        let b = Url::parse("https://h.test:443").unwrap();
        assert!(same_origin(&a, &b));
        assert!(!same_origin(
            &a,
            &Url::parse("https://h.test:8443").unwrap()
        ));
        assert!(!same_origin(&a, &Url::parse("http://h.test").unwrap()));
        assert!(!same_origin(&a, &Url::parse("https://other.test").unwrap()));
        assert!(same_origin(&a, &Url::parse("https://H.TEST").unwrap()));
    }

    #[test]
    fn canonical_server_url_must_match_origin_and_deployment_path() {
        let base = Url::parse("https://atomic.storage").unwrap();
        assert!(check_canonical_server_url(&base, "https://atomic.storage").is_ok());
        assert!(check_canonical_server_url(&base, "https://atomic.storage:443/").is_ok());
        assert!(check_canonical_server_url(&base, "https://other.test").is_err());
        assert!(check_canonical_server_url(&base, "http://atomic.storage").is_err());
        assert!(check_canonical_server_url(&base, "not-a-url").is_err());
        let err = check_canonical_server_url(&base, "https://evil.test").unwrap_err();
        assert!(err.to_string().contains("evil.test"), "{err}");

        // Same origin, different deployment path: a different deployment.
        let err = check_canonical_server_url(&base, "https://atomic.storage/atomic").unwrap_err();
        assert!(err.to_string().contains("deployment path"), "{err}");
        let prefixed = Url::parse("https://host.test/atomic").unwrap();
        assert!(check_canonical_server_url(&prefixed, "https://host.test/atomic/").is_ok());
        assert!(check_canonical_server_url(&prefixed, "https://host.test").is_err());
        assert!(check_canonical_server_url(&prefixed, "https://host.test/other").is_err());
    }

    #[test]
    fn canonical_server_url_honors_the_same_rules_as_the_request() {
        let base = Url::parse("https://atomic.storage").unwrap();
        for bad in [
            "https://alice@atomic.storage",
            "https://:secret@atomic.storage",
            "https://atomic.storage?next=1",
            "https://atomic.storage#frag",
            "ftp://atomic.storage",
        ] {
            let err = check_canonical_server_url(&base, bad).unwrap_err();
            assert!(
                err.to_string().contains("canonical server URL"),
                "{bad}: {err}"
            );
        }
        // Loopback http stays acceptable for development.
        let loopback = Url::parse("http://127.0.0.1:8912").unwrap();
        assert!(check_canonical_server_url(&loopback, "http://127.0.0.1:8912").is_ok());
    }

    // -- path parameter validation --

    #[test]
    fn user_code_validation() {
        assert!(validate_user_code("ABCD-1234").is_ok());
        assert!(validate_user_code("abcd1234").is_ok());
        assert_eq!(validate_user_code("  ABCD  ").unwrap(), "ABCD");
        assert!(validate_user_code("").is_err());
        assert!(validate_user_code("   ").is_err());
        assert!(validate_user_code("AB/CD").is_err());
        assert!(validate_user_code("AB?CD").is_err());
        assert!(validate_user_code("AB CD").is_err());
        assert!(validate_user_code("AB%2F..").is_err());
        assert!(validate_user_code("../admin").is_err());
        assert!(validate_user_code(&"A".repeat(129)).is_err());
    }

    #[test]
    fn grant_id_validation() {
        // Any parseable UUID form canonicalizes to the hyphenated lowercase
        // rendering, which is what reaches the URL path.
        assert_eq!(
            validate_grant_id("  11111111-2222-3333-4444-555555555555  ").unwrap(),
            "11111111-2222-3333-4444-555555555555"
        );
        assert!(validate_grant_id("1111111122223333444455555555 55555")
            .unwrap_err()
            .to_string()
            .contains("not a UUID"));
        assert!(validate_grant_id("").is_err());
        assert!(validate_grant_id("../grants").is_err());
        // Something hostilish that happens to parse still cannot steer the
        // path: it canonicalizes to a plain UUID.
        assert_eq!(
            validate_grant_id("urn:uuid:11111111-2222-3333-4444-555555555555").unwrap(),
            "11111111-2222-3333-4444-555555555555"
        );
    }
}
