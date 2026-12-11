//! The protobuf contract gate, run by cargo test/nextest and harness suite 50.
//! Checks declarations, not live endpoint authorization. Negative fixtures are
//! compiled in isolated directories; the canonical proto files are never edited.

mod contract;

use std::path::{Path, PathBuf};

use protox::prost_reflect::DescriptorPool;

const DECLARATIONS: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/atomic_declarations.bin"));

#[test]
fn current_contract_passes() {
    let pool = DescriptorPool::decode(DECLARATIONS).expect("embedded declarations decode");
    let failures = contract::check(&pool);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    let services: Vec<_> = pool
        .services()
        .filter(|service| service.package_name() == "atomic")
        .collect();
    let methods = services
        .iter()
        .map(|service| service.methods().len())
        .sum::<usize>();
    println!("Checked {methods} RPCs across {} services: caller/effect annotations, read/write capabilities, replay metadata, retired fields, routing and fencing: PASS", services.len());
}

fn copy_protos(source: &Path, target: &Path, files: &mut Vec<PathBuf>) {
    std::fs::create_dir_all(target).unwrap();
    for entry in std::fs::read_dir(source).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let destination = target.join(entry.file_name());
        if path.is_dir() {
            copy_protos(&path, &destination, files);
        } else if path.extension().is_some_and(|ext| ext == "proto") {
            std::fs::copy(&path, &destination).unwrap();
            files.push(destination);
        }
    }
}

fn fixture(change: impl FnOnce(&Path)) -> DescriptorPool {
    let temp = tempfile::tempdir().unwrap();
    let mut files = Vec::new();
    copy_protos(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("proto/atomic"),
        &temp.path().join("atomic"),
        &mut files,
    );
    change(temp.path());
    files.sort();
    let mut compiler = protox::Compiler::new([temp.path()]).unwrap();
    compiler
        .include_imports(true)
        .open_files(files)
        .expect("fixture must compile; rejection must come from the gate");
    compiler.descriptor_pool()
}

/// Replace exactly one occurrence after a declaration marker, refusing stale
/// fixtures so an upstream edit cannot accidentally turn a negative case green.
fn replace(root: &Path, file: &str, marker: &str, before: &str, after: &str) {
    let path = root.join(file);
    let source = std::fs::read_to_string(&path).unwrap();
    let start = source
        .find(marker)
        .unwrap_or_else(|| panic!("missing fixture marker {marker}"));
    let end = start + source[start..].find('}').expect("declaration ends");
    let block = &source[start..end];
    assert_eq!(
        block.matches(before).count(),
        1,
        "fixture must change one occurrence in {marker}: {before}"
    );
    let changed = block.replacen(before, after, 1);
    std::fs::write(
        path,
        format!("{}{}{}", &source[..start], changed, &source[end..]),
    )
    .unwrap();
}

fn rejected(pool: &DescriptorPool, expected: &str) {
    let failures = contract::check(pool);
    assert!(
        failures.iter().any(|failure| failure.contains(expected)),
        "expected rejection containing {expected:?}, got:\n{}",
        failures.join("\n")
    );
}

macro_rules! rejection {
    ($test:ident, $file:expr, $marker:expr, $before:expr, $after:expr, $expected:expr) => {
        #[test]
        fn $test() {
            let pool = fixture(|root| replace(root, $file, $marker, $before, $after));
            rejected(&pool, $expected);
        }
    };
}

const DAEMON_MESSAGES: &str = "atomic/services/daemon/daemon_messages.proto";
const DAEMON_SERVICE: &str = "atomic/services/daemon/daemon_service.proto";
const SANDBOX_SERVICE: &str = "atomic/services/sandbox/sandbox_service.proto";
const SUBMISSION: &str = "rpc SubmitAttestation(";
const QUERY_SERVICE: &str = "atomic/services/repository_query/repository_query_service.proto";
const REVIEW_SERVICE: &str = "atomic/services/review/review_service.proto";

