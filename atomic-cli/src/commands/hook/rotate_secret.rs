//! The `hook rotate-secret` command for replacing a webhook subscription's
//! signing secret.
//!
//! The new secret is printed exactly once; the previous secret stops being
//! valid immediately (in-flight deliveries signed with it may already have
//! left the server).

use clap::Parser;

use crate::commands::client::remote_err;
use crate::commands::hook::remote::{find_hook_by_name, resolve_hook_target};
use crate::commands::Command;
use crate::error::{CliError, CliResult};
use crate::output::{print_success, print_warning, KeyValueTable};

/// Replace the signing secret of a webhook subscription.
#[derive(Debug, Parser)]
#[command(name = "rotate-secret")]
pub struct HookRotateSecret {
    /// Name of the subscription whose secret is rotated.
    #[arg(required = true)]
    pub name: String,

    /// Remote name (e.g. `origin`) or URL. Defaults to the repository's
    /// default remote, else `origin`.
    #[arg(long)]
    pub remote: Option<String>,
}

impl Command for HookRotateSecret {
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
            let hook = find_hook_by_name(&target, &name).await?;

            let rotated = target
                .client
                .rotate_hook_secret(
                    &target.workspace_slug,
                    &target.project_slug,
                    &hook.id.to_string(),
                )
                .await
                .map_err(remote_err)?;

            print_success(&format!(
                "Rotated secret for webhook '{}' in project '{}'",
                rotated.name, target.project_slug
            ));
            println!();

            let table = KeyValueTable::new()
                .add("Name", &rotated.name)
                .add("URL", &rotated.url)
                .add("Enabled", rotated.enabled.to_string())
                .add("New secret", &rotated.secret);
            println!("{}", table);

            print_warning("The new secret is shown only once — update the receiver now.");
            print_warning("The previous secret stopped being valid immediately.");
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_stored() {
        let cmd = HookRotateSecret {
            name: "ci".to_string(),
            remote: Some("origin".to_string()),
        };
        assert_eq!(cmd.name, "ci");
        assert_eq!(cmd.remote.as_deref(), Some("origin"));
    }
}
