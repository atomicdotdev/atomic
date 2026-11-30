//! Publish directive review work, then explicitly approve it with a local identity.
//! Legacy evaluation/import routes remain explicit compatibility actions.
mod legacy_cancel;

use std::{fs, io::Read, path::PathBuf};

use atomic_canonical::review_decision::{self, Disposition, ReviewDecision, ReviewEvaluation};
use atomic_identity::IdentityStore;
use atomic_repository::{PublicationGateConfig, Repository};
use clap::Args;
use serde_json::json;

use super::incremental::{self, IncrementalArgs};
use crate::commands::triage::publication_review::{Action as Advanced, PublicationReviewCommand};
use crate::{
    commands::{find_repository_root, Command},
    error::{CliError, CliResult},
};

fn invalid(message: impl std::fmt::Display) -> CliError {
    CliError::InvalidArgument {
        message: message.to_string(),
    }
}

#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub(super) struct PublishArgs {
    /// Exact review intent to approve. Never inferred from the current view.
    #[arg(value_name = "INTENT", requires = "approve", conflicts_with_all = ["from", "to", "view", "change", "findings", "evaluation", "cancel", "dry_run", "html"])]
    intent: Option<String>,
    /// Explicitly approve this review and complete all its linked work together.
    /// Records pending vault-only updates and syncs the vault; refuses non-vault
    /// changes. Does not insert or push.
    #[arg(long, requires = "intent")]
    approve: bool,
    /// Additional high/critical finding acceptance, e.g. F2="reason to proceed".
    /// Repeat once per finding. --yes never supplies risk acceptance.
    #[arg(long, value_name = "FINDING=RATIONALE", requires = "approve")]
    accept_finding: Vec<String>,
    /// Publish a review work item for one recorded change.
    #[arg(long, conflicts_with_all = ["from", "to", "view", "cancel", "evaluation"])]
    change: Option<String>,
    /// Exact-scope observations previously prepared by the inspecting agent.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["from", "to", "view", "cancel", "evaluation"])]
    findings: Option<PathBuf>,
    /// Proposed draft/source; paired with --to.
    #[arg(long,requires="to",conflicts_with_all=["view","cancel"])]
    from: Option<String>,
    /// Shared destination/base. Measurements use this view as before.
    #[arg(long, conflicts_with = "cancel")]
    to: Option<String>,
    /// Publish a review of one entire recorded view (not a collection).
    #[arg(long,conflicts_with_all=["from","cancel"])]
    view: Option<String>,
    /// Compatibility route: retain an explicit legacy JSON evaluation.
    #[arg(long, value_name = "FILE", conflicts_with = "cancel")]
    evaluation: Option<PathBuf>,
    /// Existing local signing identity; no credentials or agents are created.
    #[arg(long, conflicts_with = "cancel")]
    identity: Option<String>,
    /// Existing decision(s) explicitly superseded by this new attestation.
    #[arg(long, conflicts_with_all = ["cancel", "approve"])]
    supersedes: Vec<String>,
    /// Preview the pinned subject and directive review template without storing.
    #[arg(long,conflicts_with_all=["cancel","html"])]
    dry_run: bool,
    /// Legacy evaluation confirmation; never supplies finding acceptance.
    #[arg(long)]
    yes: bool,
    #[arg(long, conflicts_with = "html")]
    json: bool,
    /// Open an offline viewer containing the attested report and acceptance links.
    #[arg(long, conflicts_with = "cancel")]
    html: bool,
    #[arg(long, requires = "html")]
    no_open: bool,
    #[arg(short, long, requires = "html", value_name = "FILE")]
    output: Option<PathBuf>,
    /// Cleanup only: cancel a retained job from the former agent publisher.
    #[arg(long)]
    cancel: Option<String>,
    #[command(subcommand)]
    advanced: Option<Advanced>,
}

