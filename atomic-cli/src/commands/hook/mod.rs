//! `atomic hook` — manage webhook subscriptions for the hosted project this
//! repository is bound to.
//!
//! # Usage
//!
//! ```text
//! atomic hook <COMMAND>
//!
//! Commands:
//!   add            Register a webhook (the secret is shown once)
//!   list           List the project's webhooks
//!   rm             Remove a webhook by name
//!   enable         Resume event delivery for a webhook
//!   disable        Pause event delivery for a webhook
//!   rotate-secret  Replace a webhook's signing secret (shown once)
//! ```
//!
//! # Examples
//!
//! ```text
//! $ atomic hook add ci --remote origin --url https://ci.example/hooks --events views.landed
//! ✓ Created webhook 'ci' in project 'engine'
//!
//! $ atomic hook list --remote origin
//! NAME  URL                       EVENTS        SCOPES   ENABLED  CREATED
//! ───────────────────────────────────────────────────────────────────────
//! ci    https://ci.example/hooks  views.landed  shared   true     2026-12-29 10:00:00
//!
//! $ atomic hook disable ci --remote origin
//! ✓ Webhook 'ci' disabled in project 'engine'
//! ```
//!
//! The project and server come from the repository's remote (`--remote`,
//! default `origin`); the identity is resolved exactly like the other
//! management commands (see `hook::remote`). Every command requires
//! project-admin permission server-side.

pub mod add;
pub mod list;
pub mod remote;
pub mod rm;
pub mod rotate_secret;
pub mod toggle;

use clap::Subcommand;

pub use add::HookAdd;
pub use list::HookList;
pub use rm::HookRm;
pub use rotate_secret::HookRotateSecret;
pub use toggle::{HookDisable, HookEnable};

use crate::commands::Command;
use crate::error::CliResult;

/// Available `hook` subcommands.
#[derive(Subcommand, Debug)]
pub enum HookCommands {
    /// Register a webhook subscription.
    ///
    /// The server generates the signing secret and returns it exactly once,
    /// in this command's output.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic hook add ci --remote origin --url https://ci.example/hooks
    /// atomic hook add mirror --url https://m.example/h --scopes draft,shared
    /// ```
    Add(HookAdd),

    /// List the project's webhook subscriptions.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic hook list
    /// atomic hook list --remote origin --format json
    /// ```
    List(HookList),

    /// Remove a webhook subscription by name.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic hook rm ci --remote origin
    /// ```
    Rm(HookRm),

    /// Resume event delivery for a webhook subscription.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic hook enable ci --remote origin
    /// ```
    Enable(HookEnable),

    /// Pause event delivery for a webhook subscription.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic hook disable ci --remote origin
    /// ```
    Disable(HookDisable),

    /// Replace a webhook's signing secret.
    ///
    /// The new secret is printed exactly once; the old one is invalid
    /// immediately.
    ///
    /// # Examples
    ///
    /// ```text
    /// atomic hook rotate-secret ci --remote origin
    /// ```
    RotateSecret(HookRotateSecret),
}

/// Webhook subscription management command.
#[derive(Debug, clap::Args)]
#[command(name = "hook", visible_alias = "hooks")]
pub struct HookCmd {
    /// The hook subcommand to run.
    #[command(subcommand)]
    pub command: HookCommands,
}

impl Command for HookCmd {
    fn run(&self) -> CliResult<()> {
        match &self.command {
            HookCommands::Add(cmd) => cmd.run(),
            HookCommands::List(cmd) => cmd.run(),
            HookCommands::Rm(cmd) => cmd.run(),
            HookCommands::Enable(cmd) => cmd.run(),
            HookCommands::Disable(cmd) => cmd.run(),
            HookCommands::RotateSecret(cmd) => cmd.run(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hook_commands_variants() {
        fn check_variant(cmd: &HookCommands) -> &'static str {
            match cmd {
                HookCommands::Add(_) => "add",
                HookCommands::List(_) => "list",
                HookCommands::Rm(_) => "rm",
                HookCommands::Enable(_) => "enable",
                HookCommands::Disable(_) => "disable",
                HookCommands::RotateSecret(_) => "rotate-secret",
            }
        }

        assert_eq!(
            check_variant(&HookCommands::Add(HookAdd {
                name: "ci".into(),
                remote: None,
                url: "https://ci.example.test/h".into(),
                events: None,
                scopes: None,
            })),
            "add"
        );
        assert_eq!(
            check_variant(&HookCommands::List(HookList::default())),
            "list"
        );
        assert_eq!(
            check_variant(&HookCommands::Rm(HookRm {
                name: "ci".into(),
                remote: None,
            })),
            "rm"
        );
        assert_eq!(
            check_variant(&HookCommands::Enable(HookEnable {
                name: "ci".into(),
                remote: None,
            })),
            "enable"
        );
        assert_eq!(
            check_variant(&HookCommands::Disable(HookDisable {
                name: "ci".into(),
                remote: None,
            })),
            "disable"
        );
        assert_eq!(
            check_variant(&HookCommands::RotateSecret(HookRotateSecret {
                name: "ci".into(),
                remote: None,
            })),
            "rotate-secret"
        );
    }
}
