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

use super::{
    configured_server_identity_bindings, load_identity_lenient, matching_server, AuthResult,
};

/// Outcome of resolving the human identity for a direct-human command.
#[derive(Debug)]
pub enum HumanIdentityResolution {
    /// A local human (non-delegated) identity to authenticate as.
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
            Some(identity) if !identity.identity_type.is_delegated() => {
                HumanIdentityResolution::Resolved {
                    identity: Box::new(identity),
                    source: "explicit",
                    detail: String::new(),
                }
            }
            Some(_) => HumanIdentityResolution::Invalid {
                reason: format!(
                    "--identity '{name}' is an agent identity; approval binds to the human \
                     it acts for. Choose a human identity (see `atomic identity list`)."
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

    if let Some(binding) = matching_server(&host, servers) {
        // The binding's *human* identity — never its agent_identity, which
        // day-to-day pushes prefer but approvals must not.
        return match load(&binding.identity) {
            Some(identity) if !identity.identity_type.is_delegated() => {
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
        };
    }

    HumanIdentityResolution::Unresolved {
        reason: format!(
            "no configured server matches '{}'; pass --identity, or register the server \
             (`atomic identity register <server-url>`)",
            host
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::super::ServerBinding;
    use super::*;

    fn binding(host: &str, identity: &str, agent: Option<&str>, active: bool) -> ServerBinding {
        ServerBinding {
            host: host.to_string(),
            identity: identity.to_string(),
            agent_identity: agent.map(String::from),
            active,
        }
    }

    fn human(name: &str) -> Identity {
        let mut identity = Identity::new(name, &atomic_identity::KeyPair::generate());
        identity.email = Some(format!("{name}@example.test"));
        identity
    }

    fn agent(name: &str) -> Identity {
        let mut identity = human(name);
        identity.identity_type = atomic_identity::IdentityType::Delegated;
        identity
    }

    /// `load` that knows the identities a test hands it, by name.
    fn loader(identities: &[Identity]) -> impl Fn(&str) -> Option<Identity> + '_ {
        move |name| {
            identities
                .iter()
                .find(|identity| identity.name == name)
                .cloned()
        }
    }

    const URL: &str = "https://atomic.storage";

    #[test]
    fn explicit_identity_wins_and_is_validated() {
        let servers = vec![binding("atomic.storage", "alice", None, true)];
        let identities = vec![human("alice"), human("bob")];
        let resolution = select_human_identity(URL, Some("alice"), &servers, loader(&identities));
        match resolution {
            HumanIdentityResolution::Resolved {
                identity, source, ..
            } => {
                assert_eq!(identity.name, "alice");
                assert_eq!(source, "explicit");
            }
            other => panic!("expected Resolved, got {other:?}"),
        }
    }

    #[test]
    fn explicit_missing_identity_is_invalid_not_prompted() {
        let resolution = select_human_identity(URL, Some("ghost"), &[], loader(&[]));
        match resolution {
            HumanIdentityResolution::Invalid { reason } => {
                assert!(reason.contains("ghost"), "{reason}");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn explicit_agent_identity_is_invalid() {
        let identities = vec![agent("alice-claude")];
        let resolution = select_human_identity(URL, Some("alice-claude"), &[], loader(&identities));
        match resolution {
            HumanIdentityResolution::Invalid { reason } => {
                assert!(reason.contains("agent identity"), "{reason}");
            }
            other => panic!("expected Invalid, got {other:?}"),
        }
    }

    #[test]
    fn explicit_empty_identity_is_invalid() {
        let resolution = select_human_identity(URL, Some("   "), &[], loader(&[]));
        assert!(matches!(
            resolution,
            HumanIdentityResolution::Invalid { .. }
        ));
    }

    #[test]
    fn server_binding_human_identity_is_selected_and_agent_is_not() {
        let servers = vec![binding(
            "atomic.storage",
            "alice",
            Some("alice-claude"),
            true,
        )];
        let identities = vec![
            human("alice"),
            agent("alice-claude"),
            human("default-human"),
        ];
        let resolution = select_human_identity(URL, None, &servers, loader(&identities));
        match resolution {
            HumanIdentityResolution::Resolved {
                identity,
                source,
                detail,
            } => {
                assert_eq!(identity.name, "alice");
                assert_eq!(source, "server_identity");
                assert_eq!(detail, "atomic.storage");
            }
            other => panic!("expected Resolved, got {other:?}"),
        }
    }

    #[test]
    fn subdomain_of_bound_server_resolves_the_same_human() {
        let servers = vec![binding("atomic.storage", "alice", None, true)];
        let identities = vec![human("alice")];
        let resolution = select_human_identity(
            "https://acme.atomic.storage",
            None,
            &servers,
            loader(&identities),
        );
        assert_eq!(
            resolution.identity().map(|id| id.name.as_str()),
            Some("alice")
        );
    }

    #[test]
    fn no_matching_server_leaves_it_unresolved() {
        let servers = vec![binding("staging.atomic.storage", "alice", None, true)];
        let identities = vec![human("alice")];
        let resolution = select_human_identity(URL, None, &servers, loader(&identities));
        match resolution {
            HumanIdentityResolution::Unresolved { reason } => {
                assert!(reason.contains("no configured server matches"), "{reason}");
                assert!(reason.contains("--identity"), "{reason}");
            }
            other => panic!("expected Unresolved, got {other:?}"),
        }
    }

    #[test]
    fn bound_identity_missing_locally_is_unresolved() {
        let servers = vec![binding("atomic.storage", "alice", None, true)];
        let resolution = select_human_identity(URL, None, &servers, loader(&[]));
        match resolution {
            HumanIdentityResolution::Unresolved { reason } => {
                assert!(reason.contains("'alice'"), "{reason}");
                assert!(reason.contains("--identity"), "{reason}");
            }
            other => panic!("expected Unresolved, got {other:?}"),
        }
    }

    #[test]
    fn longest_suffix_wins_over_active_profile() {
        // A more specific server beats the active broader one, exactly as the
        // transport's server-match precedence does.
        let servers = vec![
            binding("atomic.storage", "prod-human", None, true),
            binding("staging.atomic.storage", "staging-human", None, false),
        ];
        let identities = vec![human("prod-human"), human("staging-human")];
        let resolution = select_human_identity(
            "https://x.staging.atomic.storage",
            None,
            &servers,
            loader(&identities),
        );
        assert_eq!(
            resolution.identity().map(|id| id.name.as_str()),
            Some("staging-human")
        );
    }

    #[test]
    fn equal_length_match_prefers_active_profile() {
        let servers = vec![
            binding("atomic.storage", "named-human", None, true),
            binding("atomic.storage", "legacy-human", None, false),
        ];
        let identities = vec![human("named-human"), human("legacy-human")];
        let resolution = select_human_identity(URL, None, &servers, loader(&identities));
        assert_eq!(
            resolution.identity().map(|id| id.name.as_str()),
            Some("named-human")
        );
    }

    #[test]
    fn no_default_fallback_when_no_server_matches() {
        // The store's default exists and is human — it must NOT be selected
        // silently for an unmatched server.
        let identities = vec![human("default-human")];
        let resolution = select_human_identity(URL, None, &[], loader(&identities));
        assert!(matches!(
            resolution,
            HumanIdentityResolution::Unresolved { .. }
        ));
    }
}