pub(super) fn run(args: &PublishArgs) -> CliResult<()> {
    // Keep explicit legacy evaluation/import routes readable during migration;
    // ordinary publish now opens work, never signs an implicit approval.
    if args.advanced.is_some() || args.cancel.is_some() || args.evaluation.is_some() {
        return legacy_run(args);
    }
    let root = find_repository_root()?;
    let repo = if args.dry_run {
        Repository::open_readonly(&root)
    } else {
        Repository::open(&root)
    }
    .map_err(CliError::Repository)?;
    let _boundary = if args.dry_run {
        None
    } else {
        Some(
            repo.lock_review_publication()
                .map_err(CliError::Repository)?,
        )
    };
    if args.approve {
        let id = args
            .intent
            .as_deref()
            .ok_or_else(|| invalid("Supply the exact review intent before --approve"))?;
        let subject = repo
            .review_intent_subject(id)
            .map_err(CliError::Repository)?;
        let mut accepted = std::collections::BTreeMap::new();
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
                    "Finding acceptance requires a nonempty rationale and no duplicate finding",
                ));
            }
        }
        for finding in subject.priority_findings() {
            eprintln!(
                "Additional approval: F{} [{}] {}",
                finding["number"],
                finding["finding"]["severity"].as_str().unwrap_or("unknown"),
                finding["finding"]["summary"].as_str().unwrap_or("")
            );
        }
        let store = IdentityStore::open_default_existing().map_err(invalid)?;
        let identity = match &args.identity {
            Some(name) => store.load_by_name(name).map_err(invalid)?,
            None => store
                .get_default()
                .map_err(invalid)?
                .ok_or_else(|| invalid("Select an existing local identity with --identity"))?,
        };
        let pair = store.load_keypair(&identity.id, None).map_err(invalid)?;
        eprintln!("Approve review {id} as {}; completes this review and {} linked intent(s), records vault-only updates and syncs the vault. Non-vault changes block approval. No insert or push.", identity.name, subject.work.len());
        let result = repo
            .publish_review_approval(id, &identity, &pair, &accepted)
            .map_err(CliError::Repository)?;
        if args.json {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &json!({"status":"approved", "result":result, "vault_recorded":true, "vault_synced":true, "insertion":false, "push":false})
                )
                .map_err(invalid)?
            );
        } else {
            println!(
                "Approved {}\nAttestation: {}\nCompleted: {}\nVault updates recorded and synced. No insert or push.",
                result.review,
                result.approval,
                result.completed.join(", ")
            );
        }
        return Ok(());
    }
    if args.identity.is_some() || !args.supersedes.is_empty() {
        return Err(invalid("Opening review work does not sign approval; use publish <intent:id> --approve --identity <name>"));
    }
    if args.html {
        return Err(invalid("Use atomic review --html to inspect evidence; publish creates a directive Markdown review intent"));
    }
    let report = incremental::resolve(
        &repo,
        &IncrementalArgs {
            view: args.view.clone(),
            from: args.from.clone(),
            to: args.to.clone(),
            change: args.change.clone(),
            findings: args.findings.clone(),
            ..Default::default()
        },
    )?;
    let value = review_decision::normalize_report(serde_json::to_value(&report).map_err(invalid)?);
    let subject = repo
        .prepare_review_subject(value)
        .map_err(CliError::Repository)?;
    if args.dry_run {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "schema":"atomic.review-workflow-plan.v1", "subject":subject,
                "template":subject.markdown("REVIEW").map_err(CliError::Repository)?,
                "human_approval":false, "insertion":false, "push":false,
            }))
            .map_err(invalid)?
        );
        return Ok(());
    }
    let opened = repo
        .open_review_intent(&subject)
        .map_err(CliError::Repository)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&json!({"status":"in_progress", "review":opened, "human_approval":false, "insertion":false, "push":false})).map_err(invalid)?);
    } else {
        println!("Review intent: {}\nFile: .vault/{}\nLinked work: {}\nFill the evidence tasks and criteria, then a human can approve:\n  atomic review publish {} --approve [--identity <name>]",
            opened.intent, opened.path, opened.linked_intents.join(", "), opened.intent);
    }
    Ok(())
}

