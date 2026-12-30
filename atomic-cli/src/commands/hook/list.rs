//! The `hook list` command for listing webhook subscriptions.
//!
//! # Usage
//!
//! ```text
//! atomic hook list [OPTIONS]
//!
//! Options:
//!       --remote <REMOTE>  Remote name or URL (default: the repo's default, else origin)
//!       --format <FORMAT>  Output format: table or json (default: table)
//!   -h, --help             Print help information
//! ```
//!
//! # Examples
//!
//! ```text
//! $ atomic hook list
//! NAME  URL                       EVENTS        SCOPES   ENABLED  CREATED
//! ───────────────────────────────────────────────────────────────────────
//! ci    https://ci.example/hooks  views.landed  shared   true     2026-12-29 10:00:00
//! ```
//!
//! The signing secret never appears here — it is shown only by
//! `hook add` and `hook rotate-secret`.

use clap::Parser;

use crate::commands::client::remote_err;
use crate::commands::format_timestamp;
use crate::commands::hook::remote::resolve_hook_target;
use crate::commands::Command;
use crate::error::{CliError, CliResult};
use crate::output::{print_hint, Column, Table};

/// List the webhook subscriptions of the project this repository is
/// bound to.
#[derive(Debug, Parser)]
#[command(name = "list")]
pub struct HookList {
    /// Remote name (e.g. `origin`) or URL. Defaults to the repository's
    /// default remote, else `origin`.
    #[arg(long)]
    pub remote: Option<String>,

    /// Output format: `table` or `json`.
    #[arg(long, default_value = "table")]
    pub format: String,
}

impl Default for HookList {
    fn default() -> Self {
        Self {
            remote: None,
            format: "table".to_string(),
        }
    }
}

impl HookList {
    /// Builder: set the remote override.
    pub fn with_remote(mut self, remote: impl Into<String>) -> Self {
        self.remote = Some(remote.into());
        self
    }

    /// Builder: set the output format.
    pub fn with_format(mut self, format: impl Into<String>) -> Self {
        self.format = format.into();
        self
    }

    fn validate_format(&self) -> CliResult<()> {
        match self.format.as_str() {
            "table" | "json" => Ok(()),
            other => Err(CliError::InvalidArgument {
                message: format!(
                    "Invalid output format '{}'. Expected 'table' or 'json'.",
                    other
                ),
            }),
        }
    }
}

impl Command for HookList {
    fn run(&self) -> CliResult<()> {
        self.validate_format()?;

        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            CliError::Internal(anyhow::anyhow!("Failed to create async runtime: {}", e))
        })?;

        rt.block_on(async {
            let target = resolve_hook_target(self.remote.as_deref()).await?;
            let hooks = target
                .client
                .list_hooks(&target.workspace_slug, &target.project_slug)
                .await
                .map_err(remote_err)?;

            if self.format == "json" {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&hooks).unwrap_or_default()
                );
                return Ok(());
            }

            if hooks.is_empty() {
                print_hint(&format!(
                    "No webhooks in project '{}'. Register one with \
                     'atomic hook add <name> --url <url>'.",
                    target.project_slug
                ));
                return Ok(());
            }

            let mut table = Table::new();
            table.set_columns(vec![
                Column::new("NAME"),
                Column::new("URL"),
                Column::new("EVENTS"),
                Column::new("SCOPES"),
                Column::new("ENABLED"),
                Column::new("CREATED"),
            ]);

            for hook in &hooks {
                table.add_row(vec![
                    hook.name.clone(),
                    hook.url.clone(),
                    hook.events.join(","),
                    hook.scopes.join(","),
                    hook.enabled.to_string(),
                    format_timestamp(&hook.created_at),
                ]);
            }

            println!("{}", table);
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        let cmd = HookList::default();
        assert!(cmd.remote.is_none());
        assert_eq!(cmd.format, "table");
    }

    #[test]
    fn builders() {
        let cmd = HookList::default()
            .with_remote("origin")
            .with_format("json");
        assert_eq!(cmd.remote.as_deref(), Some("origin"));
        assert_eq!(cmd.format, "json");
    }

    #[test]
    fn fields_are_stored() {
        let cmd = HookList {
            remote: Some("origin".to_string()),
            format: "json".to_string(),
        };
        assert_eq!(cmd.remote.as_deref(), Some("origin"));
        assert_eq!(cmd.format, "json");
    }

    #[test]
    fn validates_output_format() {
        assert!(HookList::default().validate_format().is_ok());
        assert!(HookList::default()
            .with_format("json")
            .validate_format()
            .is_ok());
        assert!(HookList::default()
            .with_format("yaml")
            .validate_format()
            .is_err());
    }
}
