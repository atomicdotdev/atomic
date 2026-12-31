//! Human-identity resolution for direct-human endpoints.
//!
//! The OAuth device-approval and grant commands (`atomic auth …`) bind their
//! decisions to a **direct human**: the server accepts only a human
//! identity-signed Bearer JWT for them, never an agent's delegated one. This
//! module resolves which local identity that is.
//!
//! Resolution deliberately differs from the repository transport
//! ([`crate::auth`]): automation shortcuts do not apply to a decision a
//! person must own.
//!
//! - `--identity` is honored first; a name that is missing locally or is an
//!   agent identity is an error, never silently replaced.
//! - Otherwise the **human** `identity` of the configured server profile
//!   matching the URL's host is used — the same longest-suffix,
//!   active-wins match as the transport — but its `agent_identity` is never
//!   preferred, and `ATOMIC_AGENT_IDENTITY` is never consulted.
//! - There is **no fallback to the default identity**: a silent unrelated
//!   default would approve as someone the user did not choose.
//! - When nothing resolves unambiguously, the caller prompts interactively
//!   or (noninteractive) fails asking for `--identity`.

use atomic_identity::{Identity, IdentityStore};
use url::Url;

use super::{configured_server_identity_bindings, load_identity_lenient, AuthResult};

#[cfg(test)]
mod tests;

/// Outcome of resolving the human identity for a direct-human command.
#[derive(Debug)]
pub enum HumanIdentityResolution {
    /// A local user identity (`IdentityType::User`) to authenticate as —
    /// never an `Agent` or `Delegated` one, which these endpoints reject.
    Resolved {
        /// The identity whose key will sign the request. Boxed to keep the
        /// other variants (which carry only a message) small — the enum is
        /// returned once per command, never stored.
        identity: Box<Identity>,
        /// `"explicit"` or `"server_identity"` — how it was selected.
        source: &'static str,
        /// Extra context for the source (the matched server host).
        detail: String,
    },
    /// No unambiguous human identity. Interactive callers may prompt;
    /// noninteractive callers must fail, asking for `--identity`.
    Unresolved {
        /// Human-readable reason, shown by the caller.
        reason: String,
    },
    /// The explicit `--identity` value names something unusable; always an
    /// error, never a prompt (the user's own input must be pointed at).
    Invalid {
        /// Human-readable reason, shown by the caller.
        reason: String,
    },
}

impl HumanIdentityResolution {
    /// The resolved identity, if resolution succeeded.
    pub fn identity(&self) -> Option<&Identity> {
        match self {
            Self::Resolved { identity, .. } => Some(identity),
            _ => None,
        }
    }
}

/// Resolve the human identity for a server URL, with an explicit override.
///
/// Reads the local identity store and the global config's server profiles;
/// `ATOMIC_AGENT_IDENTITY` is never consulted. See the module docs for the
/// precedence, and [`select_human_identity`] for the testable core.
///
/// # Errors
///
/// Returns [`crate::auth::AuthError::Internal`] only when the identity store
/// cannot be opened; everything else is a structured resolution outcome.
pub fn resolve_human_identity(
    server_url: &str,
    explicit: Option<&str>,
) -> AuthResult<HumanIdentityResolution> {
    let store = match IdentityStore::open_default_existing() {
        Ok(store) => store,
        Err(e) => {
            return Ok(HumanIdentityResolution::Unresolved {
                reason: format!(
                    "no local identity store is available ({e}); create one with \
                     `atomic identity new <name> --email <email>`"
                ),
            });
        }
    };
    Ok(select_human_identity(
        server_url,
        explicit,
        &configured_server_identity_bindings(),
        |name| load_identity_lenient(&store, name),
    ))
}

