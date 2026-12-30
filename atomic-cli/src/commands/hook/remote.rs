//! Shared remote resolution for the `atomic hook` commands.
//!
//! Every hook subcommand targets "the project this repository is bound to":
//! the `--remote` flag (a named remote such as `origin`, or a raw URL —
//! exactly like `atomic push`/`pull`) resolves to the remote URL
//! `atomic project init`/`clone` wrote, which carries both the server and
//! the `workspace`/`project` slugs:
//!
//! ```text
//! https://acme.localhost:8080/workspaces/platform/projects/engine/code
//! └──────────── base URL ───────────┘└ workspace ┘└ project ┘
//! ```
//!
//! (The shape `atomic project init`/`clone` write today; a repository
//! bound to an older URL shape is told to re-bind.)
//!
//! Identity resolution matches the other management commands: the server
//! profile whose host matches the remote (the binding `atomic identity
//! register` writes), else the global default identity — never an agent
//! identity, because registering a webhook receiver is a management
//! decision the human owns. The bearer token is a short-lived self-signed
//! EdDSA JWT minted against the server apex, exactly like `workspace`/`
//! project` commands mint against the configured server.

use atomic_config::GlobalConfig;
use atomic_identity::{Identity, IdentityStore};
use atomic_remote::StorageClient;

use crate::commands::find_repository_root;
use crate::error::{CliError, CliResult};

use atomic_repository::Repository;

/// Default remote name when none is specified and the repository has no
/// default remote configured (same as `atomic push`).
pub const DEFAULT_REMOTE: &str = "origin";

/// The resolved target of a hook command: a management client plus the
/// workspace/project the repository is bound to.
pub struct HookTarget {
    pub client: StorageClient,
    pub workspace_slug: String,
    pub project_slug: String,
}

/// Where a parsed remote URL points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedRemoteUrl {
    /// The org-scoped base URL (scheme + host + optional port), e.g.
    /// `https://acme.localhost:8080`.
    pub base_url: String,
    /// The org slug from the leading subdomain label, when present.
    pub org_slug: Option<String>,
    pub workspace_slug: String,
    pub project_slug: String,
}

/// Parse a remote URL into the base URL, the optional org subdomain label,
/// and the workspace/project slugs.
///
/// Recognized shape (an optional trailing `/code` and any deeper path are
/// ignored): `…/workspaces/{ws}/projects/{p}[/…]`.
pub fn parse_remote_url(remote_url: &str) -> CliResult<ParsedRemoteUrl> {
    let parsed = url::Url::parse(remote_url).map_err(|e| CliError::InvalidArgument {
        message: format!("Invalid remote URL '{remote_url}': {e}"),
    })?;

    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https") {
        return Err(CliError::InvalidArgument {
            message: format!("Remote URL '{remote_url}' must use http or https"),
        });
    }
    let host_str = parsed.host_str().ok_or_else(|| CliError::InvalidArgument {
        message: format!("Remote URL '{remote_url}' has no host"),
    })?;
    let port = parsed.port();
    let base_url = match port {
        Some(port) => format!("{scheme}://{host_str}:{port}"),
        None => format!("{scheme}://{host_str}"),
    };
    // The org slug is the leading subdomain label of a dotted domain — IPv4
    // and IPv6 literals have no subdomain.
    let org_slug = match parsed.host() {
        Some(url::Host::Domain(domain)) => domain
            .find('.')
            .filter(|&dot| dot > 0)
            .map(|dot| domain[..dot].to_string()),
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => None,
        None => {
            return Err(CliError::InvalidArgument {
                message: format!("Remote URL '{remote_url}' has no host"),
            });
        }
    };

    let segments: Vec<&str> = parsed.path().split('/').filter(|s| !s.is_empty()).collect();

    let bad = || CliError::InvalidArgument {
        message: format!(
            "Remote URL '{remote_url}' does not address a hosted project \
             (expected '…/workspaces/<ws>/projects/<project>/…').\n  \
             Re-bind this repository with `atomic project init <name>` or \
             `atomic remote set {DEFAULT_REMOTE} <url>`."
        ),
    };

    // Current shape: /workspaces/{ws}/projects/{p}/…
    if let Some(pos) = segments.iter().position(|s| *s == "workspaces") {
        if let (Some(ws), Some(pj)) = (segments.get(pos + 1), segments.get(pos + 3)) {
            if segments.get(pos + 2) == Some(&"projects") {
                return Ok(ParsedRemoteUrl {
                    base_url,
                    org_slug,
                    workspace_slug: (*ws).to_string(),
                    project_slug: (*pj).to_string(),
                });
            }
        }
    }

    Err(bad())
}

