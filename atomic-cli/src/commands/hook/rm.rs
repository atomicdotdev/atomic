//! The `hook rm` command for removing a webhook subscription.
//!
//! The name is resolved to the subscription's id through the list endpoint
//! (names are unique per project), then the subscription is deleted.
//!
//! # Usage
//!
//! ```text
//! atomic hook rm <NAME> --remote <REMOTE> [OPTIONS]
//! ```

use clap::Parser;

use crate::commands::client::remote_err;
use crate::commands::hook::remote::{find_hook_by_name, resolve_hook_target};
use crate::commands::Command;
use crate::error::{CliError, CliResult};
use crate::output::print_success;

/// Remove a webhook subscription from the project this repository is
/// bound to.
#[derive(Debug, Parser)]
#[command(name = "rm", visible_alias = "remove")]
pub struct HookRm {
    /// Name of the subscription to remove (as shown by `atomic hook list`).
    #[arg(required = true)]
    pub name: String,

    /// Remote name (e.g. `origin`) or URL. Defaults to the repository's
    /// default remote, else `origin`.
    #[arg(long)]
    pub remote: Option<String>,
}

impl Command for HookRm {
    fn run(&self) -> CliResult<()> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            return Err(CliError::InvalidArgument {
                message: "Hook name is required.".to_string(),
            });
        }

        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            CliError::Internal(anyhow::anyhow!("Failed to create async runtime: {}", e))
        })?;

        rt.block_on(async {
            let target = resolve_hook_target(self.remote.as_deref()).await?;

            // Resolve the name to an id through the list endpoint before
            // deleting, so a typo cannot silently succeed.
            let hook = find_hook_by_name(&target, &name).await?;

            target
                .client
                .delete_hook(
                    &target.workspace_slug,
                    &target.project_slug,
                    &hook.id.to_string(),
                )
                .await
                .map_err(remote_err)?;

            print_success(&format!(
                "Deleted webhook '{}' from project '{}'",
                hook.name, target.project_slug
            ));
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_stored() {
        let cmd = HookRm {
            name: "ci".to_string(),
            remote: Some("origin".to_string()),
        };
        assert_eq!(cmd.name, "ci");
        assert_eq!(cmd.remote.as_deref(), Some("origin"));
    }
}
