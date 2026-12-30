//! The `hook add` command for registering a webhook subscription.
//!
//! # Usage
//!
//! ```text
//! atomic hook add <NAME> --remote <REMOTE> --url <URL> [OPTIONS]
//!
//! Arguments:
//!   <NAME>  URL-safe subscription name (unique in the project)
//!
//! Options:
//!       --remote <REMOTE>  Remote name or URL (default: the repo's default, else origin)
//!       --url <URL>        Absolute http/https destination for the events
//!       --events <LIST>    Comma-separated event types (default: views.landed)
//!       --scopes <LIST>    Comma-separated view scopes: draft, shared (default: shared)
//!   -h, --help             Print help information
//! ```
//!
//! # Examples
//!
//! ```text
//! $ atomic hook add ci --remote origin --url https://ci.example/hooks --events views.landed
//! ✓ Created webhook 'ci' in project 'engine'
//!
//! Name:      ci
//! URL:       https://ci.example/hooks
//! Events:    views.landed
//! Scopes:    shared
//! Enabled:   true
//! Secret:    9f1c…  (shown only once — store it securely)
//! ```

use clap::Parser;

use atomic_remote::storage_types::CreateHookRequest;

use crate::commands::client::remote_err;
use crate::commands::format_timestamp;
use crate::commands::hook::remote::{parse_list_flag, resolve_hook_target};
use crate::commands::Command;
use crate::error::{CliError, CliResult};
use crate::output::{print_next_steps, print_success, print_warning, KeyValueTable};

/// The event type a subscription receives by default.
pub const DEFAULT_EVENTS: &str = "views.landed";

/// Register a webhook subscription for the project this repository is
/// bound to.
///
/// The server generates the signing secret and returns it exactly once, in
/// this command's output; list/show never display it again.
#[derive(Debug, Parser)]
#[command(name = "add")]
pub struct HookAdd {
    /// URL-safe name for the subscription, unique within the project.
    #[arg(required = true)]
    pub name: String,

    /// Remote name (e.g. `origin`) or URL. Defaults to the repository's
    /// default remote, else `origin`.
    #[arg(long)]
    pub remote: Option<String>,

    /// Absolute `http`/`https` URL the events are POSTed to.
    #[arg(long)]
    pub url: String,

    /// Comma-separated event types to subscribe to (default:
    /// `views.landed`).
    #[arg(long)]
    pub events: Option<String>,

    /// Comma-separated view scopes (`draft`, `shared`, or both). Default:
    /// the server's default (`shared`).
    #[arg(long)]
    pub scopes: Option<String>,
}

impl HookAdd {
    /// Build the request from the parsed flags (unit-tested).
    fn build_request(&self) -> CliResult<CreateHookRequest> {
        let name = self.name.trim().to_string();
        if name.is_empty() {
            return Err(CliError::InvalidArgument {
                message: "Hook name is required.".to_string(),
            });
        }
        let url = self.url.trim().to_string();
        if url.is_empty() {
            return Err(CliError::InvalidArgument {
                message: "Hook URL is required (absolute http or https).".to_string(),
            });
        }
        let events = match &self.events {
            None => vec![DEFAULT_EVENTS.to_string()],
            Some(raw) => {
                let list = parse_list_flag(raw);
                if list.is_empty() {
                    return Err(CliError::InvalidArgument {
                        message: "--events cannot be empty.".to_string(),
                    });
                }
                list
            }
        };
        let scopes = match &self.scopes {
            None => None,
            Some(raw) => {
                let list = parse_list_flag(raw);
                if list.is_empty() {
                    return Err(CliError::InvalidArgument {
                        message: "--scopes cannot be empty.".to_string(),
                    });
                }
                Some(list)
            }
        };
        Ok(CreateHookRequest {
            name,
            url,
            events,
            scopes,
        })
    }
}

impl Command for HookAdd {
    fn run(&self) -> CliResult<()> {
        let req = self.build_request()?;

        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            CliError::Internal(anyhow::anyhow!("Failed to create async runtime: {}", e))
        })?;

        rt.block_on(async {
            let target = resolve_hook_target(self.remote.as_deref()).await?;
            let hook = target
                .client
                .create_hook(&target.workspace_slug, &target.project_slug, &req)
                .await
                .map_err(remote_err)?;

            print_success(&format!(
                "Created webhook '{}' in project '{}'",
                hook.name, target.project_slug
            ));
            println!();

            let table = KeyValueTable::new()
                .add("Name", &hook.name)
                .add("URL", &hook.url)
                .add("Events", hook.events.join(", "))
                .add("Scopes", hook.scopes.join(", "))
                .add("Enabled", hook.enabled.to_string())
                .add("Created", format_timestamp(&hook.created_at))
                .add("Secret", &hook.secret);
            println!("{}", table);

            print_warning("The secret is shown only once — store it securely now.");
            print_warning(
                "Verify deliveries with this secret (X-Atomic-Signature: sha256=<hmac-sha256>).",
            );

            print_next_steps(&[
                ("atomic hook list", "List the project's webhooks"),
                (
                    "atomic hook rotate-secret <name>",
                    "Replace this secret if it leaks",
                ),
            ]);

            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd(name: &str, url: &str) -> HookAdd {
        HookAdd {
            name: name.to_string(),
            remote: None,
            url: url.to_string(),
            events: None,
            scopes: None,
        }
    }

    #[test]
    fn defaults_events_to_views_landed() {
        let req = cmd("ci", "https://ci.example.test/hooks")
            .build_request()
            .unwrap();
        assert_eq!(req.events, vec!["views.landed".to_string()]);
        assert!(req.scopes.is_none(), "server default applies");
    }

    #[test]
    fn parses_events_and_scopes_lists() {
        let req = HookAdd {
            name: "ci".into(),
            remote: None,
            url: "https://ci.example.test/hooks".into(),
            events: Some("views.landed".into()),
            scopes: Some("draft, shared".into()),
        }
        .build_request()
        .unwrap();
        assert_eq!(req.events, vec!["views.landed".to_string()]);
        assert_eq!(
            req.scopes.unwrap(),
            vec!["draft".to_string(), "shared".to_string()]
        );
    }

    #[test]
    fn rejects_empty_name_or_url() {
        assert!(cmd("", "https://x.test/h").build_request().is_err());
        assert!(cmd("ci", "   ").build_request().is_err());
    }

    #[test]
    fn rejects_empty_list_flags() {
        let req = HookAdd {
            events: Some(" , ".into()),
            ..cmd("ci", "https://x.test/h")
        };
        assert!(req.build_request().is_err());
        let req = HookAdd {
            scopes: Some(",".into()),
            ..cmd("ci", "https://x.test/h")
        };
        assert!(req.build_request().is_err());
    }

    #[test]
    fn name_and_url_are_trimmed() {
        let req = cmd(" ci ", "  https://ci.example.test/hooks ")
            .build_request()
            .unwrap();
        assert_eq!(req.name, "ci");
        assert_eq!(req.url, "https://ci.example.test/hooks");
    }
}
