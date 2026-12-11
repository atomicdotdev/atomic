//! Service-side intent human-key assignment (the sandbox-orphan fix).
//!
//! The intent-creation RPC assigns the human key's sequence on the SERVICE
//! side, against the whole repository database the service owns — every
//! view's intents and the per-author counters that survive deletes. A
//! caller-supplied key is verified against that same full state and a
//! collision is a loud `AlreadyExists`, never a silently orphaned duplicate.

use atomic_repository::Repository;
use libatomic::proto;
use libatomic::{
    atomic::daemon_service_server::DaemonService,
    atomic::sandbox_service_server::SandboxService,
    atomic::vault_service_server::VaultService,
    daemon::{services_agent::VaultImpl, services_sandbox::SandboxImpl, state::DaemonState},
};

/// Split a human key into `(project, author, seq)`.
fn key_parts(key: &str) -> (String, String, u32) {
    let parts: Vec<&str> = key.split("::").collect();
    assert_eq!(parts.len(), 3, "not a human key: {key}");
    (
        parts[0].to_string(),
        parts[1].to_string(),
        parts[2].parse().unwrap(),
    )
}

/// A fresh repository with a vault, its resolved service reference, and the
/// handler states the tests drive. The repository is opened per call and
/// dropped before any RPC: the daemon needs the redb lock.
struct Fixture {
    dir: tempfile::TempDir,
    reference: proto::RepositoryRef,
    vault: VaultImpl,
    sandbox: SandboxImpl,
}

fn fixture() -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repository::init(dir.path()).unwrap();
    repo.init_vault().unwrap();
    drop(repo);
    let state = std::sync::Arc::new(DaemonState::new());
    let daemon = libatomic::daemon::services::DaemonImpl {
        state: state.clone(),
    };
    let reference = tokio::runtime::Runtime::new().unwrap().block_on(async {
        daemon
            .resolve_repository(tonic::Request::new(proto::ResolveRepositoryRequest {
                path: dir.path().display().to_string(),
            }))
            .await
            .unwrap()
            .into_inner()
            .repository
            .unwrap()
    });
    Fixture {
        dir,
        reference,
        vault: VaultImpl {
            state: state.clone(),
        },
        sandbox: SandboxImpl { state },
    }
}

impl Fixture {
    /// A fresh repository handle. Drop it before the next RPC.
    fn repo(&self) -> Repository {
        Repository::open(self.dir.path()).unwrap()
    }

    fn create_request(
        &self,
        title: &str,
        explicit_id: Option<String>,
    ) -> proto::CreateVaultEntityRequest {
        proto::CreateVaultEntityRequest {
            repository: Some(self.reference.clone()),
            kind: proto::VaultEntityKind::Intent as i32,
            title: title.to_string(),
            intent_kind: Some("feature".into()),
            explicit_id,
            ..Default::default()
        }
    }

    fn create(&self, title: &str) -> String {
        let request = self.create_request(title, None);
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            self.vault
                .create_vault_entity(tonic::Request::new(request))
                .await
                .unwrap()
                .into_inner()
                .entry
                .unwrap()
                .id
        })
    }

    fn create_error(&self, request: proto::CreateVaultEntityRequest) -> tonic::Status {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            self.vault
                .create_vault_entity(tonic::Request::new(request))
                .await
                .unwrap_err()
        })
    }

    fn reserve(&self, author: &str, count: u32) -> Vec<String> {
        let request = proto::AllocateIntentKeysRequest {
            repository: Some(self.reference.clone()),
            target: Some(proto::ViewRef {
                view_id: Vec::new(),
                name: Some(atomic_repository::DEFAULT_VIEW.to_string()),
            }),
            author: author.to_string(),
            count,
            ..Default::default()
        };
        let runtime = tokio::runtime::Runtime::new().unwrap();
        runtime.block_on(async {
            self.sandbox
                .allocate_intent_keys(tonic::Request::new(request))
                .await
                .unwrap()
                .into_inner()
                .keys
        })
    }
}

