//! Change signing at the service seam. A record or a revise that an
//! in-process caller makes is signed as the identity behind the change's
//! author, and a request carrying a restricted credential never reaches the
//! host's keys.
//!
//! The handlers resolve identities through the host's default identity store,
//! which follows `ATOMIC_CONFIG_DIR`. Each test relocates that directory for
//! its duration under one lock, because the variable is process-wide.

// tonic's `Status` is the handlers' error type, as in `daemon`.
#![allow(clippy::result_large_err)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use atomic_canonical::did::did_for_public_key;
use atomic_core::change::signing::verify_change_signature;
use atomic_core::change::{Author, ChangeHeader};
use atomic_core::types::Hash;
use atomic_identity::{Identity, IdentityStore, IdentityUsage, KeyPair};
use atomic_repository::record::SigningIdentity;
use atomic_repository::{RecordOptions, Repository, TrackingOptions};
use libatomic::atomic::repository_mutation_service_server::RepositoryMutationService;
use libatomic::atomic::{
    change_ref, Author as WireAuthor, ChangeInfo, ChangeRef, ContentRevise, RecordRequest,
    RepositoryRef, ReviseRequest, ReviseResponse,
};
use libatomic::daemon::convert::hash_proto;
use libatomic::daemon::state::DaemonState;
use prost::Message;
use tempfile::TempDir;
use tonic::{Request, Status};

static HOST: Mutex<()> = Mutex::new(());

/// The host's relocated identity store for as long as the guard lives.
struct Host {
    // Held for the guard's life: the variable it relocates is process-wide.
    _lock: MutexGuard<'static, ()>,
    previous: Option<OsString>,
    _config: TempDir,
}

impl Host {
    fn isolated() -> Self {
        let lock = HOST.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let config = TempDir::new().unwrap();
        let previous = std::env::var_os("ATOMIC_CONFIG_DIR");
        std::env::set_var("ATOMIC_CONFIG_DIR", config.path());
        Self {
            _lock: lock,
            previous,
            _config: config,
        }
    }

    fn store(&self) -> IdentityStore {
        IdentityStore::open(&self._config.path().join("identities")).unwrap()
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        match &self.previous {
            Some(value) => std::env::set_var("ATOMIC_CONFIG_DIR", value),
            None => std::env::remove_var("ATOMIC_CONFIG_DIR"),
        }
    }
}

/// A keypair, and the identity its public key names.
struct Member {
    identity: Identity,
    keypair: KeyPair,
}

impl Member {
    fn new(name: &str) -> Self {
        let keypair = KeyPair::generate();
        let mut identity = Identity::new(name, &keypair);
        identity.email = Some(format!("{name}@example.com"));
        Self { identity, keypair }
    }

    /// The credentials this member signs with — what `atomic record` builds.
    fn signing(&self) -> SigningIdentity {
        SigningIdentity {
            signer_did: did_for_public_key(&self.identity.public_key),
            secret_key: *self.keypair.secret.as_bytes(),
        }
    }

    fn author(&self) -> Author {
        Author::with_identity(
            &self.identity.name,
            self.identity.email.clone(),
            self.identity.public_key_base32(),
        )
    }

    fn key(&self) -> [u8; 32] {
        *self.identity.public_key.as_bytes()
    }
}

/// Isolate the host and give it an identity store holding `members`, the
/// first of them as its default identity.
fn host(members: &[&str]) -> (Host, Vec<Member>) {
    let host = Host::isolated();
    let mut store = host.store();
    let members: Vec<Member> = members.iter().map(|name| Member::new(name)).collect();
    for member in &members {
        store
            .save_with_keypair(&member.identity, &member.keypair, None)
            .unwrap();
    }
    if let Some(default) = members.first() {
        store.set_default(&default.identity.id).unwrap();
    }
    (host, members)
}

fn write(root: &Path, content: &str) {
    std::fs::write(root.join("a.txt"), content).unwrap();
}

/// A repository with one tracked, recorded file.
fn repository() -> (TempDir, PathBuf) {
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    let repo = Repository::init(&root).unwrap();
    let working_copy = repo.require_working_copy_id().unwrap();
    write(&root, "one\n");
    repo.add(working_copy, "a.txt", TrackingOptions::default())
        .unwrap();
    repo.record(
        working_copy,
        ChangeHeader::builder().message("base").build(),
        RecordOptions::default(),
    )
    .unwrap();
    drop(repo);
    (dir, root.canonicalize().unwrap())
}