fn legacy_run(args: &PublishArgs) -> CliResult<()> {
    if let Some(action) = &args.advanced {
        if matches!(action, Advanced::Inspect) {
            return inspect();
        }
        return PublicationReviewCommand {
            action: action.clone(),
        }
        .run();
    }
    let root = find_repository_root()?;
    let repo = if args.dry_run {
        Repository::open_readonly(&root)
    } else {
        Repository::open(&root)
    }
    .map_err(CliError::Repository)?;
    if let Some(id) = &args.cancel {
        return legacy_cancel::cancel(&repo, id, args.json);
    }
    let _boundary = if args.dry_run {
        None
    } else {
        Some(
            repo.lock_review_publication()
                .map_err(CliError::Repository)?,
        )
    };
    let source = args
        .from
        .as_deref()
        .or(args.view.as_deref())
        .unwrap_or(repo.current_view());
    let target = args
        .to
        .clone()
        .or_else(|| repo.get_view_info(source).ok()?.parent_name)
        .ok_or_else(|| {
            invalid("Supply --from <draft> --to <shared>; no destination was inferred")
        })?;
    let report = incremental::resolve(
        &repo,
        &IncrementalArgs {
            from: Some(source.into()),
            to: Some(target.clone()),
            ..Default::default()
        },
    )?;
    let mut value =
        review_decision::normalize_report(serde_json::to_value(&report).map_err(invalid)?);
    let scope = repo
        .review_decision_scope(source, &target, &value)
        .map_err(CliError::Repository)?;
    let gate = repo
        .review_decision_preflight(&scope)
        .map_err(CliError::Repository)?;
    value["publication_gate"] = json!({"allowed":gate.allowed(),"checked":gate.checked,"managed_changes":gate.managed_changes,"blocks":gate.blocks.iter().map(ToString::to_string).collect::<Vec<_>>(),"limitations":gate.limitations,"retrospective_reviews":gate.retrospective_reviews.iter().map(|review|json!({"change":review.change,"session":review.session,"review_hash":review.review_hash})).collect::<Vec<_>>()});
    let issues = review_decision::issues(&value).map_err(invalid)?;
    let hash = review_decision::report_hash(&value);
    if args.dry_run {
        println!("{}",serde_json::to_string_pretty(&json!({"schema":"atomic.review-publication-plan.v1","source":scope.source,"target":scope.target,"scope":scope,"scope_hash":scope.hash(),"report_hash":hash,"readiness":if issues.is_empty(){Disposition::Ready}else{Disposition::NotReady},"issues":issues,"evaluation_template":ReviewEvaluation::template(&scope,&value,&issues),"report":value,"execution":"native semantic/audit review only; no agent, model or credential creation","insertion":false,"push":false})).map_err(invalid)?);
        return Ok(());
    }
    let file=args.evaluation.as_ref().ok_or_else(||invalid("Supply --evaluation FILE after inspecting --dry-run --json and filling its exact evaluation_template. --yes does not evaluate or accept degradation."))?;
    let mut bytes = Vec::new();
    fs::File::open(file)?
        .take((review_decision::MAX_BYTES + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > review_decision::MAX_BYTES {
        return Err(invalid(
            "Evaluation exceeds its explicit byte budget; nothing was truncated",
        ));
    }
    let admitted = atomic_canonical::jcs::admit_document(&bytes).map_err(invalid)?;
    let evaluation: ReviewEvaluation = serde_json::from_value(
        admitted
            .get("evaluation_template")
            .unwrap_or(&admitted)
            .clone(),
    )
    .map_err(invalid)?;
    evaluation
        .validate(&scope, &value, &issues)
        .map_err(invalid)?;
    let store = IdentityStore::open_default_existing().map_err(invalid)?;
    let identity = match &args.identity {
        Some(name) => store.load_by_name(name).map_err(invalid)?,
        None => store
            .get_default()
            .map_err(invalid)?
            .ok_or_else(|| invalid("Select an existing review signing identity with --identity"))?,
    };
    let signer = atomic_canonical::did::did_for_public_key(&identity.public_key);
    let config = PublicationGateConfig::from_repo(&repo).map_err(CliError::Repository)?;
    if config
        .trust
        .evaluate(&signer, config.repository_identity.as_deref())
        != atomic_config::SignerTrust::Trusted
    {
        return Err(invalid("The selected signer is not trusted by repository policy. No identity, delegation or trust grant was created."));
    }
    let disposition = evaluation.insertion_disposition();
    eprintln!("Native review {} -> {}\nEvidence readiness: {:?}; explicit insertion disposition: {:?}\n{} outstanding issue(s), signer {}. The attestation retains every issue and rationale; it is not independent or clean-code approval.",source,target,if issues.is_empty(){Disposition::Ready}else{Disposition::NotReady},disposition,issues.len(),signer);
    if !args.yes && !dialoguer::Confirm::new().with_prompt("Attest and retain this exact evaluated scope and its stated risks? No insert or push").default(false).interact().map_err(invalid)? {return Err(invalid("Native review publication cancelled; nothing was signed or stored"));}
    let existing = repo
        .native_review_decisions()
        .map_err(CliError::Repository)?
        .into_iter()
        .find(|old| {
            old.scope == scope
                && old.report_hash == hash
                && old.evaluation == evaluation
                && old.attributed_to == signer
                && (args.supersedes.is_empty() || old.supersedes == args.supersedes)
        });
    let decision = if let Some(existing) = existing {
        repo.inspect_review_decision(&existing)
            .map_err(CliError::Repository)?;
        existing
    } else {
        let decision = ReviewDecision {
            schema: review_decision::SCHEMA.into(),
            reviewed_at: chrono::Utc::now().to_rfc3339(),
            scope,
            report_hash: hash,
            report: value,
            readiness: if issues.is_empty() {
                Disposition::Ready
            } else {
                Disposition::NotReady
            },
            issues,
            evaluation,
            independent_approval: false,
            attributed_to: signer,
            public_key: identity.public_key.to_base32(),
            supersedes: args.supersedes.clone(),
            content_hash: None,
            proof: None,
        };
        let pair = store.load_keypair(&identity.id, None).map_err(invalid)?;
        let signed = atomic_canonical::proof::attest_value(decision.value(), &identity, &pair);
        ReviewDecision::parse(&serde_json::to_vec(&signed).map_err(invalid)?).map_err(invalid)?
    };
    let evidence = repo
        .record_review_decision(&decision)
        .map_err(CliError::Repository)?;
    eprintln!(
        "Retained attested review {} (report {}). No insert or push performed.",
        evidence.decision, evidence.report_hash
    );
    if args.html {
        let html = super::html::render_published(&repo, &report, &decision)?;
        return present_html(&html, args);
    }
    if args.json {
        println!("{}",serde_json::to_string_pretty(&json!({"status":"attested","review":evidence,"vault_path":format!("review-decisions/{}/review.md",decision.artifact_hash()),"scope":decision.scope,"document":decision,"insertion":false,"push":false,"agent_execution":false})).map_err(invalid)?);
    } else {
        println!("Attested native review {}\nReport: {}\nEvidence readiness: {:?}\nInsertion disposition: {:?}\nAccepted degradation entries: {}\nNo agent/model, automatic insertion, or push.",evidence.decision,evidence.report_hash,evidence.readiness,evidence.disposition,evidence.accepted_degradations);
        if evidence.disposition != Disposition::NotReady {
            println!("Insert the same source/target using atomic insert view {} --to {}; the retained decision is revalidated at that boundary.",shell_quote(source),shell_quote(&target));
        }
    }
    Ok(())
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn present_html(html: &str, args: &PublishArgs) -> CliResult<()> {
    if let Some(path) = &args.output {
        fs::write(path, html)?;
        if !args.no_open {
            open::that(path).map_err(invalid)?;
        }
    } else if args.no_open {
        println!("{html}");
    } else {
        let file = tempfile::Builder::new()
            .prefix("atomic-attested-review-")
            .suffix(".html")
            .tempfile()?;
        fs::write(file.path(), html)?;
        let (_file, path) = file.keep().map_err(invalid)?;
        open::that(path).map_err(invalid)?;
    }
    Ok(())
}

fn inspect() -> CliResult<()> {
    let root = find_repository_root()?;
    let repo = Repository::open_readonly(&root).map_err(CliError::Repository)?;
    let mut results = Vec::new();
    for approval in repo
        .review_workflow_approvals()
        .map_err(CliError::Repository)?
    {
        results.push(json!({"kind":"review_intent_approval","document":approval,"signature_verified":true,"independent_approval":false}));
    }
    for decision in repo
        .native_review_decisions()
        .map_err(CliError::Repository)?
    {
        let validation = match repo.inspect_review_decision(&decision) {
            Ok(evidence) => json!({"currently_applicable":true,"evidence":evidence}),
            Err(error) => json!({"currently_applicable":false,"error":error.to_string()}),
        };
        results.push(json!({"kind":"native_review_decision","review":decision.artifact_hash(),"document":decision,"validation":validation}));
    }
    let keys = atomic_repository::repository::provenance_gate::local_did_key_provider(&repo);
    let config = PublicationGateConfig::from_repo(&repo).map_err(CliError::Repository)?;
    for review in repo.publication_reviews().map_err(CliError::Repository)? {
        let validation = match repo.validate_publication_review(&review, &config, &keys) {
            Ok(value) => serde_json::to_value(value).map_err(invalid)?,
            Err(error) => json!({"conforms":false,"error":error.to_string()}),
        };
        results.push(json!({"kind":"retrospective_publication_review","review":review.artifact_hash(),"subject":review.subject,"document":review,"validation":validation}));
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&results).map_err(invalid)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use atomic_repository::{IntentCreateOptions, IntentUpdateOptions};

    #[test]
    fn actual_view_report_maps_multiple_work_intents_into_the_directive_template() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        repo.init_vault().unwrap();
        std::fs::write(dir.path().join("lib.rs"), "pub fn value() -> u8 { 1 }\n").unwrap();
        repo.add(
            repo.require_working_copy_id().unwrap(),
            "lib.rs",
            atomic_repository::tracking::TrackingOptions::default(),
        )
        .unwrap();
        repo.record(
            repo.require_working_copy_id().unwrap(),
            atomic_core::change::ChangeHeader::new("view review fixture"),
            atomic_repository::record::RecordOptions::new()
                .with_all(true)
                .save_to_store(true)
                .apply_after_record(true)
                .enrich_kg(false),
        )
        .unwrap();
        for kind in ["feature", "bug"] {
            let created = repo
                .vault_intent_create(IntentCreateOptions {
                    title: format!("Ready {kind}"),
                    priority: None,
                    assignee: None,
                    labels: vec![],
                    session_id: None,
                    turn_id: None,
                    kind: Some(kind.into()),
                })
                .unwrap();
            repo.vault_intent_update(&created.id, IntentUpdateOptions {
                status: Some("needs-review".into()), force: true,
                content: Some(format!(":::why\nA {kind} requirement.\n:::\n:::acceptance-criterion{{#{}-ac-1 status=met verifiedBy=fixture evidence=observed}}\nThe value is one.\n:::\n:::task{{#{}-task-1 status=done criteria={}-ac-1}}\nImplement the value.\n:::\n", created.uid, created.uid, created.uid)),
                ..Default::default()
            }).unwrap();
        }
        let report = incremental::resolve(
            &repo,
            &IncrementalArgs {
                view: Some(repo.current_view().into()),
                ..Default::default()
            },
        )
        .unwrap();
        let subject = repo
            .prepare_review_subject(review_decision::normalize_report(
                serde_json::to_value(report).unwrap(),
            ))
            .unwrap();
        assert_eq!(subject.work.len(), 2);
        let opened = repo.open_review_intent(&subject).unwrap();
        let node = atomic_repository::intent_bridge::lift(
            &atomic_repository::intent_bridge::read_intent(&repo, &opened.intent).unwrap(),
        )
        .unwrap();
        assert_eq!(
            node.depends_on
                .iter()
                .filter(|r| r.edge == "reviews")
                .count(),
            2
        );
        assert!(node.why.is_none());
        assert!(node
            .has_acceptance_criterion
            .iter()
            .any(|ac| ac.text.contains("The value is one.")));
        assert!(node.has_task.iter().any(|t| t.text.contains("anti_slop")));
    }
}