/// Collect configured server URLs from `~/.atomic/config.toml` (best-effort)
/// so apex resolution can recognize exact-match single-tenant hosts and
/// multi-label server domains.
fn configured_server_urls() -> Vec<String> {
    let Ok(config) = GlobalConfig::load() else {
        return Vec::new();
    };
    let mut urls = Vec::new();
    if let Some(url) = config.server.url {
        urls.push(url);
    }
    for server in config.servers.values() {
        if let Some(url) = &server.url {
            urls.push(url.clone());
        }
    }
    urls
}

/// Derive the server apex URL for JWT audience minting.
///
/// Identity tokens are keyed to the apex (where the identity registered), not
/// the tenant subdomain:
/// - IPv4/IPv6 literals and bare hosts (e.g. `localhost`) have no subdomain to
///   strip and are returned unchanged.
/// - If a configured server profile's host matches the remote host exactly
///   (e.g. a single-tenant deployment on a dotted domain like
///   `https://atomic.example.com`) or as a dot-boundary suffix (longest match
///   wins), that server host is used as the apex.
/// - Otherwise, the leading subdomain label is stripped.
fn apex_url(base_url: &str) -> CliResult<String> {
    let configured = configured_server_urls();
    let refs: Vec<&str> = configured.iter().map(String::as_str).collect();
    apex_url_with_servers(base_url, &refs)
}

fn apex_url_with_servers(base_url: &str, configured_servers: &[&str]) -> CliResult<String> {
    let parsed = url::Url::parse(base_url).map_err(|e| {
        CliError::Internal(anyhow::anyhow!(
            "Could not re-parse base URL '{base_url}': {e}"
        ))
    })?;
    let host_str = parsed
        .host_str()
        .ok_or_else(|| CliError::Internal(anyhow::anyhow!("Base URL '{base_url}' has no host")))?;

    let format_url = |h: &str| match parsed.port() {
        Some(port) => format!("{}://{h}:{port}", parsed.scheme()),
        None => format!("{}://{h}", parsed.scheme()),
    };

    let domain = match parsed.host() {
        Some(url::Host::Ipv4(_) | url::Host::Ipv6(_)) => return Ok(format_url(host_str)),
        Some(url::Host::Domain(d)) => d,
        None => {
            return Err(CliError::Internal(anyhow::anyhow!(
                "Base URL '{base_url}' has no host"
            )));
        }
    };

    let remote_lower = domain.to_ascii_lowercase();
    let matched_server_host = configured_servers
        .iter()
        .filter_map(|raw| url::Url::parse(raw).ok())
        .filter_map(|u| match u.host() {
            Some(url::Host::Domain(h)) => Some(h.to_string()),
            _ => None,
        })
        .filter(|server_host| {
            let server_lower = server_host.to_ascii_lowercase();
            remote_lower == server_lower || remote_lower.ends_with(&format!(".{server_lower}"))
        })
        .max_by_key(|h| h.len());

    if let Some(server_host) = matched_server_host {
        return Ok(format_url(&server_host));
    }

    let apex_host = match domain.find('.') {
        Some(dot) => &domain[dot + 1..],
        None => domain,
    };
    Ok(format_url(apex_host))
}

/// Resolve the `--remote` flag (name or URL) to the remote URL, mirroring
/// `atomic push`/`pull`: an explicit name looks up the repository config,
/// a value containing `://` is used verbatim, and no flag falls back to the
/// repository's default remote (else `origin`).
fn resolve_remote_url(repo: &Repository, remote: Option<&str>) -> CliResult<String> {
    let remote_name = match remote {
        Some(name) => name.to_string(),
        None => repo
            .get_default_remote()
            .map(|(name, _entry)| name)
            .unwrap_or_else(|_| DEFAULT_REMOTE.to_string()),
    };

    if remote_name.contains("://") {
        return Ok(remote_name);
    }
    match repo.get_remote(&remote_name) {
        Ok(entry) => Ok(entry.url),
        Err(atomic_repository::RepositoryError::RemoteNotFound { .. }) => {
            Err(CliError::RemoteNotFound { name: remote_name })
        }
        Err(e) => Err(CliError::Repository(e)),
    }
}

/// Resolve `--remote` to a URL, skipping repository access entirely when the
/// caller passed a raw URL and opening the repository read-only otherwise.
fn resolve_remote_url_from_arg(remote: Option<&str>) -> CliResult<String> {
    if let Some(value) = remote {
        if value.contains("://") {
            return Ok(value.to_string());
        }
    }

    let repo_root = find_repository_root()?;
    let repo = Repository::open_readonly(&repo_root).map_err(|e| match e {
        atomic_repository::RepositoryError::NotFound { path } => CliError::RepositoryNotFound {
            searched_path: path.into(),
        },
        other => CliError::Repository(other),
    })?;

    resolve_remote_url(&repo, remote)
}

