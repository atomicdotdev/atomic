//! Shared resolution for `atomic auth` commands.
//!
//! Every `auth` subcommand needs the same three things: a validated server
//! URL, a **human** identity to authenticate as, and an [`OAuthClient`]
//! carrying that identity's self-signed JWT. This module centralizes the
//! resolution so each subcommand stays focused on its own flow, the same way
//! `commands::client` does for the management commands.
//!
//! Identity resolution is *human-only* (see `atomic_remote::auth::human`):
//! explicit `--identity` first, then the configured server's human identity
//! matching the `--server-url` host, then an interactive prompt — and in
//! noninteractive mode a clear error asking for `--identity`. Never an agent
//! identity, never `ATOMIC_AGENT_IDENTITY`, never a silent default.
//!
//! No repository is required or opened by anything here; the commands work
//! from any directory.

use std::io::{IsTerminal, Write};

use atomic_identity::{Identity, IdentityStore};
use atomic_remote::auth::human::{resolve_human_identity, HumanIdentityResolution};
use atomic_remote::auth::token::get_token;
use atomic_remote::oauth::{base_url_string, validate_server_url, OAuthClient};

use crate::commands::client::remote_err;
use crate::error::{CliError, CliResult};

/// The resolved inputs every `auth` subcommand runs with.
///
/// Deliberately not `Debug`: the client's HTTP layer holds the Bearer JWT in
/// its default headers, and a derived `Debug` would let the token leak into
/// logs.
pub struct AuthTarget {
    /// Client pointed at the validated server URL, authenticated as
    /// `identity`.
    pub client: OAuthClient,
    /// The human identity whose key signed the Bearer JWT.
    pub identity: Identity,
    /// `"explicit"`, `"server_identity"`, or `"prompt"` — how the identity
    /// was chosen, for transparent display.
    pub source: &'static str,
    /// Context for the source: the matched server host, or empty.
    pub source_detail: String,
    /// The normalized server URL (display and token audience).
    pub server_url: String,
}

impl AuthTarget {
    /// One-line description of how the identity was chosen.
    pub fn identity_provenance(&self) -> String {
        match self.source {
            "explicit" => "--identity".to_string(),
            "server_identity" => format!(
                "bound to server profile '{}'",
                self.source_detail.trim_end_matches('.')
            ),
            _ => "selected interactively".to_string(),
        }
    }
}

/// Validate `--server-url` and render the normalized form for display.
///
/// # Errors
///
/// [`CliError::InvalidArgument`] with an actionable message when the URL is
/// not an absolute https (or loopback http) URL without userinfo/query/
/// fragment.
pub fn resolve_server_url(server_url: Option<&str>) -> CliResult<String> {
    let raw = server_url.ok_or_else(|| CliError::InvalidArgument {
        message: "--server-url is required (the URL the application directed you to, \
                      e.g. https://atomic.storage)"
            .to_string(),
    })?;
    let url = validate_server_url(raw).map_err(|e| CliError::InvalidArgument {
        message: e.to_string(),
    })?;
    Ok(base_url_string(&url))
}

/// Resolve the identity, server, and authenticated client for a subcommand.
///
/// Interactive (stdin is a terminal) resolution may prompt when no identity
/// is unambiguous; noninteractive resolution fails with an error asking for
/// `--identity`. See the module docs for the precedence.
///
/// # Errors
///
/// - Invalid `--server-url` (see [`resolve_server_url`]).
/// - The identity store cannot be opened or listed.
/// - `--identity` names a missing or agent identity.
/// - No identity resolves and stdin is not a terminal.
/// - The JWT cannot be minted (missing keypair) or the client cannot be
///   built.
pub async fn resolve_auth_target(
    server_url: Option<&str>,
    identity_override: Option<&str>,
) -> CliResult<AuthTarget> {
    let server_url = resolve_server_url(server_url)?;

    let resolution =
        resolve_human_identity(&server_url, identity_override).map_err(CliError::from)?;

    let (identity, source, source_detail) = match resolution {
        HumanIdentityResolution::Resolved {
            identity,
            source,
            detail,
        } => (*identity, source, detail),
        HumanIdentityResolution::Invalid { reason } => {
            return Err(CliError::InvalidArgument { message: reason });
        }
        HumanIdentityResolution::Unresolved { reason } => {
            let identity = prompt_identity_selection(&reason)?;
            (identity, "prompt", String::new())
        }
    };

    // Mint the direct-human JWT against the exact destination every request
    // will hit, so what is displayed is what authenticates.
    let bearer = get_token(&server_url, &identity)
        .await
        .map_err(CliError::from)?;
    let client = OAuthClient::new(&server_url, &bearer).map_err(remote_err)?;

    Ok(AuthTarget {
        client,
        identity,
        source,
        source_detail,
        server_url,
    })
}

