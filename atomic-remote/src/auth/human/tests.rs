//! Unit tests for the human-identity resolution precedence.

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

/// An `Agent`-type identity — `is_delegated()` is false for it, so it is
/// the case the earlier `!is_delegated()` guard wrongly let through.
fn software_agent(name: &str) -> Identity {
    let mut identity = human(name);
    identity.identity_type = atomic_identity::IdentityType::Agent;
    identity
}

/// A `Delegated`-type identity.
fn delegated_agent(name: &str) -> Identity {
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
fn explicit_agent_type_identity_is_invalid() {
    // `Agent` is not `Delegated` — the case `!is_delegated()` let through.
    let identities = vec![software_agent("alice-claude")];
    let resolution = select_human_identity(URL, Some("alice-claude"), &[], loader(&identities));
    match resolution {
        HumanIdentityResolution::Invalid { reason } => {
            assert!(reason.contains("agent identity"), "{reason}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[test]
fn explicit_delegated_identity_is_invalid() {
    let identities = vec![delegated_agent("alice-bot")];
    let resolution = select_human_identity(URL, Some("alice-bot"), &[], loader(&identities));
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
        software_agent("alice-claude"),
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
fn server_binding_agent_type_identity_is_unresolved() {
    // A profile whose *human* slot names an agent identity is a broken
    // binding: never approved through, and Agent-type (not just
    // Delegated) is refused too.
    for name in ["bound-agent", "bound-delegated"] {
        let servers = vec![binding("atomic.storage", name, None, true)];
        let identities = vec![
            software_agent("bound-agent"),
            delegated_agent("bound-delegated"),
        ];
        let resolution = select_human_identity(URL, None, &servers, loader(&identities));
        match resolution {
            HumanIdentityResolution::Unresolved { reason } => {
                assert!(reason.contains(name), "{reason}");
                assert!(reason.contains("--identity"), "{reason}");
            }
            other => panic!("expected Unresolved for {name}, got {other:?}"),
        }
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
fn equally_ranked_inactive_profiles_with_distinct_identities_are_ambiguous() {
    // Two inactive profiles match equally well and name different
    // humans: no defensible pick, so resolution must ask for --identity
    // instead of choosing one arbitrarily.
    let servers = vec![
        binding("atomic.storage", "alice", None, false),
        binding("atomic.storage", "bob", None, false),
    ];
    let identities = vec![human("alice"), human("bob")];
    let resolution = select_human_identity(URL, None, &servers, loader(&identities));
    match resolution {
        HumanIdentityResolution::Unresolved { reason } => {
            assert!(reason.contains("different identities"), "{reason}");
            assert!(reason.contains("alice"), "{reason}");
            assert!(reason.contains("bob"), "{reason}");
            assert!(reason.contains("--identity"), "{reason}");
        }
        other => panic!("expected Unresolved, got {other:?}"),
    }
}

#[test]
fn equally_ranked_profiles_agreeing_on_the_identity_resolve() {
    let servers = vec![
        binding("atomic.storage", "alice", None, false),
        binding("atomic.storage", "alice", Some("alice-claude"), false),
    ];
    let identities = vec![human("alice")];
    let resolution = select_human_identity(URL, None, &servers, loader(&identities));
    assert_eq!(
        resolution.identity().map(|id| id.name.as_str()),
        Some("alice")
    );
}

#[test]
fn an_active_shorter_profile_does_not_shadow_a_specific_ambiguous_pair() {
    // Longest suffix still outranks active: two equally specific
    // inactive profiles remain ambiguous even though a shorter active
    // profile matches the same host.
    let servers = vec![
        binding("atomic.storage", "prod-human", None, true),
        binding("staging.atomic.storage", "staging-alice", None, false),
        binding("staging.atomic.storage", "staging-bob", None, false),
    ];
    let identities = vec![
        human("prod-human"),
        human("staging-alice"),
        human("staging-bob"),
    ];
    let resolution = select_human_identity(
        "https://x.staging.atomic.storage",
        None,
        &servers,
        loader(&identities),
    );
    match resolution {
        HumanIdentityResolution::Unresolved { reason } => {
            assert!(reason.contains("staging-alice"), "{reason}");
            assert!(reason.contains("staging-bob"), "{reason}");
            assert!(!reason.contains("prod-human"), "{reason}");
        }
        other => panic!("expected Unresolved, got {other:?}"),
    }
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
