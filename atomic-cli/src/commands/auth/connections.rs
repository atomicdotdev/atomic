//! The `auth connections` command: list the human's active application
//! grants on a server.
//!
//! # Usage
//!
//! ```text
//! atomic auth connections --server-url <URL> [--identity <NAME>] [--json]
//! ```
//!
//! Shows each application holding a grant as the resolved identity, with
//! the grant ID `atomic auth revoke` takes. Only the caller's own grants are
//! listed (the server enforces this). `--json` prints the raw grant array
//! — and nothing else on stdout — for scripting.

use clap::Parser;

use crate::commands::auth::target::resolve_auth_target;
use crate::commands::client::remote_err;
use crate::commands::{format_timestamp, Command};
use crate::error::{CliError, CliResult};
use crate::output::{print_hint, print_section, Column, Table};

/// List active application grants for the resolved identity.
#[derive(Debug, Parser, Default)]
#[command(name = "connections", visible_alias = "grants")]
pub struct AuthConnections {
    /// Absolute URL of the server (e.g. <https://atomic.storage>). Never
    /// defaulted.
    #[arg(long, required = true)]
    pub server_url: Option<String>,

    /// Human identity whose grants to list. Defaults to the identity bound
    /// to the matching server profile; never an agent identity.
    #[arg(long)]
    pub identity: Option<String>,

    /// Print the grants as JSON instead of a table.
    #[arg(long)]
    pub json: bool,
}

impl Command for AuthConnections {
    fn run(&self) -> CliResult<()> {
        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            CliError::Internal(anyhow::anyhow!("Failed to create async runtime: {e}"))
        })?;

        rt.block_on(async {
            let target =
                resolve_auth_target(self.server_url.as_deref(), self.identity.as_deref()).await?;
            let grants = target.client.list_grants().await.map_err(remote_err)?;

            if self.json {
                // Only the JSON on stdout, so the output is pipeable.
                println!(
                    "{}",
                    serde_json::to_string_pretty(&grants).unwrap_or_default()
                );
                return Ok(());
            }

            if grants.is_empty() {
                print_hint(&format!(
                    "No active application grants for '{}' on {}.",
                    target.identity.name, target.server_url
                ));
                return Ok(());
            }

            print_section(&format!(
                "Application grants for '{}' on {} ({}):",
                target.identity.name,
                target.server_url,
                target.identity_provenance()
            ));

            let mut table = Table::new();
            table.set_columns(vec![
                Column::new("GRANT ID"),
                Column::new("APPLICATION"),
                Column::new("CLIENT ID"),
                Column::new("SCOPES"),
                Column::new("CREATED"),
                Column::new("EXPIRES"),
            ]);

            for grant in &grants {
                table.add_row(vec![
                    grant.id.to_string(),
                    grant.client_name.clone(),
                    grant.client_id.clone(),
                    grant.scope.clone(),
                    format_timestamp(&grant.created_at),
                    grant
                        .expires_at
                        .as_ref()
                        .map(format_timestamp)
                        .unwrap_or_else(|| "never".to_string()),
                ]);
            }

            println!("{table}");
            print_hint("Revoke one with `atomic auth revoke <GRANT_ID> --server-url <URL>`.");
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_stored() {
        let cmd = AuthConnections {
            server_url: Some("https://atomic.storage".to_string()),
            identity: Some("alice".to_string()),
            json: true,
        };
        assert_eq!(cmd.server_url.as_deref(), Some("https://atomic.storage"));
        assert_eq!(cmd.identity.as_deref(), Some("alice"));
        assert!(cmd.json);
    }

    #[test]
    fn defaults_are_absent() {
        let cmd = AuthConnections::default();
        assert!(cmd.server_url.is_none());
        assert!(cmd.identity.is_none());
        assert!(!cmd.json);
    }
}