/// The client sends no key: the service assigns the next sequence for the
/// `PROJECT::author` scope from the repository's FULL state — a key only an
/// entry knows (no manifest row, the shape a view's recorded files give the
/// owner) still bounds the assignment.
#[test]
fn service_assigns_the_next_sequence_without_a_client_key() {
    let fx = fixture();

    // The first intent fixes the project and author the service will use.
    let first = fx.create("First");
    let (project, author, seq) = key_parts(&first);
    assert_eq!(seq, 1);

    // An intent the manifest has no row for: a deflated entry at a higher
    // sequence (the shape of intents that landed from another view's files).
    let ghost_key =
        atomic_core::pristine::vault::VaultManifest::compose_human_key(&project, &author, 7);
    let ghost_fm = serde_json::json!({
        "uid": ulid::Ulid::new().to_string(),
        "id": ghost_key,
        "project": project,
        "author": author,
        "seq": 7,
        "title": "Ghost",
        "status": "backlog",
    });
    {
        let repo = fx.repo();
        repo.vault_store(
            "intents/_manual/_ghost/intent.md",
            atomic_core::pristine::VaultEntryType::Intent,
            b"# Ghost".to_vec(),
            ghost_fm.to_string(),
        )
        .unwrap();
    }

    let second = fx.create("Second");
    let (_, _, seq) = key_parts(&second);
    assert_eq!(
        seq, 8,
        "the service must scan the full history, not the counter alone"
    );
}

/// An explicit key the repository already holds is refused loudly with
/// AlreadyExists, and nothing is created.
#[test]
fn service_rejects_an_explicit_colliding_key() {
    let fx = fixture();
    let first = fx.create("First");

    let duplicate = fx.create_request("Dup", Some(first.clone()));
    let error = fx.create_error(duplicate);
    assert_eq!(error.code(), tonic::Code::AlreadyExists, "{error}");

    // And nothing was created: one intent, not two.
    let count = fx.repo().vault_intent_list(None).unwrap().len();
    assert_eq!(count, 1);

    // A malformed key is refused as an argument error.
    let malformed = fx.create_request("Bad", Some("not-a-key".into()));
    let error = fx.create_error(malformed);
    assert_eq!(error.code(), tonic::Code::InvalidArgument, "{error}");
}

/// A sequence number is never reused after the intent is deleted: the
/// delete removes the summary but the counter — the repository's memory of
/// keys it has handed out — keeps the number burned.
#[test]
fn service_never_reuses_a_number_after_delete() {
    let fx = fixture();
    let first = fx.create("Doomed");
    let second = fx.create("Keeper");
    let (_, _, second_seq) = key_parts(&second);

    {
        let repo = fx.repo();
        repo.vault_intent_delete(&first).unwrap();
    }

    let after = fx.create("After");
    let (_, _, seq) = key_parts(&after);
    assert_eq!(seq, second_seq + 1, "the deleted key's number stays burned");
}

/// AllocateIntentKeys — the sandbox data op a remote sandbox's cache rides
/// to assign its intent keys service-side — reserves the next numbers
/// against the whole repository and burns them: a key another view already
/// holds is skipped, and the next reservation continues past earlier ones.
#[test]
fn allocate_intent_keys_reserves_against_the_whole_repository() {
    let fx = fixture();

    // A key another view already holds, for the sandbox's author: the
    // reservation must start past it.
    let held = {
        let repo = fx.repo();
        repo.vault_intent_create_with_key(
            atomic_repository::IntentCreateOptions {
                title: "Held by a sibling view".into(),
                priority: None,
                assignee: None,
                labels: vec![],
                session_id: None,
                turn_id: None,
                kind: None,
            },
            Some("PROJ::sandboxagent::3"),
        )
        .unwrap()
    };
    assert_eq!(held.id, "PROJ::sandboxagent::3");

    // The reservation composes with the repository's own project code (the
    // temp dir's initial letter here); derive it rather than spell it.
    let project = fx
        .repo()
        .vault_manifest()
        .unwrap()
        .project_code()
        .to_string();
    let key = |seq: u32| format!("{project}::sandboxagent::{seq}");

    let first_batch = fx.reserve("sandboxagent", 2);
    assert_eq!(first_batch, vec![key(4), key(5)]);

    // The reservation is burned even though no intent landed yet.
    let second_batch = fx.reserve("sandboxagent", 1);
    assert_eq!(second_batch, vec![key(6)]);

    // Service assignment continues past every reservation: the counter
    // bounds it, so a number a sandbox holds is never handed out twice.
    let next = fx.reserve("sandboxagent", 1);
    assert_eq!(next, vec![key(7)]);
}
