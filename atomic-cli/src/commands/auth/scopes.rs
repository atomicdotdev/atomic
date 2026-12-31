//! Scope explanations for the approval screen.
//!
//! `atomic auth connect` must show, before any yes/no, what the application
//! **can** do with the requested scopes and — more important for the
//! decision — what it can **never** do, whatever the scopes say. Application
//! tokens are deliberately narrower than the human approving them: they
//! browse and manage within the granter's existing permissions, and can
//! never push source, mutate repositories, delete projects, or administer
//! credentials and grants. This module renders those facts from the scope
//! string the server reported.
//!
//! The text mirrors the agreed application-credential policy: read permits
//! authenticated browsing (and pull/clone where normal authorization
//! allows), manage permits existing non-repository management within the
//! user's permissions, and everything else fails closed for application
//! tokens.

/// The scopes that exist today, in the order they should be displayed.
pub const KNOWN_SCOPES: &[&str] = &["storage:read", "storage:manage"];

/// What a requested scope lets the application do.
pub fn scope_allows(scope: &str) -> Option<&'static str> {
    match scope {
        "storage:read" => Some(
            "read your data through the API — browse projects and workspaces, and \
             pull/clone repositories where your own permissions already allow it",
        ),
        "storage:manage" => Some(
            "create and change workspaces and projects, only within the \
             permissions you already have",
        ),
        _ => None,
    }
}

/// Actions an application can never take, regardless of its scopes.
///
/// Written as short clauses so the approval screen reads as a list.
pub const ALWAYS_FORBIDDEN: &[&str] = &[
    "push source code (all protocol variants of the code endpoint)",
    "insert changes, promote views, or otherwise mutate repository contents",
    "delete projects",
    "manage identities, keys, agents, delegations, or application grants",
    "act as you: application tokens are not agent certificates and never \
     qualify as direct human authentication",
];

/// Render the requested scope string as displayable scope tokens.
///
/// Unknown scopes are passed through verbatim — the server is the authority
/// on what exists; the CLI just refuses to silently drop one it does not
/// recognize, and the caller warns about them.
pub fn scope_tokens(scope: &str) -> Vec<String> {
    scope
        .split_whitespace()
        .map(str::to_string)
        .collect::<Vec<_>>()
}

/// Unknown (unrecognized) scope tokens in the requested set.
pub fn unknown_scopes(scope: &str) -> Vec<String> {
    scope_tokens(scope)
        .into_iter()
        .filter(|token| scope_allows(token).is_none())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_scopes_have_explanations() {
        for scope in KNOWN_SCOPES {
            assert!(scope_allows(scope).is_some(), "{scope} unexplained");
        }
    }

    #[test]
    fn scope_tokens_splits_on_whitespace() {
        assert_eq!(
            scope_tokens("storage:read storage:manage"),
            vec!["storage:read", "storage:manage"]
        );
        assert_eq!(scope_tokens("  storage:read  "), vec!["storage:read"]);
        assert!(scope_tokens("").is_empty());
    }

    #[test]
    fn unknown_scopes_are_surfaced() {
        assert!(unknown_scopes("storage:read").is_empty());
        assert_eq!(
            unknown_scopes("storage:read storage:admin"),
            vec!["storage:admin".to_string()]
        );
        assert_eq!(
            unknown_scopes("openid profile"),
            vec!["openid".to_string(), "profile".to_string()]
        );
    }

    #[test]
    fn forbidden_list_is_nonempty_and_mentions_the_hard_lines() {
        assert!(!ALWAYS_FORBIDDEN.is_empty());
        let joined = ALWAYS_FORBIDDEN.join(" ");
        assert!(joined.contains("push source code"));
        assert!(joined.contains("delete projects"));
        assert!(joined.contains("application grants"));
    }
}