/// Pure resolution core, split from [`resolve_human_identity`] so the
/// precedence is unit-testable without a store or config on disk.
///
/// `load` resolves an identity by name (leniently, case-insensitively), as
/// [`load_identity_lenient`] does against a real store.
fn select_human_identity(
    server_url: &str,
    explicit: Option<&str>,
    servers: &[super::ServerBinding],
    load: impl Fn(&str) -> Option<Identity>,
) -> HumanIdentityResolution {
    if let Some(raw) = explicit {
        let name = raw.trim();
        if name.is_empty() {
            return HumanIdentityResolution::Invalid {
                reason: "--identity was given without a name.".to_string(),
            };
        }
        return match load(name) {
            Some(identity) if identity.identity_type.is_user() => {
                HumanIdentityResolution::Resolved {
                    identity: Box::new(identity),
                    source: "explicit",
                    detail: String::new(),
                }
            }
            Some(_) => HumanIdentityResolution::Invalid {
                reason: format!(
                    "--identity '{name}' is an agent identity; approval binds to the human \
                     it acts for. Choose a user identity (see `atomic identity list`)."
                ),
            },
            None => HumanIdentityResolution::Invalid {
                reason: format!(
                    "--identity '{name}' does not match any identity on this machine \
                     (see `atomic identity list`)."
                ),
            },
        };
    }

    let host = Url::parse(server_url)
        .ok()
        .and_then(|url| url.host_str().map(String::from));
    let Some(host) = host else {
        return HumanIdentityResolution::Unresolved {
            reason: "could not parse the server URL to match a configured server".to_string(),
        };
    };

    match server_for_human(&host, servers) {
        ServerForHuman::Binding(binding) => {
            // The binding's *human* identity — never its agent_identity, which
            // day-to-day pushes prefer but approvals must not.
            match load(&binding.identity) {
                Some(identity) if identity.identity_type.is_user() => {
                    HumanIdentityResolution::Resolved {
                        identity: Box::new(identity),
                        source: "server_identity",
                        detail: binding.host.clone(),
                    }
                }
                Some(_) => HumanIdentityResolution::Unresolved {
                    reason: format!(
                        "server profile for '{}' binds agent identity '{}'; \
                         pass --identity to choose the human approving this request",
                        binding.host, binding.identity
                    ),
                },
                None => HumanIdentityResolution::Unresolved {
                    reason: format!(
                        "identity '{}' is bound to server '{}' but not present on this \
                         machine; pass --identity or register it \
                         (`atomic identity register <server-url>`)",
                        binding.identity, binding.host
                    ),
                },
            }
        }
        ServerForHuman::Ambiguous(identities) => HumanIdentityResolution::Unresolved {
            reason: format!(
                "several server profiles match '{}' with different identities \
                 ({}); pass --identity to choose the human approving this request",
                host,
                identities.join(", ")
            ),
        },
        ServerForHuman::NoMatch => HumanIdentityResolution::Unresolved {
            reason: format!(
                "no configured server matches '{}'; pass --identity, or register the server \
                 (`atomic identity register <server-url>`)",
                host
            ),
        },
    }
}

/// Which configured server the human path takes its identity from.
enum ServerForHuman<'a> {
    /// The binding to use.
    Binding(&'a super::ServerBinding),
    /// Equally-ranked profiles disagree on the human identity and none is
    /// active to decide; carries the distinct identity names.
    Ambiguous(Vec<String>),
    /// No profile matches the host.
    NoMatch,
}

/// Resolve the server binding for the human path.
///
/// Same precedence as the transport's `matching_server` — longest
/// dot-boundary suffix of the host wins, and among equally specific
/// matches the active profile wins — but with one guard the transport does
/// not need: when equally-ranked candidates name **different** human
/// identities and no active profile is among them, there is no defensible
/// pick, so the match is reported ambiguous and the caller asks for
/// `--identity` instead of silently approving as one of them. Candidates
/// that agree on the identity (however many profiles) are unambiguous.
fn server_for_human<'a>(host: &str, servers: &'a [super::ServerBinding]) -> ServerForHuman<'a> {
    let mut ranked: Vec<&super::ServerBinding> = servers
        .iter()
        .filter(|binding| super::host_is_under(host, &binding.host))
        .collect();
    let Some(best) = ranked
        .iter()
        .map(|binding| (binding.host.len(), binding.active))
        .max()
    else {
        return ServerForHuman::NoMatch;
    };
    ranked.retain(|binding| (binding.host.len(), binding.active) == best);

    let first = ranked[0];
    if ranked
        .iter()
        .all(|binding| binding.identity == first.identity)
    {
        // They agree on the human; report the active profile when present
        // so its host names the provenance.
        let chosen = ranked
            .iter()
            .find(|binding| binding.active)
            .copied()
            .unwrap_or(first);
        return ServerForHuman::Binding(chosen);
    }
    match ranked.iter().find(|binding| binding.active) {
        Some(active) => ServerForHuman::Binding(active),
        None => {
            let mut identities: Vec<String> = ranked
                .iter()
                .map(|binding| binding.identity.clone())
                .collect();
            identities.sort();
            identities.dedup();
            ServerForHuman::Ambiguous(identities)
        }
    }
}
