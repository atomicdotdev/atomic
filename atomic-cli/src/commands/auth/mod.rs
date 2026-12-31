//! `atomic auth` — review and manage an application's OAuth access to your
//! account.
//!
//! # Usage
//!
//! ```text
//! atomic auth <COMMAND>
//!
//! Commands:
//!   connect       Approve or deny a pending device authorization request
//!   connections   List active application grants
//!   revoke        Revoke an application grant
//! ```
//!
//! # Examples
//!
//! ```text
//! $ atomic auth connect ABCD-1234 --server-url https://atomic.storage
//! Device authorization request
//!
//!   Server:      https://atomic.storage
//!   Application: Atomic Web (client id atomic-web)
//!   Identity:    alice <alice@example.test> (bound to server profile 'atomic.storage')
//!   Scopes:      storage:read storage:manage
//!   ...
//!
//! Approve this request? [y/N] y
//! ✓ Approved: 'Atomic Web' may now access https://atomic.storage as you
//!
//! $ atomic auth connections --server-url https://atomic.storage
//! $ atomic auth revoke 11111111-2222-3333-4444-555555555555 --server-url https://atomic.storage
//! ```
//!
//! These commands are the human half of the OAuth device flow: the
//! application's backend starts the flow and shows the user a code; the CLI
//! resolves which **human** identity is deciding (explicit `--identity`,
//! else the server profile's bound identity, else an interactive prompt —
//! never an agent identity, never `ATOMIC_AGENT_IDENTITY`), fetches the
//! pending request, displays the destination, application, identity and
//! real scope boundaries, and records an explicit yes/no. The user code is
//! a correlation code only: no device/access/refresh token ever reaches the
//! CLI, and nothing is persisted locally.
//!
//! No repository is required — the commands work from any directory.

pub mod connect;
pub mod connections;
pub mod revoke;
pub mod scopes;
pub mod target;

use clap::Subcommand;

pub use connect::AuthConnect;
pub use connections::AuthConnections;
pub use revoke::AuthRevoke;

use crate::commands::Command;
use crate::error::CliResult;

/// Available `auth` subcommands.
#[derive(Subcommand, Debug)]
pub enum AuthCommands {
    /// Approve or deny a pending device authorization request.
    ///
    /// Shows the application, destination, identity, scopes and hard limits
    /// before asking for an explicit yes/no. Noninteractive approval needs
    /// `--yes`; answering `n` denies the request.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic auth connect ABCD-1234 --server-url https://atomic.storage
    /// atomic auth connect ABCD-1234 --server-url https://atomic.storage --identity alice
    /// ```
    Connect(AuthConnect),

    /// List active application grants for the resolved identity.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic auth connections --server-url https://atomic.storage
    /// atomic auth connections --server-url https://atomic.storage --json
    /// ```
    Connections(AuthConnections),

    /// Revoke one of the identity's application grants.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic auth revoke 11111111-2222-3333-4444-555555555555 --server-url https://atomic.storage
    /// ```
    Revoke(AuthRevoke),
}

/// OAuth device-linking command.
#[derive(Debug, clap::Args)]
#[command(name = "auth")]
pub struct AuthCmd {
    /// The auth subcommand to run.
    #[command(subcommand)]
    pub command: AuthCommands,
}

impl Command for AuthCmd {
    fn run(&self) -> CliResult<()> {
        match &self.command {
            AuthCommands::Connect(cmd) => cmd.run(),
            AuthCommands::Connections(cmd) => cmd.run(),
            AuthCommands::Revoke(cmd) => cmd.run(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[test]
    fn subcommand_variants_dispatch() {
        fn variant(cmd: &AuthCommands) -> &'static str {
            match cmd {
                AuthCommands::Connect(_) => "connect",
                AuthCommands::Connections(_) => "connections",
                AuthCommands::Revoke(_) => "revoke",
            }
        }

        assert_eq!(
            variant(&AuthCommands::Connect(AuthConnect {
                user_code: "ABCD-1234".into(),
                server_url: Some("https://atomic.storage".into()),
                identity: None,
                yes: false,
            })),
            "connect"
        );
        assert_eq!(
            variant(&AuthCommands::Connections(AuthConnections::default())),
            "connections"
        );
        assert_eq!(
            variant(&AuthCommands::Revoke(AuthRevoke {
                grant_id: "11111111-2222-3333-4444-555555555555".into(),
                server_url: Some("https://atomic.storage".into()),
                identity: None,
            })),
            "revoke"
        );
    }

    #[test]
    fn clap_parses_connect_invocation() {
        let connect = AuthConnect::parse_from([
            "connect",
            "ABCD-1234",
            "--server-url",
            "https://atomic.storage",
            "--identity",
            "alice",
            "--yes",
        ]);
        assert_eq!(connect.user_code, "ABCD-1234");
        assert_eq!(
            connect.server_url.as_deref(),
            Some("https://atomic.storage")
        );
        assert_eq!(connect.identity.as_deref(), Some("alice"));
        assert!(connect.yes);
    }

    #[test]
    fn clap_requires_server_url() {
        let result = AuthConnections::try_parse_from(["connections"]);
        let err = result.expect_err("--server-url is required");
        let rendered = err.to_string();
        assert!(rendered.contains("--server-url"), "{rendered}");
    }

    #[test]
    fn clap_parses_connections_with_json() {
        let connections = AuthConnections::parse_from([
            "connections",
            "--server-url",
            "https://atomic.storage",
            "--json",
        ]);
        assert!(connections.json);
        assert_eq!(
            connections.server_url.as_deref(),
            Some("https://atomic.storage")
        );
    }

    #[test]
    fn clap_parses_revoke_invocation() {
        let revoke = AuthRevoke::parse_from([
            "revoke",
            "11111111-2222-3333-4444-555555555555",
            "--server-url",
            "https://atomic.storage",
        ]);
        assert_eq!(revoke.grant_id, "11111111-2222-3333-4444-555555555555");
        assert_eq!(revoke.server_url.as_deref(), Some("https://atomic.storage"));
    }
}
