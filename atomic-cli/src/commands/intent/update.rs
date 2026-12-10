//! `atomic intent update <ID>` — update a stored intent's fields.
//!
//! The canonical-family analogue of `atomic vault intent update`. It delegates
//! to the exact same [`Repository::vault_intent_update`] write path, so its
//! field updates and the started-or-linked guard behind `--force` share the
//! vault verb's implementation. Work-start declarations additionally persist
//! explicit agent turn context before updating status.

use clap::Parser;

use atomic_repository::{IntentUpdateOptions, Repository};

use crate::commands::{find_repository_root, Command};
use crate::error::{CliError, CliResult};

/// Update an intent's fields.
///
/// Modifies the status, assignee, priority, title, icebox reason, source-memory
/// provenance, or Markdown body of an existing intent. The body can be set
/// inline with `--body` or piped via `--body-stdin`.
#[derive(Parser, Debug)]
#[command(name = "update")]
pub struct IntentUpdate {
    /// Intent ID (e.g. "PIMO-1" or "1").
    pub id: String,

    /// New status.
    #[arg(long)]
    pub status: Option<String>,

    /// Bind work start to this active agent session (or ATOMIC_SESSION_ID).
    /// Only valid with --status in_progress; never inferred from active sessions.
    #[arg(long)]
    pub session_id: Option<String>,

    /// Expected 1-indexed hook turn, to reject delayed work-start declarations.
    #[arg(long)]
    pub turn: Option<u32>,

    /// New assignee.
    #[arg(long)]
    pub assignee: Option<String>,

    /// New priority.
    #[arg(long)]
    pub priority: Option<String>,

    /// New title.
    #[arg(long)]
    pub title: Option<String>,

    /// Reason the intent is being iceboxed. Persisted as `icebox_reason` +
    /// `iceboxed_at` (normally passed alongside `--status icebox`).
    #[arg(long)]
    pub reason: Option<String>,

    /// Source-memory RDF ids that informed this Intent (comma-separated).
    #[arg(long, value_delimiter = ',')]
    pub informed_by: Vec<String>,

    /// New Markdown body content, provided inline.
    #[arg(long, conflicts_with = "body_stdin")]
    pub body: Option<String>,

    /// Read the new Markdown body content from standard input.
    #[arg(long)]
    pub body_stdin: bool,

    /// Rewrite the body even if the intent has started or is linked to a goal.
    #[arg(long, short = 'f')]
    pub force: bool,
}

impl IntentUpdate {
    fn bind_work_start(&self) -> CliResult<()> {
        let starting = matches!(self.status.as_deref(), Some("in_progress" | "in-progress"));
        if !starting {
            if self.session_id.is_some() || self.turn.is_some() {
                return Err(CliError::InvalidArgument {
                    message: "--session-id and --turn require --status in_progress".into(),
                });
            }
            return Ok(());
        }
        let session_id =
            work_start_session(self.session_id.as_deref(), |name| {
                match std::env::var(name) {
                    Ok(value) => Ok(Some(value)),
                    Err(std::env::VarError::NotPresent) => Ok(None),
                    Err(std::env::VarError::NotUnicode(_)) => Err(CliError::InvalidArgument {
                        message: format!("{name} must contain a valid session context string"),
                    }),
                }
            })?;
        let Some(session_id) = session_id else {
            if self.turn.is_some() {
                return Err(CliError::InvalidArgument {
                    message: "--turn requires --session-id or ATOMIC_SESSION_ID".into(),
                });
            }
            return Ok(()); // Human status-only updates remain supported.
        };
        let root = find_repository_root()?;
        let uid = {
            let repo =
                crate::commands::open_readonly_repository(&root).map_err(CliError::Repository)?;
            let inputs =
                super::bridge::read_intent(&repo, &self.id).map_err(CliError::Repository)?;
            inputs
                .frontmatter
                .get("uid")
                .and_then(|value| value.as_str())
                .filter(|uid| !uid.is_empty())
                .ok_or_else(|| CliError::InvalidArgument {
                    message: "intent has no canonical UID; cannot bind work start".into(),
                })?
                .to_string()
        };
        let dot = Repository::canonical_dot_dir(&root).map_err(CliError::Repository)?;
        let store = atomic_agent::turn::session::SessionStore::new(dot.join("sessions"))
            .map_err(|error| CliError::Internal(error.into()))?;
        // Persist the declaration before status mutation or any record hook.
        let binding = store
            .bind_turn_intent(&session_id, self.turn, &uid)
            .map_err(|error| CliError::Internal(error.into()))?;
        println!(
            "Bound governing intent: {} (session {}, turn {})",
            binding.intent_uid, binding.session_id, binding.turn_number
        );
        Ok(())
    }

    /// Resolve the body override: inline `--body` or `--body-stdin`.
    ///
    /// Shared by the local body and the service-layer hook — reading the
    /// client's stdin is client-side by design, so the routed path resolves
    /// the body with this SAME code and sends it on the wire.
    pub(crate) fn resolve_body(&self) -> CliResult<Option<String>> {
        if let Some(ref body) = self.body {
            return Ok(Some(body.clone()));
        }
        if self.body_stdin {
            use std::io::Read;
            let mut content = String::new();
            std::io::stdin()
                .read_to_string(&mut content)
                .map_err(CliError::Io)?;
            return Ok(Some(content));
        }
        Ok(None)
    }
}