/// Reject delegated/coding-agent identities for webhook management —
/// management calls require a registered user or service-account identity
/// with project-admin access, never an enrolled coding agent.
fn reject_agent_identity(identity: Identity) -> CliResult<Identity> {
    if identity.identity_type.is_agent() {
        return Err(CliError::InvalidArgument {
            message: format!(
                "Webhook management cannot use an agent identity ('{}'). \
                 Use a registered user or service-account identity with project-admin access.",
                identity.name
            ),
        });
    }
    Ok(identity)
}

/// Resolve the management identity for the remote's server: the server profile
/// binding whose host matches (management semantics — coding agents never
/// manage webhook receivers), else the global default.
fn resolve_identity(remote_url: &str) -> CliResult<Identity> {
    let preview = atomic_remote::auth::preview_sync_user_identity(remote_url, None)
        .map_err(|e| CliError::Internal(anyhow::anyhow!("{}", e)))?;
    if preview.identity_name.is_empty() {
        return Err(CliError::Internal(anyhow::anyhow!(
            "No identity available for '{}'.\n  \
             Register first: atomic identity register <server-url>",
            remote_url
        )));
    }
    let store = IdentityStore::open_default()
        .map_err(|e| CliError::Internal(anyhow::anyhow!("Failed to open identity store: {}", e)))?;
    let identity = store.load_by_name(&preview.identity_name).map_err(|e| {
        CliError::Internal(anyhow::anyhow!(
            "Identity '{}' not found: {}",
            preview.identity_name,
            e
        ))
    })?;
    reject_agent_identity(identity)
}

/// Build the management [`HookTarget`] for a `--remote` value.
pub async fn resolve_hook_target(remote: Option<&str>) -> CliResult<HookTarget> {
    let remote_url = resolve_remote_url_from_arg(remote)?;
    let parsed = parse_remote_url(&remote_url)?;

    let identity = resolve_identity(&remote_url)?;
    let apex = apex_url(&parsed.base_url)?;
    let bearer_token = atomic_remote::auth::token::get_token(&apex, &identity).await?;

    let org_slug = parsed.org_slug.clone().unwrap_or_default();
    let client = StorageClient::new(&parsed.base_url, &org_slug, &bearer_token).map_err(|e| {
        CliError::Internal(anyhow::anyhow!("Failed to create storage client: {}", e))
    })?;

    Ok(HookTarget {
        client,
        workspace_slug: parsed.workspace_slug,
        project_slug: parsed.project_slug,
    })
}

/// Find a hook by name through the list endpoint, paging until seen.
///
/// Returns a clear error when no hook of that name exists — the name is
/// what the user typed, the id is what the API wants.
pub async fn find_hook_by_name(
    target: &HookTarget,
    name: &str,
) -> CliResult<atomic_remote::HookInfo> {
    let per_page = 100u32;
    let mut page = 1u32;
    loop {
        let hooks = target
            .client
            .list_hooks_page(&target.workspace_slug, &target.project_slug, page, per_page)
            .await
            .map_err(crate::commands::client::remote_err)?;
        if let Some(found) = hooks.iter().find(|h| h.name == name) {
            return Ok(found.clone());
        }
        if (hooks.len() as u32) < per_page {
            return Err(CliError::InvalidArgument {
                message: format!(
                    "No webhook named '{}' in project '{}' (see `atomic hook list`).",
                    name, target.project_slug
                ),
            });
        }
        page += 1;
        if page > 1000 {
            return Err(CliError::Internal(anyhow::anyhow!(
                "Gave up paging webhook subscriptions for '{}'",
                target.project_slug
            )));
        }
    }
}