/// Record a change authored and signed by `member`, as that member's own
/// `atomic record` would have — a change made on another host, pulled here.
fn record_authored_by(root: &Path, member: Option<&Member>, content: &str) -> Hash {
    let repo = Repository::open(root).unwrap();
    let working_copy = repo.require_working_copy_id().unwrap();
    write(root, content);
    let mut header = ChangeHeader::builder().message(content);
    let mut options = RecordOptions::default();
    if let Some(member) = member {
        header = header.author(member.author());
        options = options.with_signing_identity(member.signing());
    }
    *repo
        .record(working_copy, header.build(), options)
        .unwrap()
        .hash()
}

fn stored(root: &Path, hash: &Hash) -> atomic_core::change::Change {
    Repository::open_readonly(root)
        .unwrap()
        .load_change(hash)
        .unwrap()
}

/// The stored change carries a signature that verifies against `key`.
fn assert_signed_by(root: &Path, hash: &Hash, key: &[u8; 32]) {
    let signature = stored(root, hash).signature.expect("the change is signed");
    verify_change_signature(&signature, key, hash).expect("the signature verifies");
}

fn assert_unsigned(root: &Path, hash: &Hash) {
    assert!(
        stored(root, hash).signature.is_none(),
        "the change carries no signature"
    );
}

fn hash_of(change: &ChangeInfo) -> Hash {
    libatomic::daemon::sandbox_wire::hash_from_proto(change.hash.as_ref()).unwrap()
}

/// A repository served by the mutation handlers, as the CLI's local backend
/// and the embedded `LocalService` drive them.
struct Served {
    state: Arc<DaemonState>,
    reference: RepositoryRef,
}

impl Served {
    fn new(root: &Path) -> Self {
        let state = Arc::new(DaemonState::new());
        let reference = state.register(root.to_path_buf()).repository_ref();
        Self { state, reference }
    }

    /// A request from the host's own process, which the host signs for.
    fn local<T>(request: T) -> Request<T> {
        libatomic::daemon::trusted_local::request(request)
    }

    async fn record(&self, request: RecordRequest) -> Result<ChangeInfo, Status> {
        let request = Self::local(RecordRequest {
            repository: Some(self.reference.clone()),
            ..request
        });
        libatomic::daemon::services::MutationImpl {
            state: self.state.clone(),
        }
        .record(request)
        .await
        .map(|response| response.into_inner().change.expect("the recorded change"))
    }

    /// Revise the change `authored` and return the whole response.
    async fn revise_raw(&self, authored: &Hash, request: ReviseRequest) -> ReviseResponse {
        use libatomic::atomic::repository_mutation_service_server::RepositoryMutationService;
        let request = Self::local(ReviseRequest {
            repository: Some(self.reference.clone()),
            target: change_ref(authored),
            ..request
        });
        libatomic::daemon::services::MutationImpl {
            state: self.state.clone(),
        }
        .revise(request)
        .await
        .expect("the revise succeeds")
        .into_inner()
    }

    /// Revise the change `authored` and return the ChangeInfo of its
    /// replacement.
    async fn revise(&self, authored: &Hash, request: ReviseRequest) -> ChangeInfo {
        self.revise_raw(authored, request)
            .await
            .change
            .expect("the revised change")
    }
}

fn change_ref(hash: &Hash) -> Option<ChangeRef> {
    Some(ChangeRef {
        kind: Some(change_ref::Kind::Hash(hash_proto(hash))),
    })
}

fn reword(message: &str) -> ReviseRequest {
    ReviseRequest {
        reword_message: Some(message.into()),
        ..Default::default()
    }
}

async fn invoke<Req: Message, Res: Message + Default>(
    service: &libatomic::LocalService,
    method: &str,
    request: Req,
) -> Res {
    let bytes = service
        .call(method, &request.encode_to_vec())
        .await
        .unwrap();
    Res::decode(bytes.as_slice()).unwrap()
}