/// Resolve only context supplied by this invocation. Never choose a session by
/// recency, process-global hook state, or a scan of active sessions.
fn work_start_session(
    explicit: Option<&str>,
    environment: impl Fn(&str) -> CliResult<Option<String>>,
) -> CliResult<Option<String>> {
    let checked = |source: &str, value: &str| {
        if value.trim().is_empty() || value.trim() != value {
            Err(CliError::InvalidArgument {
                message: format!(
                    "{source} must name a nonempty session ID without surrounding whitespace"
                ),
            })
        } else {
            Ok(value.to_string())
        }
    };
    // A deliberate selection overrides ambient context, including stale host
    // variables inherited by nested tools. The store still validates the turn.
    if let Some(session) = explicit {
        return checked("--session-id", session).map(Some);
    }
    let atomic = environment("ATOMIC_SESSION_ID")?
        .map(|value| checked("ATOMIC_SESSION_ID", &value))
        .transpose()?;
    if let Some(session) = atomic {
        return Ok(Some(session));
    }
    if environment("ATOMIC_AGENT")?.is_some_and(|agent| !agent.trim().is_empty()) {
        return Err(CliError::InvalidArgument {
            message: "agent work start has no session context; pass --session-id or provide ATOMIC_SESSION_ID. The agent integration must forward the current session_id. No intent status or governing link was changed".into(),
        });
    }
    Ok(None)
}

impl Command for IntentUpdate {
    fn run(&self) -> CliResult<()> {
        self.bind_work_start()?;
        if crate::commands::rpc::intent_update(self)? {
            return Ok(());
        }

        let root = find_repository_root()?;
        let repo = crate::commands::open_repository_with_vault(&root)?;

        let content = self.resolve_body()?;
        if self.status.is_none()
            && self.assignee.is_none()
            && self.priority.is_none()
            && self.title.is_none()
            && self.reason.is_none()
            && self.informed_by.is_empty()
            && content.is_none()
        {
            return Err(CliError::InvalidArgument {
                message: "Nothing to update. Provide at least one of \
                    --status, --assignee, --priority, --title, --reason, \
                    --informed-by, \
                    --body, or --body-stdin."
                    .to_string(),
            });
        }

        let body_updated = content.is_some();
        let info = repo
            .vault_intent_update(
                &self.id,
                IntentUpdateOptions {
                    status: self.status.clone(),
                    assignee: self.assignee.clone(),
                    priority: self.priority.clone(),
                    title: self.title.clone(),
                    informed_by: (!self.informed_by.is_empty()).then(|| self.informed_by.clone()),
                    content,
                    reason: self.reason.clone(),
                    force: self.force,
                },
            )
            .map_err(CliError::Repository)?;

        println!("Updated intent: {}", info.id);
        println!("  status: {}", info.status);
        println!("  priority: {}", info.priority);
        if let Some(ref assignee) = info.assignee {
            println!("  assignee: {}", assignee);
        }
        if body_updated {
            println!("  body: updated");
        }
        if !self.informed_by.is_empty() {
            println!("  informed by: {} source(s)", self.informed_by.len());
        }

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(explicit: Option<&str>, variables: &[(&str, &str)]) -> CliResult<Option<String>> {
        work_start_session(explicit, |name| {
            Ok(variables
                .iter()
                .find(|(key, _)| *key == name)
                .map(|(_, value)| value.to_string()))
        })
    }

    #[test]
    fn binds_any_agents_explicit_session_context_without_inference() {
        for variables in [
            vec![("ATOMIC_SESSION_ID", "session")],
            vec![
                ("ATOMIC_SESSION_ID", "session"),
                ("ATOMIC_AGENT", "agent-one"),
            ],
            vec![
                ("ATOMIC_SESSION_ID", "session"),
                ("ATOMIC_AGENT", "agent-two"),
            ],
        ] {
            assert_eq!(
                resolve(None, &variables).unwrap().as_deref(),
                Some("session")
            );
        }
    }

    #[test]
    fn explicit_session_overrides_environment_without_reading_it() {
        assert_eq!(
            work_start_session(Some("explicit"), |_| panic!(
                "explicit selection must not read ambient context"
            ))
            .unwrap()
            .as_deref(),
            Some("explicit")
        );
    }

    #[test]
    fn missing_agent_context_and_empty_ids_fail_closed() {
        for variables in [
            vec![("ATOMIC_AGENT", "opencode")],
            vec![("ATOMIC_AGENT", "other-agent")],
            vec![("ATOMIC_SESSION_ID", "")],
            vec![("ATOMIC_SESSION_ID", " ")],
            vec![("ATOMIC_SESSION_ID", " session ")],
        ] {
            assert!(resolve(None, &variables).is_err(), "{variables:?}");
        }
        assert!(resolve(Some(""), &[]).is_err());
    }

    #[test]
    fn human_status_only_context_is_preserved() {
        assert_eq!(resolve(None, &[]).unwrap(), None);
        assert_eq!(resolve(None, &[("ATOMIC_AGENT", "")]).unwrap(), None);
    }
}
