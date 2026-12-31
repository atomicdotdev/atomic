//! The `auth connect` command: review and approve (or deny) an OAuth device
//! authorization request from a human's terminal.
//!
//! # Usage
//!
//! ```text
//! atomic auth connect <USER_CODE> --server-url <URL> [--identity <NAME>] [--yes]
//! ```
//!
//! The application directs its user here with a user code; this command
//! fetches the pending request, shows exactly what approving means, and asks
//! for an explicit yes or no. Approving binds the grant to the resolved
//! human identity; denying cancels the pending request. Answering `n`/`no`
//! calls the deny endpoint; any other answer leaves the request pending.
//!
//! Noninteractive use (stdin not a terminal) requires `--yes` to approve —
//! without it the request is shown and the command fails, having approved
//! nothing.
//!
//! The user code is only a correlation code: it is never exchanged for
//! tokens here, and no application device/access/refresh token ever reaches
//! the CLI (the confidential application backend redeems those itself).

use chrono::Utc;
use clap::Parser;

use atomic_remote::oauth::DeviceAuthorizationDetails;

use crate::commands::auth::scopes::{scope_allows, scope_tokens, unknown_scopes, ALWAYS_FORBIDDEN};
use crate::commands::auth::target::{resolve_auth_target, stdin_is_terminal, AuthTarget};
use crate::commands::client::remote_err;
use crate::commands::{format_timestamp, Command};
use crate::error::{CliError, CliResult};
use crate::output::{print_hint, print_success, print_warning};
use std::io::Write;

/// Approve or deny a pending device authorization request.
#[derive(Debug, Parser)]
#[command(name = "connect")]
pub struct AuthConnect {
    /// User code the application displayed (a correlation code, not a token).
    #[arg(required = true)]
    pub user_code: String,

    /// Absolute URL of the server (e.g. <https://atomic.storage>), exactly as
    /// the application gave it. Never defaulted.
    #[arg(long, required = true)]
    pub server_url: Option<String>,

    /// Human identity to approve as. Defaults to the identity bound to the
    /// matching server profile; never an agent identity.
    #[arg(long)]
    pub identity: Option<String>,

    /// Approve without prompting. Required to approve when stdin is not a
    /// terminal; without it nothing is approved or denied.
    #[arg(long)]
    pub yes: bool,
}

/// What the user decided.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Decision {
    Approve,
    Deny,
    Cancel,
}

impl AuthConnect {
    /// Decide from flags and (if needed) the terminal.
    ///
    /// `--yes` approves outright. Otherwise an interactive terminal gets a
    /// y/N prompt (`y`/`yes` approves, `n`/`no` denies, anything else
    /// cancels). Noninteractive without `--yes` is an error — approval must
    /// be explicit, never implied by a closed stdin.
    fn decide(&self) -> CliResult<Decision> {
        if self.yes {
            return Ok(Decision::Approve);
        }
        if !stdin_is_terminal() {
            return Err(CliError::InvalidArgument {
                message: "Noninteractive approval requires --yes; the request was \
                          neither approved nor denied."
                    .to_string(),
            });
        }
        Ok(prompt_decision())
    }
}

/// Ask the y/N question and read one line.
fn prompt_decision() -> Decision {
    print!("Approve this request? [y/N] ");
    std::io::stdout().flush().ok();
    let mut input = String::new();
    match std::io::stdin().read_line(&mut input) {
        Ok(0) | Err(_) => Decision::Cancel,
        Ok(_) => parse_decision(&input),
    }
}

/// Parse one answer line into a decision: `y`/`yes` approves, `n`/`no`
/// denies, and anything else (including an empty line or EOF) cancels
/// without acting on the request.
fn parse_decision(answer: &str) -> Decision {
    match answer.trim().to_lowercase().as_str() {
        "y" | "yes" => Decision::Approve,
        "n" | "no" => Decision::Deny,
        _ => Decision::Cancel,
    }
}

/// Render the pending request before the decision, so what is on screen is
/// what is actually being approved: the canonical destination, the
/// application, the identity signing the approval, and the real scope
/// boundaries.
fn print_request(target: &AuthTarget, details: &DeviceAuthorizationDetails) {
    println!("Device authorization request");
    println!();
    println!("  Server:      {}", details.server_url);
    println!(
        "  Application: {} (client id {})",
        details.client_name, details.client_id
    );
    let email = target
        .identity
        .email
        .as_deref()
        .map(|email| format!(" <{email}>"))
        .unwrap_or_default();
    println!(
        "  Identity:    {}{} ({})",
        target.identity.name,
        email,
        target.identity_provenance()
    );
    println!("  Request ID:  {}", details.request_id);
    println!("  Scopes:      {}", details.scope);
    let now = Utc::now();
    let remaining = details.expires_at.signed_duration_since(now);
    let relative = if remaining.num_minutes() > 0 {
        format!(" (in {})", humanize_remaining(remaining))
    } else {
        String::new()
    };
    println!(
        "  Expires:     {}{}",
        format_timestamp(&details.expires_at),
        relative
    );
    println!();

    println!("  The application will be able to:");
    for token in scope_tokens(&details.scope) {
        match scope_allows(&token) {
            Some(allows) => println!("    - {token}: {allows}"),
            None => println!("    - {token}"),
        }
    }
    println!();
    println!("  The application will NEVER be able to, whatever the scopes say:");
    for forbidden in ALWAYS_FORBIDDEN {
        println!("    - {forbidden}");
    }
    let unknown = unknown_scopes(&details.scope);
    if !unknown.is_empty() {
        println!();
        print_warning(&format!(
            "Scope{} {} not recognized by this CLI — approve only if you know what \
             it grants.",
            if unknown.len() == 1 { "" } else { "s" },
            unknown.join(", ")
        ));
    }
    println!();
}