/// Prompt for an identity when none resolved unambiguously.
///
/// Lists the local **user** identities (`is_user()`: neither `Agent` nor
/// `Delegated` identities are ever offered for these commands) and reads a
/// numbered choice. Fails when stdin is not a terminal (nothing to prompt),
/// when no user identity exists, or when the input is not a valid choice.
fn prompt_identity_selection(reason: &str) -> CliResult<Identity> {
    if !std::io::stdin().is_terminal() {
        return Err(CliError::InvalidArgument {
            message: format!(
                "{reason}. Pass --identity <NAME> to select one \
                 non-interactively (see `atomic identity list`)."
            ),
        });
    }

    let store = IdentityStore::open_default_existing()
        .map_err(|e| CliError::Internal(anyhow::anyhow!("Failed to open identity store: {e}")))?;
    let mut humans: Vec<Identity> = store
        .list()
        .map_err(|e| CliError::Internal(anyhow::anyhow!("Failed to list identities: {e}")))?
        .into_iter()
        .filter(|identity| identity.identity_type.is_user())
        .collect();
    humans.sort_by(|a, b| a.name.cmp(&b.name));

    if humans.is_empty() {
        return Err(CliError::InvalidArgument {
            message: format!(
                "{reason}, and this machine holds no human identities. Create one with \
                 `atomic identity new <name> --email <email>` and register it with \
                 `atomic identity register <server-url>`"
            ),
        });
    }

    println!("{reason}.");
    println!("Select the identity to authenticate as:");
    for (index, identity) in humans.iter().enumerate() {
        let email = identity
            .email
            .as_deref()
            .map(|email| format!(" <{email}>"))
            .unwrap_or_default();
        println!("  {:>2}) {}{}", index + 1, identity.name, email);
    }
    print!("Identity [1-{}]: ", humans.len());
    std::io::stdout().flush().ok();

    let mut input = String::new();
    std::io::stdin()
        .read_line(&mut input)
        .map_err(|e| CliError::Internal(anyhow::anyhow!("Failed to read input: {e}")))?;

    let index = parse_menu_choice(input.trim(), humans.len())?;
    humans
        .into_iter()
        .nth(index)
        .ok_or_else(|| CliError::Internal(anyhow::anyhow!("choice lost after validation")))
}

/// Parse a numbered-menu answer into a 0-based index.
///
/// The menu offers `1..=count`; anything else — non-numeric, zero, or past
/// the end — is an error naming `--identity` as the noninteractive way out.
/// Split from the prompt so the boundary cases (0, count, count + 1, junk)
/// are unit-testable without owning stdin.
fn parse_menu_choice(answer: &str, count: usize) -> CliResult<usize> {
    let invalid = || CliError::InvalidArgument {
        message: format!("Invalid choice '{answer}'; pass --identity to select non-interactively."),
    };
    let choice: usize = answer.trim().parse().map_err(|_| invalid())?;
    let index = choice.checked_sub(1).ok_or_else(invalid)?;
    if index >= count {
        return Err(CliError::InvalidArgument {
            message: format!(
                "Choice {choice} is out of range; pass --identity to select \
                 non-interactively."
            ),
        });
    }
    Ok(index)
}

/// Whether the approval prompt can be asked interactively.
pub fn stdin_is_terminal() -> bool {
    std::io::stdin().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_url_required_when_missing() {
        let err = resolve_server_url(None).unwrap_err();
        assert!(err.to_string().contains("--server-url"), "{err}");
    }

    #[test]
    fn server_url_invalid_scheme_is_rejected() {
        let err = resolve_server_url(Some("ftp://atomic.storage")).unwrap_err();
        assert!(err.to_string().contains("unsupported scheme"), "{err}");
    }

    #[test]
    fn server_url_http_requires_loopback() {
        let err = resolve_server_url(Some("http://deploy.example.test")).unwrap_err();
        assert!(err.to_string().contains("https"), "{err}");
        assert!(resolve_server_url(Some("http://127.0.0.1:8912"))
            .unwrap()
            .ends_with(":8912"));
    }

    #[test]
    fn server_url_is_normalized() {
        assert_eq!(
            resolve_server_url(Some(" https://Atomic.Storage/ ")).unwrap(),
            "https://atomic.storage"
        );
        assert_eq!(
            resolve_server_url(Some("https://host.test/atomic/")).unwrap(),
            "https://host.test/atomic"
        );
    }

    #[test]
    fn identity_provenance_renders_per_source() {
        let base = AuthTarget {
            client: OAuthClient::new("https://h.test", "t").unwrap(),
            identity: Identity::new("a", &atomic_identity::KeyPair::generate()),
            source: "explicit",
            source_detail: String::new(),
            server_url: "https://h.test".to_string(),
        };
        assert_eq!(base.identity_provenance(), "--identity");
        let bound = AuthTarget {
            source: "server_identity",
            source_detail: "atomic.storage.".to_string(),
            ..base
        };
        assert_eq!(
            bound.identity_provenance(),
            "bound to server profile 'atomic.storage'"
        );
        let prompted = AuthTarget {
            source: "prompt",
            ..bound
        };
        assert_eq!(prompted.identity_provenance(), "selected interactively");
    }

    #[test]
    fn menu_choice_boundaries_are_errors_not_panics() {
        // In-bounds answers map to 0-based indices.
        assert_eq!(parse_menu_choice("1", 3).unwrap(), 0);
        assert_eq!(parse_menu_choice(" 2 ", 3).unwrap(), 1);
        assert_eq!(parse_menu_choice("3", 3).unwrap(), 2);
        // Zero once underflowed `choice - 1` in debug builds; it must be an
        // error like every other out-of-range answer.
        for bad in ["0", "4", "99", "-1", "abc", "", "1 2"] {
            let err = parse_menu_choice(bad, 3).unwrap_err();
            assert!(err.to_string().contains("--identity"), "{bad}: {err}");
        }
    }

    #[test]
    fn menu_choice_with_a_single_candidate_still_validates() {
        assert_eq!(parse_menu_choice("1", 1).unwrap(), 0);
        assert!(parse_menu_choice("2", 1).is_err());
    }
}
