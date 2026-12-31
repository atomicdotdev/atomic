//! The `auth revoke` command: cut off an application's grant.
//!
//! # Usage
//!
//! ```text
//! atomic auth revoke <GRANT_ID> --server-url <URL> [--identity <NAME>]
//! ```
//!
//! Revokes one of the resolved identity's application grants (the ID shown
//! by `atomic auth connections`). Revocation invalidates every token and
//! session under the grant server-side, and is idempotent for a grant the
//! caller already revoked. No confirmation prompt: the command names the
//! exact grant and re-approving from the application is one device flow
//! away.

use clap::Parser;

use crate::commands::auth::target::resolve_auth_target;
use crate::commands::client::remote_err;
use crate::commands::Command;
use crate::error::{CliError, CliResult};
use crate::output::{print_hint, print_success};

/// Revoke one of the identity's application grants.
#[derive(Debug, Parser)]
#[command(name = "revoke")]
pub struct AuthRevoke {
    /// Grant ID to revoke, as shown by `atomic auth connections`.
    #[arg(required = true)]
    pub grant_id: String,

    /// Absolute URL of the server (e.g. <https://atomic.storage>). Never
    /// defaulted.
    #[arg(long, required = true)]
    pub server_url: Option<String>,

    /// Human identity owning the grant. Defaults to the identity bound to
    /// the matching server profile; never an agent identity.
    #[arg(long)]
    pub identity: Option<String>,
}

impl Command for AuthRevoke {
    fn run(&self) -> CliResult<()> {
        let grant_id = self.grant_id.trim().to_string();
        if grant_id.is_empty() {
            return Err(CliError::InvalidArgument {
                message: "Grant ID is required (see `atomic auth connections`).".to_string(),
            });
        }

        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            CliError::Internal(anyhow::anyhow!("Failed to create async runtime: {e}"))
        })?;

        rt.block_on(async {
            let target =
                resolve_auth_target(self.server_url.as_deref(), self.identity.as_deref()).await?;

            // Revoke (the client validates the ID is a UUID before it can
            // reach a URL path).
            target
                .client
                .revoke_grant(&grant_id)
                .await
                .map_err(remote_err)?;

            print_success(&format!(
                "Revoked grant {} on {}.",
                grant_id, target.server_url
            ));
            print_hint(
                "The application loses access immediately. Run `atomic auth connections` \
                 to see the remaining grants.",
            );
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_stored() {
        let cmd = AuthRevoke {
            grant_id: "11111111-2222-3333-4444-555555555555".to_string(),
            server_url: Some("https://atomic.storage".to_string()),
            identity: Some("alice".to_string()),
        };
        assert_eq!(
            cmd.grant_id,
            "11111111-2222-3333-4444-555555555555".to_string()
        );
        assert_eq!(cmd.server_url.as_deref(), Some("https://atomic.storage"));
        assert_eq!(cmd.identity.as_deref(), Some("alice"));
    }

    #[test]
    fn empty_grant_id_is_rejected_before_any_request() {
        let cmd = AuthRevoke {
            grant_id: "   ".to_string(),
            server_url: Some("https://s.test".to_string()),
            identity: None,
        };
        let err = cmd.run().unwrap_err();
        assert!(err.to_string().contains("Grant ID"), "{err}");
    }
}