/// Render a remaining time as one coarse, human-readable span: `10 minutes`,
/// `3 hours`, `2 days`. Device requests live ~10 minutes, so minutes are the
/// usual case; the coarser units only keep far-future expiries readable.
fn humanize_remaining(remaining: chrono::Duration) -> String {
    let minutes = remaining.num_minutes().max(1);
    let (value, unit) = if minutes < 60 {
        (minutes, "minute")
    } else if minutes < 24 * 60 {
        (minutes / 60, "hour")
    } else {
        (minutes / (24 * 60), "day")
    };
    if value == 1 {
        format!("1 {unit}")
    } else {
        format!("{value} {unit}s")
    }
}

impl Command for AuthConnect {
    fn run(&self) -> CliResult<()> {
        let rt = tokio::runtime::Runtime::new().map_err(|e| {
            CliError::Internal(anyhow::anyhow!("Failed to create async runtime: {e}"))
        })?;

        rt.block_on(async {
            let target =
                resolve_auth_target(self.server_url.as_deref(), self.identity.as_deref()).await?;

            // Read-only fetch first: the decision is made against what the
            // server reports, not against what the code suggested.
            let details = target
                .client
                .get_device_request(&self.user_code)
                .await
                .map_err(remote_err)?;

            if details.expires_at <= Utc::now() {
                return Err(CliError::RemoteError {
                    message: format!(
                        "the request for code '{}' has already expired; restart it in \
                         the application",
                        self.user_code.trim()
                    ),
                    url: Some(target.server_url.clone()),
                });
            }

            print_request(&target, &details);

            let decision = self.decide()?;
            match decision {
                Decision::Approve => {
                    target
                        .client
                        .approve_device_request(&self.user_code, details.request_id)
                        .await
                        .map_err(remote_err)?;
                    print_success(&format!(
                        "Approved: '{}' may now access {} as you with scope '{}'",
                        details.client_name, details.server_url, details.scope
                    ));
                    print_hint(
                        "Revoke anytime with `atomic auth connections` + \
                         `atomic auth revoke <GRANT_ID>`.",
                    );
                    Ok(())
                }
                Decision::Deny => {
                    target
                        .client
                        .deny_device_request(&self.user_code, details.request_id)
                        .await
                        .map_err(remote_err)?;
                    print_success(&format!(
                        "Denied: '{}' will not receive access as you.",
                        details.client_name
                    ));
                    Ok(())
                }
                Decision::Cancel => {
                    print_hint("No decision made; the request stays pending until it expires.");
                    Ok(())
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_are_stored() {
        let cmd = AuthConnect {
            user_code: "ABCD-1234".to_string(),
            server_url: Some("https://atomic.storage".to_string()),
            identity: Some("alice".to_string()),
            yes: true,
        };
        assert_eq!(cmd.user_code, "ABCD-1234");
        assert_eq!(cmd.server_url.as_deref(), Some("https://atomic.storage"));
        assert_eq!(cmd.identity.as_deref(), Some("alice"));
        assert!(cmd.yes);
    }

    #[test]
    fn yes_decides_approve_without_prompting() {
        let cmd = AuthConnect {
            user_code: "ABCD-1234".to_string(),
            server_url: Some("https://s.test".to_string()),
            identity: None,
            yes: true,
        };
        assert_eq!(cmd.decide().unwrap(), Decision::Approve);
    }

    #[test]
    fn noninteractive_without_yes_fails_without_deciding() {
        let cmd = AuthConnect {
            user_code: "ABCD-1234".to_string(),
            server_url: Some("https://s.test".to_string()),
            identity: None,
            yes: false,
        };
        // A piped test process has no terminal on stdin, so this is the
        // noninteractive branch: it must error rather than approve.
        let err = cmd.decide().unwrap_err();
        assert!(err.to_string().contains("--yes"), "{err}");
        assert!(
            err.to_string().contains("neither approved nor denied"),
            "{err}"
        );
    }

    #[test]
    fn prompt_decision_parses_answers() {
        assert_eq!(parse_decision("y\n"), Decision::Approve);
        assert_eq!(parse_decision("YES\n"), Decision::Approve);
        assert_eq!(parse_decision("  yes  \n"), Decision::Approve);
        assert_eq!(parse_decision("n\n"), Decision::Deny);
        assert_eq!(parse_decision("No\n"), Decision::Deny);
        assert_eq!(parse_decision("\n"), Decision::Cancel);
        assert_eq!(parse_decision("maybe\n"), Decision::Cancel);
        assert_eq!(parse_decision(""), Decision::Cancel);
    }

    #[test]
    fn remaining_time_renders_readably() {
        use chrono::Duration;
        assert_eq!(humanize_remaining(Duration::minutes(10)), "10 minutes");
        assert_eq!(humanize_remaining(Duration::minutes(1)), "1 minute");
        assert_eq!(humanize_remaining(Duration::hours(3)), "3 hours");
        assert_eq!(humanize_remaining(Duration::hours(1)), "1 hour");
        assert_eq!(humanize_remaining(Duration::days(2)), "2 days");
        // A far-future expiry stays readable instead of a huge minute count.
        assert_eq!(humanize_remaining(Duration::days(365 * 70)), "25550 days");
    }
}