/// Parse a comma-separated list flag (`--events`, `--scopes`) into trimmed,
/// non-empty values. An empty string yields an empty list (the caller
/// decides whether that is an error).
pub fn parse_list_flag(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_current_url_shape() {
        let parsed = parse_remote_url(
            "https://acme.localhost:8080/workspaces/platform/projects/engine/code",
        )
        .unwrap();
        assert_eq!(parsed.base_url, "https://acme.localhost:8080");
        assert_eq!(parsed.org_slug.as_deref(), Some("acme"));
        assert_eq!(parsed.workspace_slug, "platform");
        assert_eq!(parsed.project_slug, "engine");
    }

    #[test]
    fn parses_url_without_code_suffix() {
        let parsed =
            parse_remote_url("http://alice.atomic.storage/workspaces/w/projects/p").unwrap();
        assert_eq!(parsed.base_url, "http://alice.atomic.storage");
        assert_eq!(parsed.org_slug.as_deref(), Some("alice"));
        assert_eq!(parsed.workspace_slug, "w");
        assert_eq!(parsed.project_slug, "p");
    }

    #[test]
    fn bare_host_has_no_org_slug() {
        // Single-tenant dev server: no subdomain to strip.
        let parsed =
            parse_remote_url("http://localhost:8080/workspaces/w/projects/p/code").unwrap();
        assert_eq!(parsed.base_url, "http://localhost:8080");
        assert!(parsed.org_slug.is_none());
    }

    #[test]
    fn ip_literal_host_has_no_org_slug() {
        let parsed =
            parse_remote_url("http://127.0.0.1:8080/workspaces/w/projects/p/code").unwrap();
        // An IP literal has no subdomain to borrow as an org slug.
        assert_eq!(parsed.base_url, "http://127.0.0.1:8080");
        assert!(parsed.org_slug.is_none());
        assert_eq!(parsed.project_slug, "p");
    }

    #[test]
    fn ipv6_literal_host_has_no_org_slug() {
        let parsed = parse_remote_url("http://[::1]:8080/workspaces/w/projects/p/code").unwrap();
        assert_eq!(parsed.base_url, "http://[::1]:8080");
        assert!(parsed.org_slug.is_none());
        assert_eq!(parsed.workspace_slug, "w");
        assert_eq!(parsed.project_slug, "p");
    }

    #[test]
    fn rejects_non_http_schemes() {
        for bad in [
            "ssh://acme.atomic.storage/workspaces/w/projects/p/code",
            "file:///workspaces/w/projects/p/code",
        ] {
            assert!(parse_remote_url(bad).is_err(), "'{bad}' must be rejected");
        }
    }

    #[test]
    fn rejects_urls_without_project_path() {
        for bad in [
            "https://example.com/",
            "https://example.com/workspaces/only-ws",
            "https://example.com/projects/p",
            // The pre-`workspaces/` URL shape cannot be resolved to slugs;
            // the repository must be re-bound.
            "https://api.example.com/tenant/t/portfolio/p/project/pr/code",
        ] {
            assert!(parse_remote_url(bad).is_err(), "'{bad}' must be rejected");
        }
    }

    #[test]
    fn rejects_non_urls() {
        assert!(parse_remote_url("not a url").is_err());
    }

    #[test]
    fn apex_strips_the_subdomain() {
        assert_eq!(
            apex_url_with_servers("https://acme.localhost:8080", &[]).unwrap(),
            "https://localhost:8080"
        );
        assert_eq!(
            apex_url_with_servers("https://alice.atomic.storage", &[]).unwrap(),
            "https://atomic.storage"
        );
        // A bare host is its own apex.
        assert_eq!(
            apex_url_with_servers("http://localhost:8080", &[]).unwrap(),
            "http://localhost:8080"
        );
    }

    #[test]
    fn apex_preserves_ip_literals() {
        assert_eq!(
            apex_url_with_servers("http://127.0.0.1:8080", &[]).unwrap(),
            "http://127.0.0.1:8080"
        );
        assert_eq!(
            apex_url_with_servers("http://[::1]:8080", &[]).unwrap(),
            "http://[::1]:8080"
        );
    }

    #[test]
    fn apex_respects_configured_server_hosts() {
        // Single-tenant deployment on a dotted domain: exact match must not
        // strip the leading label.
        assert_eq!(
            apex_url_with_servers(
                "https://atomic.example.com",
                &["https://atomic.example.com"]
            )
            .unwrap(),
            "https://atomic.example.com"
        );
        // Multi-label server profile: longest suffix wins.
        assert_eq!(
            apex_url_with_servers(
                "https://acme.staging.atomic.storage",
                &["https://atomic.storage", "https://staging.atomic.storage"],
            )
            .unwrap(),
            "https://staging.atomic.storage"
        );
    }

    #[test]
    fn raw_url_resolves_without_repository() {
        let url = "https://acme.atomic.storage/workspaces/w/projects/p/code";
        assert_eq!(resolve_remote_url_from_arg(Some(url)).unwrap(), url);
    }

    #[test]
    fn rejects_agent_identities() {
        use atomic_identity::{IdentityBuilder, IdentityType, KeyPair};

        let kp = KeyPair::generate();
        let user = Identity::new("alice", &kp);
        assert!(reject_agent_identity(user).is_ok());

        let agent = IdentityBuilder::new("alice+claude")
            .identity_type(IdentityType::Agent)
            .build()
            .unwrap();
        assert!(reject_agent_identity(agent).is_err());

        let delegated = IdentityBuilder::new("alice+bot")
            .identity_type(IdentityType::Delegated)
            .build()
            .unwrap();
        assert!(reject_agent_identity(delegated).is_err());
    }

    #[test]
    fn list_flag_parsing() {
        assert_eq!(parse_list_flag("views.landed"), vec!["views.landed"]);
        assert_eq!(
            parse_list_flag("draft, shared ,,"),
            vec!["draft".to_string(), "shared".to_string()]
        );
        assert!(parse_list_flag("").is_empty());
        assert!(parse_list_flag(" , ").is_empty());
    }
}