#[tokio::test]
async fn a_local_record_is_signed_as_its_author() {
    let (_host, members) = host(&["alice", "bob"]);
    let (alice, bob) = (&members[0], &members[1]);
    let (_dir, root) = repository();
    let served = Served::new(&root);

    // No identity named: the host's default identity.
    write(&root, "two\n");
    let change = served
        .record(RecordRequest {
            message: "plain".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(change.has_signature, "the default identity signs");
    assert_signed_by(&root, &hash_of(&change), &alice.key());
    assert_eq!(change.authors[0].name, "alice");

    // A named identity: the author and the signer are that identity, not the
    // host's default one.
    write(&root, "three\n");
    let change = served
        .record(RecordRequest {
            message: "named".into(),
            identity_name: Some("bob".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(change.has_signature, "the named identity signs");
    let hash = hash_of(&change);
    assert_eq!(change.authors[0].name, "bob");
    assert_signed_by(&root, &hash, &bob.key());
    assert!(
        verify_change_signature(
            &stored(&root, &hash).signature.unwrap(),
            &alice.key(),
            &hash
        )
        .is_err(),
        "the default identity's key does not verify bob's change"
    );
}

#[tokio::test]
async fn an_embedded_record_is_signed_as_its_author() {
    // The same handler through `LocalService`, the in-process API the Node
    // addon uses.
    let (_host, members) = host(&["alice"]);
    let alice = &members[0];
    let (_dir, root) = repository();
    let service = libatomic::LocalService::new();
    let response: libatomic::atomic::ResolveRepositoryResponse = invoke(
        &service,
        "/atomic.DaemonService/ResolveRepository",
        libatomic::atomic::ResolveRepositoryRequest {
            path: root.display().to_string(),
        },
    )
    .await;
    let reference = response.repository.unwrap();
    write(&root, "two\n");
    let response: libatomic::atomic::RecordResponse = invoke(
        &service,
        "/atomic.RepositoryMutationService/Record",
        RecordRequest {
            repository: Some(reference),
            message: "plain".into(),
            ..Default::default()
        },
    )
    .await;
    let change = response.change.unwrap();
    assert!(change.has_signature, "the embedded record is signed");
    assert_signed_by(&root, &hash_of(&change), &alice.key());
}

#[tokio::test]
async fn a_content_revise_keeps_a_signature() {
    let (_host, members) = host(&["alice"]);
    let alice = &members[0];
    let (_dir, root) = repository();
    let served = Served::new(&root);

    let authored = record_authored_by(&root, Some(alice), "alice's change");
    // The working-copy edit the revise re-captures into the change.
    write(&root, "edited after recording\n");
    let change = served
        .revise(
            &authored,
            ReviseRequest {
                content: Some(ContentRevise {
                    message: "edited in place".into(),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await;
    assert!(change.has_signature, "a revised change stays signed");
    assert_signed_by(&root, &hash_of(&change), &alice.key());
}

#[tokio::test]
async fn a_reword_signs_as_the_author_not_as_the_host_default() {
    let (_host, members) = host(&["alice", "bob"]);
    let bob = &members[1];
    let (_dir, root) = repository();
    let served = Served::new(&root);

    // Bob's change, reworded on a host whose default identity is alice: bob's
    // key is here and the header is his, so the signature is bob's.
    let authored = record_authored_by(&root, Some(bob), "bob's change");
    let change = served.revise(&authored, reword("reworded")).await;
    assert!(change.has_signature, "the author's key signs the reword");
    assert_eq!(change.authors[0].name, "bob");
    assert_signed_by(&root, &hash_of(&change), &bob.key());
}

#[tokio::test]
async fn a_reword_never_signs_as_an_author_whose_key_is_not_here() {
    let (host, _members) = host(&["alice"]);
    let (_dir, root) = repository();
    let served = Served::new(&root);

    // Carol authored and signed her change on her own host. This host holds
    // alice's key only, so it must not put alice's signature under carol's
    // name: the reworded change keeps carol as author and is unsigned.
    let carol = Member::new("carol");
    let authored = record_authored_by(&root, Some(&carol), "carol's change");
    let change = served
        .revise(&authored, reword("reworded on another host"))
        .await;
    assert_eq!(change.authors[0].name, "carol", "the author is preserved");
    assert!(!change.has_signature, "no identity here can sign as carol");
    assert_unsigned(&root, &hash_of(&change));

    // Knowing carol's public key is not holding her key.
    host.store().save(&carol.identity).unwrap();
    let change = served
        .revise(&hash_of(&change), reword("reworded again"))
        .await;
    assert!(
        !change.has_signature,
        "a verification-only identity cannot sign"
    );
    assert_unsigned(&root, &hash_of(&change));
}

#[tokio::test]
async fn a_reword_with_a_bare_author_is_signed_by_the_host_default() {
    let (_host, members) = host(&["alice"]);
    let alice = &members[0];
    let (_dir, root) = repository();
    let served = Served::new(&root);

    // `--author "dan <...>"` names an author with no key claim, exactly as
    // `atomic record --author` does; there the host's default identity signs.
    let authored = record_authored_by(&root, None, "an authorless change");
    let change = served
        .revise(
            &authored,
            ReviseRequest {
                reword_message: Some("reworded".into()),
                author: Some(WireAuthor {
                    name: "dan".into(),
                    email: Some("dan@example.com".into()),
                }),
                ..Default::default()
            },
        )
        .await;
    assert_eq!(change.authors[0].name, "dan");
    assert!(
        change.has_signature,
        "the default identity signs a bare author"
    );
    assert_signed_by(&root, &hash_of(&change), &alice.key());
}

#[tokio::test]
async fn a_revise_without_any_identity_is_unsigned() {
    let (_host, members) = host(&[]);
    assert!(members.is_empty());
    let (_dir, root) = repository();
    let served = Served::new(&root);
    let authored = record_authored_by(&root, None, "no identity anywhere");
    assert_unsigned(&root, &authored);
    let change = served
        .revise(&authored, reword("reworded without an identity"))
        .await;
    assert!(!change.has_signature, "no identity, no signature");
    assert_unsigned(&root, &hash_of(&change));
}

/// How a restricted caller arrives: with no in-process trust (what a
/// transport delivers when it stamped nothing), or carrying its credential.
#[derive(Clone, Copy)]
enum Credential {
    None,
    Bearer,
    SandboxToken,
    /// A grant the transport host verified and attached itself.
    Grant,
}

impl std::fmt::Display for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::None => "an unstamped request",
            Self::Bearer => "a bearer credential",
            Self::SandboxToken => "a sandbox token",
            Self::Grant => "a sandbox grant",
        })
    }
}

/// Give a request the credential a restricted caller arrives with.
fn restrict<T>(request: &mut Request<T>, credential: Credential, reference: &RepositoryRef) {
    use libatomic::daemon::sandbox_grants::{SandboxGrant, SANDBOX_TOKEN_METADATA};
    let token = || tonic::metadata::MetadataValue::from_bytes(b"fixture");
    match credential {
        Credential::None => {}
        Credential::Bearer => {
            request
                .metadata_mut()
                .insert("authorization", "Bearer fixture".parse().unwrap());
        }
        Credential::SandboxToken => {
            request
                .metadata_mut()
                .insert_bin(SANDBOX_TOKEN_METADATA, token());
        }
        Credential::Grant => {
            request.extensions_mut().insert(SandboxGrant {
                repository_id: reference.repository_id.clone(),
                view: "dev".into(),
                view_id: None,
                acting_as: None,
                capabilities: Default::default(),
                expires: chrono::Utc::now() + chrono::Duration::hours(1),
            });
        }
    }
}

/// Wrap a request as a dispatcher does for the host's own process, or leave
/// it as a transport delivers it.
fn dispatched<T>(request: T, stamped: bool) -> Request<T> {
    if stamped {
        libatomic::daemon::trusted_local::request(request)
    } else {
        Request::new(request)
    }
}

#[tokio::test]
async fn a_request_with_restricted_credentials_is_never_signed_by_the_host() {
    use libatomic::atomic::repository_mutation_service_server::RepositoryMutationService;
    use libatomic::daemon::services::MutationImpl;

    let (_host, members) = host(&["alice"]);
    let alice = &members[0];
    let (_dir, root) = repository();
    let mut current = record_authored_by(&root, Some(alice), "alice's own change");
    let state = Arc::new(DaemonState::new());
    let reference = state.register(root.clone()).repository_ref();
    let mutation = MutationImpl { state };

    // The host holds alice's key and she is its default identity. A reword
    // is the arm that reaches for a key. A request with no in-process trust
    // never makes the host sign, whatever it carries; and a request a
    // dispatcher stamped as local loses that trust when it carries a bearer
    // or sandbox credential.
    for (stamped, credential) in [
        (false, Credential::None),
        (false, Credential::Bearer),
        (false, Credential::SandboxToken),
        (false, Credential::Grant),
        (true, Credential::Bearer),
        (true, Credential::SandboxToken),
        (true, Credential::Grant),
    ] {
        let caller = format!(
            "{credential}{}",
            if stamped { ", stamped local" } else { "" }
        );
        let mut request = dispatched(
            ReviseRequest {
                repository: Some(reference.clone()),
                target: change_ref(&current),
                reword_message: Some(format!("reworded by {credential}")),
                ..Default::default()
            },
            stamped,
        );
        restrict(&mut request, credential, &reference);
        let response = mutation
            .revise(request)
            .await
            .expect("the revise itself still succeeds")
            .into_inner();
        let change = response.change.expect("the revised change");
        assert!(!change.has_signature, "{caller}: the host did not sign");
        current = hash_of(&change);
        assert_unsigned(&root, &current);

        write(&root, &format!("edited for {credential}\n"));
        let mut request = dispatched(
            RecordRequest {
                repository: Some(reference.clone()),
                message: format!("recorded by {credential}"),
                ..Default::default()
            },
            stamped,
        );
        restrict(&mut request, credential, &reference);
        let response = mutation
            .record(request)
            .await
            .expect("the record itself still succeeds")
            .into_inner();
        let change = response.change.expect("the recorded change");
        assert!(!change.has_signature, "{caller}: the host did not sign");
        assert_unsigned(&root, &hash_of(&change));
    }
}

#[tokio::test]
async fn a_revise_reports_the_changes_it_left_unsigned() {
    // The response says whether the revised change lacks its author's key,
    // and which changes re-recorded above it carry no signature: what the CLI
    // needs to warn. Alice's key is here, carol's is not.
    let (_host, members) = host(&["alice"]);
    let alice = &members[0];
    let carol = Member::new("carol");
    let (_dir, root) = repository();
    let served = Served::new(&root);

    // Rewriting alice's change re-records the change above it that builds on
    // it. That one is carol's, so it comes back unsigned; hers stays signed.
    let authored = record_authored_by(&root, Some(alice), "alice's change");
    record_authored_by(&root, Some(&carol), "carol builds on it");
    let response = served
        .revise_raw(&authored, reword("alice's change, reworded"))
        .await;
    let change = response.change.expect("the revised change");
    assert!(
        change.has_signature,
        "alice's key signs her reworded change"
    );
    assert_signed_by(&root, &hash_of(&change), &alice.key());
    assert!(!response.author_key_unavailable);
    assert_eq!(response.unsigned_reinserted.len(), 1);
    let re_recorded =
        libatomic::daemon::sandbox_wire::hash_from_proto(Some(&response.unsigned_reinserted[0]))
            .unwrap();
    let re_recorded = stored(&root, &re_recorded);
    assert!(re_recorded.signature.is_none());
    assert_eq!(re_recorded.hashed.header.authors[0].name, "carol");

    // Rewriting carol's own change leaves it unsigned for want of her key,
    // and the response says so.
    let authored = record_authored_by(&root, Some(&carol), "carol's own change");
    let response = served
        .revise_raw(&authored, reword("carol's change, reworded here"))
        .await;
    let change = response.change.expect("the revised change");
    assert!(!change.has_signature);
    assert!(response.author_key_unavailable);
    assert!(response.unsigned_reinserted.is_empty());
    assert_unsigned(&root, &hash_of(&change));
}

#[tokio::test]
async fn a_record_with_nothing_to_sign_with_is_unsigned() {
    let (_host, members) = host(&[]);
    assert!(members.is_empty());
    let (_dir, root) = repository();
    let served = Served::new(&root);
    write(&root, "two\n");
    let change = served
        .record(RecordRequest {
            message: "plain".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(!change.has_signature, "no identity, no signature");
    assert_unsigned(&root, &hash_of(&change));
}

#[tokio::test]
async fn a_record_as_an_identity_without_a_key_here_is_unsigned() {
    // The named identity is known by its public key only. It authors the
    // change, so its key claim stands in the header and nobody else may sign.
    let (host, _members) = host(&["alice"]);
    let (_dir, root) = repository();
    let carol = Member::new("carol");
    host.store().save(&carol.identity).unwrap();
    let served = Served::new(&root);
    write(&root, "two\n");
    let change = served
        .record(RecordRequest {
            message: "as carol".into(),
            identity_name: Some("carol".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(change.authors[0].name, "carol");
    assert!(!change.has_signature, "a public key alone cannot sign");
    assert_unsigned(&root, &hash_of(&change));
}

/// The daemon's transport, as `atomicd` serves it: the handlers behind a
/// tonic server on a Unix socket. The daemon listens on a Unix socket, so
/// this is Unix-only.
#[cfg(unix)]
struct Daemon {
    _dir: tempfile::TempDir,
    _stop: tokio::sync::oneshot::Sender<()>,
    socket: PathBuf,
}

#[cfg(unix)]
async fn daemon(state: Arc<DaemonState>) -> Daemon {
    use libatomic::atomic::{
        daemon_service_server::DaemonServiceServer,
        repository_mutation_service_server::RepositoryMutationServiceServer,
        repository_query_service_server::RepositoryQueryServiceServer,
    };
    use libatomic::daemon::services::{DaemonImpl, MutationImpl, QueryImpl};

    // A short path: macOS limits the length of a Unix socket's name.
    let dir = tempfile::Builder::new()
        .prefix("atomicd-signing-")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("atomicd.sock");
    let listener = tokio::net::UnixListener::bind(&socket).unwrap();
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(DaemonServiceServer::new(DaemonImpl {
                state: state.clone(),
            }))
            .add_service(RepositoryQueryServiceServer::new(QueryImpl {
                state: state.clone(),
            }))
            .add_service(RepositoryMutationServiceServer::new(MutationImpl { state }))
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::UnixListenerStream::new(listener),
                async {
                    let _ = stopped.await;
                },
            ),
    );
    while tokio::net::UnixStream::connect(&socket).await.is_err() {
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    Daemon {
        _dir: dir,
        _stop: stop,
        socket,
    }
}

/// A client channel to a Unix socket, the way `atomic-client` connects.
#[cfg(unix)]
async fn unix_channel(socket: &Path) -> tonic::transport::Channel {
    use hyper_util::rt::TokioIo;
    use tower::service_fn;
    let socket = socket.to_path_buf();
    let connect = move |_: tonic::transport::Uri| {
        let socket = socket.clone();
        async move {
            tokio::net::UnixStream::connect(socket)
                .await
                .map(TokioIo::new)
        }
    };
    tonic::transport::Endpoint::from_static("http://localhost")
        .connect_with_connector(service_fn(connect))
        .await
        .unwrap()
}

/// Give a request sent over a transport the credential a restricted caller
/// carries: a bearer header, or a sandbox token.
fn credentialed<T>(request: &mut Request<T>, credential: &'static str) {
    if credential == "authorization" {
        request
            .metadata_mut()
            .insert("authorization", "Bearer fixture".parse().unwrap());
    } else {
        request.metadata_mut().insert_bin(
            credential,
            tonic::metadata::MetadataValue::from_bytes(b"fixture"),
        );
    }
}

async fn record_over(
    mutation: &mut libatomic::atomic::repository_mutation_service_client::RepositoryMutationServiceClient<
        tonic::transport::Channel,
    >,
    reference: &RepositoryRef,
    root: &Path,
    credential: Option<&'static str>,
) -> ChangeInfo {
    write(root, &format!("recorded with {credential:?}\n"));
    let mut request = Request::new(RecordRequest {
        repository: Some(reference.clone()),
        message: format!("recorded with {credential:?}"),
        ..Default::default()
    });
    if let Some(credential) = credential {
        credentialed(&mut request, credential);
    }
    mutation
        .record(request)
        .await
        .expect("the record succeeds")
        .into_inner()
        .change
        .expect("the recorded change")
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_the_daemon_accepted_on_its_socket_is_signed_unless_credentialed() {
    use libatomic::atomic::repository_mutation_service_client::RepositoryMutationServiceClient;
    use libatomic::daemon::sandbox_grants::SANDBOX_TOKEN_METADATA;

    let (_host, members) = host(&["alice"]);
    let alice = &members[0];
    let (_dir, root) = repository();
    let state = Arc::new(DaemonState::new());
    let daemon = daemon(state.clone()).await;
    let reference = state.register(root.clone()).repository_ref();
    let mut client = RepositoryMutationServiceClient::new(unix_channel(&daemon.socket).await);

    // No credential: the host's own caller, which is what the CLI is in
    // reactor mode. The daemon accepted the connection on its own socket.
    let change = record_over(&mut client, &reference, &root, None).await;
    assert!(
        change.has_signature,
        "a request on the daemon's socket is signed"
    );
    let mut current = hash_of(&change);
    assert_signed_by(&root, &current, &alice.key());

    // The same socket with a bearer credential or a sandbox token is not the
    // host's caller, for a record and for a reword alike.
    for credential in ["authorization", SANDBOX_TOKEN_METADATA] {
        let change = record_over(&mut client, &reference, &root, Some(credential)).await;
        assert!(!change.has_signature, "{credential}: the host did not sign");
        assert_unsigned(&root, &hash_of(&change));

        let mut request = Request::new(ReviseRequest {
            repository: Some(reference.clone()),
            target: change_ref(&current),
            reword_message: Some(format!("reworded with {credential}")),
            ..Default::default()
        });
        credentialed(&mut request, credential);
        let change = client
            .revise(request)
            .await
            .expect("the revise succeeds")
            .into_inner()
            .change
            .expect("the revised change");
        assert!(!change.has_signature, "{credential}: the host did not sign");
        current = hash_of(&change);
        assert_unsigned(&root, &current);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_request_over_tcp_is_never_signed() {
    use libatomic::atomic::{
        daemon_service_server::DaemonServiceServer,
        repository_mutation_service_client::RepositoryMutationServiceClient,
        repository_mutation_service_server::RepositoryMutationServiceServer,
        repository_query_service_server::RepositoryQueryServiceServer,
    };
    use libatomic::daemon::services::{DaemonImpl, MutationImpl, QueryImpl};

    let (_host, _members) = host(&["alice"]);
    let (_dir, root) = repository();
    let state = Arc::new(DaemonState::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (_stop, stopped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(
        tonic::transport::Server::builder()
            .add_service(DaemonServiceServer::new(DaemonImpl {
                state: state.clone(),
            }))
            .add_service(RepositoryQueryServiceServer::new(QueryImpl {
                state: state.clone(),
            }))
            .add_service(RepositoryMutationServiceServer::new(MutationImpl {
                state: state.clone(),
            }))
            .serve_with_incoming_shutdown(
                tokio_stream::wrappers::TcpListenerStream::new(listener),
                async {
                    let _ = stopped.await;
                },
            ),
    );
    let reference = state.register(root.clone()).repository_ref();
    let mut client = RepositoryMutationServiceClient::connect(format!("http://{address}"))
        .await
        .unwrap();

    // The same handlers, reached over a network transport without any
    // credential: that is not the host's own caller, so nothing is signed.
    let change = record_over(&mut client, &reference, &root, None).await;
    assert!(
        !change.has_signature,
        "a request over TCP is not a local caller"
    );
    assert_unsigned(&root, &hash_of(&change));
}

#[tokio::test]
async fn a_record_with_a_usage_context_is_authored_and_signed_by_that_contexts_default() {
    // `atomic record --usage work` on the CLI's own path names the default
    // identity for that context. The service path carries the context, and
    // the host resolves the same identity with the same precedence.
    let (host, members) = host(&["alice"]);
    let alice = &members[0];
    let work = Member::new("alice-work");
    let mut store = host.store();
    store
        .save_with_keypair(&work.identity, &work.keypair, None)
        .unwrap();
    store
        .set_default_for_usage(&IdentityUsage::Work, &work.identity.id)
        .unwrap();
    drop(store);
    let (_dir, root) = repository();
    let served = Served::new(&root);

    write(&root, "two\n");
    let change = served
        .record(RecordRequest {
            message: "for work".into(),
            usage: Some("work".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(change.authors[0].name, "alice-work");
    assert_signed_by(&root, &hash_of(&change), &work.key());

    // Without the context, the global default identity.
    write(&root, "three\n");
    let change = served
        .record(RecordRequest {
            message: "plain".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(change.authors[0].name, "alice");
    assert_signed_by(&root, &hash_of(&change), &alice.key());

    // A bare author keeps its name and the usage default signs, as on the
    // CLI's own path.
    write(&root, "four\n");
    let change = served
        .record(RecordRequest {
            message: "authored".into(),
            author: Some(WireAuthor {
                name: "dan".into(),
                email: Some("dan@example.com".into()),
            }),
            usage: Some("work".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(change.authors[0].name, "dan");
    assert_signed_by(&root, &hash_of(&change), &work.key());

    // A named identity wins over the usage context.
    write(&root, "five\n");
    let change = served
        .record(RecordRequest {
            message: "named".into(),
            identity_name: Some("alice".into()),
            usage: Some("work".into()),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(change.authors[0].name, "alice");
    assert_signed_by(&root, &hash_of(&change), &alice.key());
}
