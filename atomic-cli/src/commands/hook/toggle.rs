//! The `hook enable` / `hook disable` commands for pausing and resuming a
//! webhook subscription (both through PATCH).
//!
//! A disabled subscription stays registered but receives no events.

use clap::Parser;

use atomic_remote::storage_types::UpdateHookRequest;

use crate::commands::client::remote_err;
use crate::commands::hook::remote::{find_hook_by_name, resolve_hook_target};
use crate::commands::Command;
use crate::error::{CliError, CliResult};
use crate::output::print_success;

/// Shared implementation for enable/disable (they differ only in the
/// target state and wording).
async fn set_enabled(remote: Option<&str>, name: &str, enabled: bool) -> CliResult<()> {
    let target = resolve_hook_target(remote).await?;
    let hook = find_hook_by_name(&target, name).await?;

    let updated = target
        .client
        .update_hook(
            &target.workspace_slug,
            &target.project_slug,
            &hook.id.to_string(),
            &UpdateHookRequest {
                enabled: Some(enabled),
                ..Default::default()
            },
        )
        .await
        .map_err(remote_err)?;

    let state = if enabled { "enabled" } else { "disabled" };
    print_success(&format!(
        "Webhook '{}' {} in project '{}'",
        updated.name, state, target.project_slug
    ));
    Ok(())
}

/// Resume event delivery for a webhook subscription.
#[derive(Debug, Parser)]
#[command(name = "enable")]
pub struct HookEnable {
    /// Name of the subscription to enable.
    #[arg(required = true)]
    pub name: String,

    /// Remote name (e.g. `origin`) or URL. Defaults to the repository's
    /// default remote, else `origin`.
    #[arg(long)]
    pub remote: Option<String>,
}

impl Command for HookEnable {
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
        rt.block_on(set_enabled(self.remote.as_deref(), &name, true))
    }
}

/// Pause event delivery for a webhook subscription.
#[derive(Debug, Parser)]
#[command(name = "disable")]
pub struct HookDisable {
    /// Name of the subscription to disable.
    #[arg(required = true)]
    pub name: String,

    /// Remote name (e.g. `origin`) or URL. Defaults to the repository's
    /// default remote, else `origin`.
    #[arg(long)]
    pub remote: Option<String>,
}

impl Command for HookDisable {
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
        rt.block_on(set_enabled(self.remote.as_deref(), &name, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enable_fields() {
        let cmd = HookEnable {
            name: "ci".to_string(),
            remote: None,
        };
        assert_eq!(cmd.name, "ci");
        assert!(cmd.remote.is_none());
    }

    #[test]
    fn disable_fields() {
        let cmd = HookDisable {
            name: "ci".to_string(),
            remote: Some("origin".to_string()),
        };
        assert_eq!(cmd.remote.as_deref(), Some("origin"));
    }

    /// The PATCH bodies differ only in the target state.
    #[test]
    fn update_requests_carry_only_enabled() {
        let req = UpdateHookRequest {
            enabled: Some(false),
            ..Default::default()
        };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(json, r#"{"enabled":false}"#);
    }
}
