use std::collections::BTreeSet;

use libatomic::proto::{CallerClass as Caller, ExecutionScope as Scope, RpcEffect as Effect};

use super::{Checks, Options};

const RETIRED_FIELDS: &[(&str, &[u32])] = &[
    ("StatusRequest", &[2]),
    ("ResolveRepositoryResponse", &[2]),
    ("MaterializeRequest", &[2, 3]),
    ("GetFileStatesRequest", &[2, 3]),
    ("GetChangesRequest", &[2, 3]),
    ("SubmitChangeRequest", &[3, 4, 5]),
    ("PublishProvenanceRequest", &[3, 4, 6]),
    ("DiffRequest", &[2]),
    ("RestoreRequest", &[5]),
    ("InsertChangesRequest", &[3, 8, 10, 11]),
    ("InsertChangesResponse", &[2]),
    ("UnrecordRequest", &[3]),
    ("UnrecordResponse", &[2]),
    ("ApplyStashRequest", &[4]),
    ("CreateViewRequest", &[5, 7]),
    ("ImportFromGitRequest", &[7]),
    ("ImportFromGitResponse", &[3]),
    ("ExportProvenanceRequest", &[2, 4]),
    ("ExportProvenanceResponse", &[2]),
];

const REVIEW_READS: &[&str] = &[
    "GenerateReview",
    "RenderReview",
    "PrepareSourceReview",
    "FindSourceReviews",
    "GetReview",
    "InspectReviews",
];
const REVIEW_WRITES: &[&str] = &["OpenReview", "ApproveReview", "CancelReviewJob"];

pub(super) fn check(checks: &mut Checks<'_>) {
    checks.enum_value("ContractVersion", "CONTRACT_VERSION_2", 2);
    checks.enum_value("ContractVersion", "CONTRACT_VERSION_3", 3);
    for (name, number) in [("execution_scope", 51001), ("required_capability", 51002)] {
        checks.require(
            checks
                .pool
                .get_extension_by_name(&format!("atomic.{name}"))
                .is_some_and(|ext| ext.number() == number),
            format!("{name}: original extension number {number} changed"),
        );
    }
    for (name, numbers) in RETIRED_FIELDS {
        if let Some(message) = checks.message(name) {
            for number in *numbers {
                checks.require(
                    message.get_field(*number).is_none()
                        && message
                            .reserved_ranges()
                            .any(|range| range.contains(number)),
                    format!("{name}: retired field {number} not reserved"),
                );
            }
        }
    }
    for (message, name, kind) in [
        ("SubmitChangeRequest", "expected_snapshot", "ViewSnapshot"),
        ("GenerateReviewResponse", "report", "VersionedBytes"),
        ("OpenReviewRequest", "subject", "VersionedBytes"),
        ("InsertChangesRequest", "expected_snapshot", "ViewSnapshot"),
        ("PublishProvenanceRequest", "turn", "SessionTurn"),
        ("ResolveRepositoryResponse", "workspace", "WorkspaceInfo"),
        ("SandboxOpened", "repository", "RepositoryRef"),
        ("SandboxOpened", "target", "ViewRef"),
        ("SandboxOpened", "snapshot", "ViewSnapshot"),
        ("SandboxSkeleton", "snapshot", "ViewSnapshot"),
        ("SandboxSlice", "snapshot", "ViewSnapshot"),
        ("UpdateVaultEntityRequest", "expected", "ExpectedState"),
    ] {
        checks.field(message, name, kind);
    }
    for name in [
        "confirm",
        "identity",
        "expected_subject",
        "expected_review_source_hash",
    ] {
        checks.named_field("ApproveReviewRequest", name);
    }
    checks.named_field("UpdateTurnRequest", "expected_generation");
    checks.named_field("PublishProvenanceRequest", "expected_generation");
    checks.named_field("ImportFromGitRequest", "destination_path");
    for ((service, _), method) in checks.methods.clone() {
        if service == "VaultService" {
            checks.field(method.input().name(), "view", "ViewRef");
        }
    }
    for name in [
        "InitVaultRequest",
        "SyncVaultRequest",
        "CreateVaultEntityRequest",
        "DeleteVaultEntityRequest",
        "LinkVaultEntitiesRequest",
    ] {
        checks.field(name, "expected_snapshot", "ViewSnapshot");
    }
    let expected: BTreeSet<&str> = REVIEW_READS.iter().chain(REVIEW_WRITES).copied().collect();
    let actual: BTreeSet<_> = checks
        .methods
        .keys()
        .filter(|(service, _)| service == "ReviewService")
        .map(|(_, name)| name.as_str())
        .collect();
    let complete = actual == expected;
    checks.require(
        complete,
        "ReviewService differs from complete CLI operation surface",
    );
    for name in REVIEW_READS {
        if let Some(method) = checks.method("ReviewService", name) {
            checks.require(
                Options::of(&method).effects == BTreeSet::from([Effect::RepositoryRead as i32]),
                format!("ReviewService.{name}: review read has effects"),
            );
        }
    }
    for name in REVIEW_WRITES {
        if let Some(method) = checks.method("ReviewService", name) {
            let options = Options::of(&method);
            if *name == "OpenReview" {
                checks.require(
                    options.scope == Scope::Both as i32,
                    "ReviewService.OpenReview: the workflow's open must be reachable in a sandbox",
                );
                checks.require(
                    options.callers.contains(&(Caller::Sandbox as i32)),
                    "ReviewService.OpenReview: sandbox callers excluded",
                );
                checks.require(
                    options.effects == BTreeSet::from([Effect::RepositoryWrite as i32]),
                    "ReviewService.OpenReview: effects must stay vault-side",
                );
                checks.require(
                    options.capabilities.contains("vault.write"),
                    "ReviewService.OpenReview: missing vault.write capability",
                );
            } else {
                checks.require(options.scope == Scope::Local as i32 && options.callers == BTreeSet::from([Caller::Local as i32]),
                    format!("ReviewService.{name}: host credential/filesystem operation is not LOCAL-only"));
            }
        }
    }
    checks.require(
        !checks
            .methods
            .contains_key(&("TriageService".into(), "GenerateTriageReview".into())),
        "Legacy review RPC must be replaced, not duplicated",
    );
    for name in [
        "GenerateTriageReviewRequest",
        "GenerateTriageReviewResponse",
    ] {
        checks.require(
            checks
                .pool
                .get_message_by_name(&format!("atomic.{name}"))
                .is_none(),
            format!("Retired triage report message {name} remains exposed"),
        );
    }
    for (service, methods) in [
        (
            "ViewService",
            &["CreateView", "DeleteView", "SetViewScope"][..],
        ),
        (
            "RepositoryMutationService",
            &["InsertChanges", "Unrecord"][..],
        ),
        ("ProvenanceService", &["ForkSession"][..]),
        ("TriageService", &["ListTriageCandidates"][..]),
        ("ReviewService", REVIEW_READS),
        ("MaintenanceService", &["CheckRepository"][..]),
    ] {
        for name in methods {
            if let Some(method) = checks.method(service, name) {
                checks.require(
                    Options::of(&method).scope == Scope::Both as i32,
                    format!("{service}.{name}: repository-only operation is not BOTH"),
                );
            }
        }
    }
}