#[test]
fn compiled_source_contract_passes() {
    let pool = fixture(|_| {});
    let failures = contract::check(&pool);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn empty_descriptor_cannot_pass_vacuously() {
    rejected(&DescriptorPool::new(), "contract has no Atomic RPCs");
}

#[test]
fn descriptors_without_extensions_are_rejected() {
    let pool = DescriptorPool::decode(libatomic::FILE_DESCRIPTOR_SET).unwrap();
    rejected(&pool, "missing scope");
    rejected(&pool, "missing caller allowlist");
}

// The #360 regression: both halves are independently required, including the
// fixed field number of the response echo.
rejection!(
    init_repository_requires_request_metadata,
    DAEMON_MESSAGES,
    "message InitRepositoryRequest",
    "RequestMeta meta = 2;",
    "",
    "DaemonService.InitRepository: mutation missing request metadata"
);
rejection!(
    init_repository_requires_response_metadata,
    DAEMON_MESSAGES,
    "message InitRepositoryResponse",
    "ResponseMeta meta = 100;",
    "",
    "DaemonService.InitRepository: mutation missing response echo"
);
rejection!(
    response_metadata_must_use_field_100,
    DAEMON_MESSAGES,
    "message InitRepositoryResponse",
    "ResponseMeta meta = 100;",
    "ResponseMeta meta = 99;",
    "mutation missing response echo"
);

rejection!(
    submission_requires_exact_capability,
    SANDBOX_SERVICE,
    SUBMISSION,
    "\"attestation.write\"",
    "\"provenance.write\"",
    "requires exactly attestation.write"
);
rejection!(
    submission_requires_both_scope,
    SANDBOX_SERVICE,
    SUBMISSION,
    "EXECUTION_SCOPE_BOTH",
    "EXECUTION_SCOPE_REMOTE",
    "requires BOTH scope"
);
rejection!(
    submission_requires_reviewed_callers,
    SANDBOX_SERVICE,
    SUBMISSION,
    "option (atomic.allowed_caller) = CALLER_CLASS_REMOTE_IDENTITY;",
    "",
    "caller allowlist differs"
);
rejection!(
    submission_cannot_gain_external_io,
    SANDBOX_SERVICE,
    SUBMISSION,
    "RPC_EFFECT_REPOSITORY_WRITE;",
    "RPC_EFFECT_REPOSITORY_WRITE;\noption (atomic.effect) = RPC_EFFECT_EXTERNAL_IO;",
    "requires repository-write effect only"
);

#[test]
fn unreviewed_sandbox_method_is_rejected() {
    let pool = fixture(|root| {
        let path = root.join(SANDBOX_SERVICE);
        let mut source = std::fs::read_to_string(&path).unwrap();
        let start = source.find(SUBMISSION).unwrap();
        let end = start + source[start..].find('}').unwrap() + 1;
        let extra = source[start..end].replace("SubmitAttestation(", "UnreviewedAttestation(");
        source.insert_str(end, &extra);
        std::fs::write(path, source).unwrap();
    });
    rejected(&pool, "Sandbox method allowlist differs");
}

rejection!(
    missing_scope_is_rejected,
    QUERY_SERVICE,
    "rpc Status(",
    "option (atomic.execution_scope) = EXECUTION_SCOPE_LOCAL;",
    "",
    "Status: missing scope"
);
rejection!(
    missing_callers_are_rejected,
    QUERY_SERVICE,
    "rpc Status(",
    "option (atomic.allowed_caller) = CALLER_CLASS_LOCAL;",
    "",
    "Status: missing caller allowlist"
);
rejection!(
    missing_effects_are_rejected,
    SANDBOX_SERVICE,
    SUBMISSION,
    "option (atomic.effect) = RPC_EFFECT_REPOSITORY_WRITE;",
    "",
    "SubmitAttestation: missing effects"
);
rejection!(
    unspecified_caller_is_rejected,
    QUERY_SERVICE,
    "rpc Status(",
    "CALLER_CLASS_LOCAL",
    "CALLER_CLASS_UNSPECIFIED",
    "Status: missing caller allowlist"
);
rejection!(
    negotiation_cannot_require_a_capability,
    DAEMON_SERVICE,
    "rpc Health(",
    "option (atomic.execution_scope)",
    "option (atomic.required_capability) = \"daemon.read\";\noption (atomic.execution_scope)",
    "incorrect negotiation capability exception"
);
rejection!(
    ordinary_method_requires_a_capability,
    SANDBOX_SERVICE,
    SUBMISSION,
    "option (atomic.required_capability) = \"attestation.write\";",
    "",
    "incorrect negotiation capability exception"
);
rejection!(
    local_method_cannot_allow_network_callers,
    QUERY_SERVICE,
    "rpc Status(",
    "CALLER_CLASS_LOCAL",
    "CALLER_CLASS_REMOTE_IDENTITY",
    "LOCAL operation allows network callers"
);
rejection!(
    workspace_effects_must_stay_local,
    QUERY_SERVICE,
    "rpc Status(",
    "EXECUTION_SCOPE_LOCAL",
    "EXECUTION_SCOPE_BOTH",
    "workspace effects outside LOCAL"
);
rejection!(
    read_cannot_require_write_authority,
    QUERY_SERVICE,
    "rpc Log(",
    "\"repository.read\"",
    "\"repository.write\"",
    "read requires write/admin authority"
);
rejection!(
    read_cannot_return_mutation_metadata,
    DAEMON_MESSAGES,
    "message ListRepositoriesResponse",
    "repeated RepositorySummary repositories = 1;",
    "repeated RepositorySummary repositories = 1;\nResponseMeta meta = 100;",
    "read has mutation replay response"
);
rejection!(
    mutation_cannot_use_only_read_authority,
    SANDBOX_SERVICE,
    SUBMISSION,
    "\"attestation.write\"",
    "\"attestation.read\"",
    "mutation authorized by read-only capabilities"
);
rejection!(
    sandbox_cannot_gain_broad_authority,
    SANDBOX_SERVICE,
    SUBMISSION,
    "\"attestation.write\"",
    "\"repository.write\"",
    "sandbox receives broad authority"
);
rejection!(
    sandbox_cannot_touch_host_filesystem,
    SANDBOX_SERVICE,
    SUBMISSION,
    "RPC_EFFECT_REPOSITORY_WRITE",
    "RPC_EFFECT_WORKSPACE_WRITE",
    "sandbox host filesystem access"
);
rejection!(
    sandbox_cannot_mutate_daemon,
    SANDBOX_SERVICE,
    SUBMISSION,
    "RPC_EFFECT_REPOSITORY_WRITE",
    "RPC_EFFECT_DAEMON_WRITE",
    "sandbox mutates host/daemon state"
);
rejection!(
    workspace_write_requires_its_permission,
    DAEMON_SERVICE,
    "rpc InitRepository(",
    "option (atomic.required_capability) = \"working-copy.write\";",
    "",
    "workspace write lacks workspace permission"
);

rejection!(
    retired_field_numbers_stay_reserved,
    "atomic/services/repository_query/repository_query_messages.proto",
    "message StatusRequest",
    "reserved 2;",
    "bool allow_reindex = 2;",
    "StatusRequest: retired field 2 not reserved"
);
rejection!(
    submit_change_requires_effective_snapshot,
    "atomic/services/sandbox/sandbox_messages.proto",
    "message SubmitChangeRequest",
    "ViewSnapshot expected_snapshot",
    "Hash expected_snapshot",
    "SubmitChangeRequest.expected_snapshot: missing ViewSnapshot"
);
rejection!(
    turn_update_requires_generation_fence,
    "atomic/services/provenance/provenance_messages.proto",
    "message UpdateTurnRequest",
    "uint64 expected_generation = 8;",
    "",
    "UpdateTurnRequest: missing expected_generation"
);
rejection!(
    vault_operations_require_view,
    "atomic/services/vault/vault_messages.proto",
    "message InitVaultRequest",
    "ViewRef view",
    "RepositoryRef view",
    "InitVaultRequest.view: missing ViewRef"
);
rejection!(
    review_report_remains_versioned,
    "atomic/services/review/review_messages.proto",
    "message GenerateReviewResponse",
    "VersionedBytes report",
    "bytes report",
    "GenerateReviewResponse.report: missing VersionedBytes"
);
rejection!(
    review_approval_requires_confirmation,
    "atomic/services/review/review_messages.proto",
    "message ApproveReviewRequest",
    "bool confirm = 7;",
    "",
    "ApproveReviewRequest: missing confirm"
);
rejection!(
    review_surface_cannot_silently_lose_a_method,
    REVIEW_SERVICE,
    "rpc InspectReviews(",
    "rpc InspectReviews(",
    "rpc RenamedInspectReviews(",
    "ReviewService differs from complete CLI operation surface"
);
rejection!(
    review_reads_cannot_gain_effects,
    REVIEW_SERVICE,
    "rpc GenerateReview(",
    "RPC_EFFECT_REPOSITORY_READ;",
    "RPC_EFFECT_REPOSITORY_READ;\noption (atomic.effect) = RPC_EFFECT_EXTERNAL_IO;",
    "review read has effects"
);
rejection!(
    human_approval_stays_local,
    REVIEW_SERVICE,
    "rpc ApproveReview(",
    "EXECUTION_SCOPE_LOCAL",
    "EXECUTION_SCOPE_BOTH",
    "host credential/filesystem operation is not LOCAL-only"
);
rejection!(
    open_review_remains_available_to_sandbox,
    REVIEW_SERVICE,
    "rpc OpenReview(",
    "option (atomic.allowed_caller) = CALLER_CLASS_SANDBOX;",
    "",
    "OpenReview: sandbox callers excluded"
);
rejection!(
    open_review_requires_vault_permission,
    REVIEW_SERVICE,
    "rpc OpenReview(",
    "option (atomic.required_capability) = \"vault.write\";",
    "",
    "OpenReview: missing vault.write capability"
);
rejection!(
    repository_operations_remain_both,
    "atomic/services/view/view_service.proto",
    "rpc CreateView(",
    "EXECUTION_SCOPE_BOTH",
    "EXECUTION_SCOPE_REMOTE",
    "repository-only operation is not BOTH"
);
rejection!(
    contract_version_is_pinned,
    "atomic/common/common.proto",
    "enum ContractVersion",
    "CONTRACT_VERSION_3 = 3;",
    "CONTRACT_VERSION_3 = 4;",
    "ContractVersion.CONTRACT_VERSION_3: expected 3"
);
rejection!(
    extension_numbers_are_pinned,
    "atomic/common/options.proto",
    "extend google.protobuf.MethodOptions",
    "execution_scope = 51001;",
    "execution_scope = 51005;",
    "original extension number 51001 changed"
);
