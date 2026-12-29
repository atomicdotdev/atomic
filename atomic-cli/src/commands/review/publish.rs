//! One source-intent review and one explicit human approval; no view publisher.
use std::{collections::BTreeMap, path::PathBuf};

use atomic_identity::IdentityStore;
use atomic_repository::Repository;
use clap::{Args, Subcommand};
use serde_json::json;

use super::incremental;
use crate::{
    commands::find_repository_root,
    error::{CliError, CliResult},
};
use libatomic::review::{legacy_job, workflow};

fn invalid(message: impl std::fmt::Display) -> CliError {
    CliError::InvalidArgument {
        message: message.to_string(),
    }
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Inspect signatures and applicability of retained current and historical artifacts.
    Inspect,
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub(super) struct PublishArgs {
    /// Exact review intent to approve; never inferred from the view.
    #[arg(value_name="REVIEW", requires="approve", conflicts_with_all=["source", "change", "findings", "fresh", "dry_run", "cancel", "reopen"])]
    intent: Option<String>,
    /// Sign the criterion judgments and complete this review and its source intent.
    /// Normal recording remains separate. Does not insert or push.
    #[arg(long, requires = "intent")]
    approve: bool,
    /// The one source intent whose original acceptance criteria will be reviewed.
    /// Binds to its single unambiguous recorded governing change when present on
    /// the active view, otherwise falls back to its recorded view snapshot.
    #[arg(long, value_name="INTENT", required_unless_present_any=["approve", "cancel", "reopen"])]
    source: Option<String>,
    /// Optional recorded change selector; requires unambiguous recorded governance for --source.
    #[arg(long)]
    change: Option<String>,
    /// Exact-scope observations prepared by the inspecting agent.
    #[arg(long, value_name = "FILE", requires = "change")]
    findings: Option<PathBuf>,
    /// Start a fresh review for a signed-done source after recorded content drift
    /// makes prior signed coverage inapplicable. Old signed artifacts stay immutable.
    #[arg(long, requires = "source")]
    fresh: bool,
    /// Existing local signing identity. No credentials or grants are created.
    #[arg(long, requires = "approve")]
    identity: Option<String>,
    /// Additional high/critical finding acceptance; repeat once per finding.
    #[arg(long, value_name = "FINDING=RATIONALE", requires = "approve")]
    accept_finding: Vec<String>,
    /// Preview the pinned source and criterion judgments without storing.
    #[arg(long)]
    dry_run: bool,
    #[arg(long)]
    json: bool,
    /// Recovery: reopen an unsigned `done` review or source intent (refuses verified signed approvals).
    #[arg(long, value_name="INTENT", conflicts_with_all=["source", "change", "findings", "fresh", "dry_run", "approve", "identity", "cancel"])]
    reopen: Option<String>,
    /// Cleanup only: cancel a retained job from the former agent publisher.
    #[arg(long, conflicts_with_all=["source", "change", "findings", "fresh", "dry_run", "approve", "identity", "reopen"])]
    cancel: Option<String>,
    #[command(subcommand)]
    action: Option<Action>,
}

pub(super) fn run(args: &PublishArgs) -> CliResult<()> {
    if matches!(args.action, Some(Action::Inspect)) {
        return inspect();
    }
    let root = find_repository_root()?;
    let repo = if args.dry_run {
        Repository::open_readonly(&root)
    } else {
        Repository::open(&root)
    }
    .map_err(CliError::Repository)?;
    if let Some(id) = &args.cancel {
        let store = IdentityStore::open_default_existing().map_err(invalid)?;
        let job = legacy_job::cancel(&repo, id, &store)?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&job).map_err(invalid)?);
        } else {
            println!("Legacy review job {id} cancelled/retired. No agent was resumed and no new credentials were created.");
        }
        return Ok(());
    }
    let _boundary = if args.dry_run {
        None
    } else {
        Some(
            repo.lock_review_publication()
                .map_err(CliError::Repository)?,
        )
    };
    if let Some(id) = &args.reopen {
        let reopened = workflow::reopen(&repo, id)?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "status": "reopened",
                    "result": reopened,
                    "automatic_recording": false,
                    "insertion": false,
                    "push": false
                }))
                .map_err(invalid)?
            );
        } else {
            println!(
                "Reopened {} ({}) from {} to {}\nFile: .vault/{}",
                reopened.intent,
                reopened.kind,
                reopened.previous_status,
                reopened.status,
                reopened.path
            );
            if !reopened.next_steps.is_empty() {
                println!("Next step(s):");
                for step in &reopened.next_steps {
                    println!("  {step}");
                }
            }
        }
        return Ok(());
    }
    if args.approve {
        let id = args
            .intent
            .as_deref()
            .ok_or_else(|| invalid("Name the exact review before --approve"))?;
        let mut accepted = BTreeMap::new();
        for value in &args.accept_finding {
            let (finding, rationale) = value
                .split_once('=')
                .ok_or_else(|| invalid("Use --accept-finding F<number>=<rationale>"))?;
            if rationale.trim().is_empty()
                || accepted
                    .insert(finding.to_string(), rationale.trim().to_string())
                    .is_some()
            {
                return Err(invalid(
                    "Finding acceptance requires a nonempty rationale and no duplicates",
                ));
            }
        }
        let store = IdentityStore::open_default_existing().map_err(invalid)?;
        let identity = match &args.identity {
            Some(name) => store.load_by_name(name).map_err(invalid)?,
            None => store
                .get_default()
                .map_err(invalid)?
                .ok_or_else(|| invalid("Select an existing local identity with --identity"))?,
        };
        let detail = workflow::get(&repo, id)?;
        let result = workflow::approve(
            &repo,
            &workflow::ReviewApprovalRequest {
                review: id.to_string(),
                identity: identity.name.clone(),
                confirm: true,
                expected_subject: detail.subject.urn().map_err(CliError::Repository)?,
                expected_review_source_hash: detail.source_hash,
                accepted_findings: accepted,
            },
            &store,
        )?;
        if args.json {
            println!("{}", serde_json::to_string_pretty(&json!({"status":"approved", "result":result, "automatic_recording":false, "insertion":false, "push":false})).map_err(invalid)?);
        } else {
            println!("Approved {}\nAttestation: {}\nCompleted: {}\nRecording follows the normal workflow. No insert or push.", result.review, result.approval, result.completed.join(", "));
        }
        return Ok(());
    }
    let plan = workflow::prepare(
        &repo,
        &workflow::SourceReviewRequest {
            source: args
                .source
                .clone()
                .ok_or_else(|| invalid("Supply --source <intent>"))?,
            change: args.change.clone(),
            findings: incremental::input(args.findings.as_deref(), 1024 * 1024)?,
            fresh: args.fresh,
        },
    )?;
    if args.dry_run {
        println!("{}", serde_json::to_string_pretty(&plan).map_err(invalid)?);
    } else {
        let opened = workflow::open(&repo, &plan.subject)?;
        if let Some(existing) = &plan.existing_review {
            if args.json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&json!({
                        "status": existing.status,
                        "review": opened,
                        "existing_review": existing,
                        "reused": true,
                        "currently_applicable": existing.currently_applicable,
                        "human_approval": false,
                        "insertion": false,
                        "push": false
                    }))
                    .map_err(invalid)?
                );
            } else {
                println!(
                    "Retained review: {} ({})\nFile: .vault/{}\nSource: {}\nSelection: {} ({})\nSignature verified: {}\nCurrently applicable: {}",
                    opened.intent,
                    existing.status,
                    opened.path,
                    plan.subject.work[0].key,
                    existing.selection_kind,
                    existing.selection_value.as_deref().unwrap_or(&existing.view),
                    existing.signature_verified,
                    existing.currently_applicable
                );
                if existing.status == "done" && !existing.currently_applicable {
                    println!(
                        "Recorded content has drifted since {} was signed; start a fresh review without rewriting history:\n  atomic review publish --source {} --fresh",
                        opened.intent, plan.subject.work[0].key
                    );
                }
            }
        } else if args.json {
            println!("{}", serde_json::to_string_pretty(&json!({"status":"in_progress", "review":opened, "human_approval":false, "insertion":false, "push":false})).map_err(invalid)?);
        } else {
            println!("Review intent: {}\nFile: .vault/{}\nSource: {}\nJudge each original criterion, then a human can approve:\n  atomic review publish {} --approve [--identity <name>]", opened.intent, opened.path, plan.subject.work[0].key, opened.intent);
        }
    }
    Ok(())
}

fn inspect() -> CliResult<()> {
    let root = find_repository_root()?;
    let repo = Repository::open_readonly(&root).map_err(CliError::Repository)?;
    let results = workflow::inspect(&repo)?;
    println!(
        "{}",
        serde_json::to_string_pretty(&results).map_err(invalid)?
    );
    Ok(())
}
