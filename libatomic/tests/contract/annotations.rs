use std::collections::BTreeSet;

use libatomic::proto::{CallerClass as Caller, ExecutionScope as Scope, RpcEffect as Effect};

use super::{has_message, Checks, Options};

// Deliberately independent of the runtime allowlist: a newly exposed sandbox
// method must be explicitly reviewed here, not silently accepted by both.
const SANDBOX_METHODS: &[(&str, &[&str])] = &[
    ("DaemonService", &["Health", "GetCapabilities"]),
    (
        "SandboxService",
        &[
            "Materialize",
            "GetFileStates",
            "GetChanges",
            "SubmitChange",
            "PublishProvenance",
            "SubmitAttestation",
            "AllocateIntentKeys",
        ],
    ),
    (
        "ProvenanceService",
        &[
            "ReserveTurn",
            "AppendEnvelopes",
            "PrepareCheckpoint",
            "LoadFrozenEnvelopes",
            "BindCheckpointHash",
            "AcknowledgeCheckpoint",
            "UpdateTurn",
            "GetTurn",
            "GetSession",
            "GetProvenance",
            "ExportProvenance",
        ],
    ),
    (
        "VaultService",
        &[
            "InitVault",
            "GetVaultEntry",
            "ListVaultEntries",
            "GetVaultContext",
            "CreateVaultEntity",
            "UpdateVaultEntity",
            "DeleteVaultEntity",
            "ValidateVaultEntity",
            "LinkVaultEntities",
        ],
    ),
    (
        "AttestationService",
        &[
            "PrepareAttestation",
            "RecordAttestation",
            "VerifyAttestation",
            "ListAttestations",
        ],
    ),
    ("KnowledgeService", &["QueryGraph"]),
    (
        "ReviewService",
        &[
            "PrepareSourceReview",
            "FindSourceReviews",
            "OpenReview",
            "RenderReview",
            "GenerateReview",
            "GetReview",
        ],
    ),
];

const MUTATION_PERMISSIONS: &[&str] = &[
    "sandbox.submit",
    "agent.checkpoint",
    "view.create",
    "view.switch",
    "view.delete",
    "view.promote",
    "reactor.publish",
    "reactor.checkpoint",
];

pub(super) fn check(checks: &mut Checks<'_>) {
    let writes = BTreeSet::from([
        Effect::RepositoryWrite as i32,
        Effect::WorkspaceWrite as i32,
        Effect::DaemonWrite as i32,
    ]);
    let workspace = BTreeSet::from([Effect::WorkspaceRead as i32, Effect::WorkspaceWrite as i32]);
    let mut observed_sandbox = BTreeSet::new();
    for ((service, name), method) in checks.methods.clone() {
        let label = format!("{service}.{name}");
        let options = Options::of(&method);
        let negotiation =
            service == "DaemonService" && matches!(name.as_str(), "Health" | "GetCapabilities");
        let event_publish =
            service == "ReactorService" && matches!(name.as_str(), "Publish" | "PublishStream");
        checks.require(
            options.scope != Scope::Unspecified as i32,
            format!("{label}: missing scope"),
        );
        checks.require(
            !options.callers.is_empty() && !options.callers.contains(&(Caller::Unspecified as i32)),
            format!("{label}: missing caller allowlist"),
        );
        checks.require(
            !options.effects.is_empty() && !options.effects.contains(&(Effect::Unspecified as i32)),
            format!("{label}: missing effects"),
        );
        checks.require(
            options.capabilities.is_empty() == negotiation,
            format!("{label}: incorrect negotiation capability exception"),
        );
        if options.scope == Scope::Local as i32 {
            checks.require(
                options.callers == BTreeSet::from([Caller::Local as i32]),
                format!("{label}: LOCAL operation allows network callers"),
            );
        }
        if !options.effects.is_disjoint(&workspace) {
            checks.require(
                options.scope == Scope::Local as i32,
                format!("{label}: workspace effects outside LOCAL"),
            );
            checks.require(
                !options.callers.contains(&(Caller::Sandbox as i32)),
                format!("{label}: sandbox host filesystem access"),
            );
        }
        let write_authority = options
            .capabilities
            .iter()
            .any(|cap| cap.ends_with(".write") || cap.ends_with(".admin"));
        if options.effects.is_disjoint(&writes) {
            checks.require(
                !write_authority,
                format!("{label}: read requires write/admin authority"),
            );
            checks.require(
                !has_message(&method.output(), "ResponseMeta", None),
                format!("{label}: read has mutation replay response"),
            );
        } else if !event_publish {
            checks.require(
                write_authority
                    || options
                        .capabilities
                        .iter()
                        .any(|cap| MUTATION_PERMISSIONS.contains(&cap.as_str())),
                format!("{label}: mutation authorized by read-only capabilities"),
            );
            checks.require(
                has_message(&method.input(), "RequestMeta", None),
                format!("{label}: mutation missing request metadata"),
            );
            checks.require(
                has_message(&method.output(), "ResponseMeta", Some(100)),
                format!("{label}: mutation missing response echo"),
            );
        }
        if options.callers.contains(&(Caller::Sandbox as i32)) {
            observed_sandbox.insert((service.clone(), name.clone()));
            checks.require(
                !options.capabilities.iter().any(|cap| {
                    [
                        "repository.write",
                        "repository.read",
                        "sandbox.admin",
                        "daemon.admin",
                        "view.create",
                        "view.promote",
                    ]
                    .contains(&cap.as_str())
                }),
                format!("{label}: sandbox receives broad authority"),
            );
            checks.require(
                options.effects.is_disjoint(&workspace)
                    && !options.effects.contains(&(Effect::DaemonWrite as i32)),
                format!("{label}: sandbox mutates host/daemon state"),
            );
        }
        if options.effects.contains(&(Effect::WorkspaceWrite as i32)) {
            checks.require(
                options.capabilities.contains("working-copy.write"),
                format!("{label}: workspace write lacks workspace permission"),
            );
        }
    }
    let expected: BTreeSet<_> = SANDBOX_METHODS
        .iter()
        .flat_map(|(service, methods)| {
            methods
                .iter()
                .map(|method| (service.to_string(), method.to_string()))
        })
        .collect();
    checks.require(observed_sandbox == expected,
        format!("Sandbox method allowlist differs from reviewed contract: actual={observed_sandbox:?}, expected={expected:?}"));

    if let Some(method) = checks.method("SandboxService", "SubmitAttestation") {
        let options = Options::of(&method);
        checks.require(
            options.capabilities == BTreeSet::from(["attestation.write".into()]),
            "SandboxService.SubmitAttestation: requires exactly attestation.write",
        );
        checks.require(
            options.scope == Scope::Both as i32,
            "SandboxService.SubmitAttestation: requires BOTH scope",
        );
        checks.require(
            options.callers
                == BTreeSet::from([
                    Caller::Local as i32,
                    Caller::RemoteIdentity as i32,
                    Caller::Sandbox as i32,
                ]),
            "SandboxService.SubmitAttestation: caller allowlist differs from reviewed contract",
        );
        checks.require(
            options.effects == BTreeSet::from([Effect::RepositoryWrite as i32]),
            "SandboxService.SubmitAttestation: requires repository-write effect only",
        );
    }
}
