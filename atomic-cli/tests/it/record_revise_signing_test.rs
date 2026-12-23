//! `atomic record` and `atomic revise` sign the change they write on their
//! default path, which runs through the service layer: as the identity
//! behind the change's author, and never silently unsigned.
//!
//! The global config (identity store included) is isolated with
//! `ATOMIC_CONFIG_DIR`, the relocation every platform honors.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use atomic_canonical::did::did_for_public_key;
use atomic_core::change::signing::verify_change_signature;
use atomic_core::change::{Author, Change, ChangeHeader};
use atomic_core::types::{Base32, Hash};
use atomic_identity::{Identity, IdentityStore, KeyPair};
use atomic_repository::record::SigningIdentity;
use atomic_repository::{RecordOptions, Repository};
use tempfile::TempDir;

const ATOMIC_BIN: &str = env!("CARGO_BIN_EXE_atomic");

/// A throwaway repository under a throwaway HOME.
struct Fixture {
    repo: TempDir,
    home: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self {
            repo: TempDir::new().unwrap(),
            home: TempDir::new().unwrap(),
        };
        let init = fixture.atomic(&["init"]);
        assert!(
            init.status.success(),
            "init failed: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        fixture
    }

    fn root(&self) -> &Path {
        self.repo.path()
    }

    fn atomic(&self, args: &[&str]) -> Output {
        Command::new(ATOMIC_BIN)
            .args(args)
            .current_dir(self.root())
            .env("HOME", self.home.path())
            .env("ATOMIC_CONFIG_DIR", self.home.path().join(".atomic"))
            .env("ATOMIC_LOG_DIR", self.home.path().join("logs"))
            .env("NO_COLOR", "1")
            .env_remove("ATOMIC_SERVICE")
            .env_remove("ATOMIC_RPC")
            .env_remove("ATOMIC_AGENT_IDENTITY")
            .env_remove("ATOMIC_DELEGATION")
            .output()
            .expect("run atomic")
    }

    fn run(&self, args: &[&str]) -> Output {
        let output = self.atomic(args);
        assert!(
            output.status.success(),
            "{args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn identity(&self, name: &str, default: bool) {
        let mut args = vec!["identity", "new", name, "--email"];
        let email = format!("{name}@example.com");
        args.push(&email);
        if default {
            args.push("--set-default");
        }
        self.run(&args);
    }

    /// A member of the fixture's identity store, with its key.
    fn member(&self, name: &str) -> Member {
        let store = self.store();
        let identity = store.load_by_name(name).unwrap();
        let keypair = store.load_keypair(&identity.id, None).unwrap();
        Member { identity, keypair }
    }

    fn store(&self) -> IdentityStore {
        IdentityStore::open(&self.home.path().join(".atomic/identities")).unwrap()
    }

    fn track(&self, path: &str, content: &str) {
        std::fs::write(self.root().join(path), content).unwrap();
        self.run(&["add", path]);
    }

    /// Record a change authored and signed by `member`, as that member's own
    /// `atomic record` would have — a change made on another host, pulled
    /// here. Leaves the working copy clean.
    fn seed_change(&self, member: Option<&Member>, message: &str, content: &str) -> Hash {
        let repo = Repository::open(self.root()).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        std::fs::write(self.root().join("a.txt"), content).unwrap();
        let mut header = ChangeHeader::builder().message(message);
        let mut options = RecordOptions::default();
        if let Some(member) = member {
            header = header.author(member.author());
            options = options.with_signing_identity(member.signing());
        }
        let hash = *repo
            .record(working_copy, header.build(), options)
            .unwrap()
            .hash();
        drop(repo);
        hash
    }
}

/// A keypair, and the identity its public key names.
struct Member {
    identity: Identity,
    keypair: KeyPair,
}

impl Member {
    /// Someone whose identity this host does not know.
    fn elsewhere(name: &str) -> Self {
        let keypair = KeyPair::generate();
        let mut identity = Identity::new(name, &keypair);
        identity.email = Some(format!("{name}@example.com"));
        Self { identity, keypair }
    }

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

fn change_files(root: &Path) -> BTreeSet<PathBuf> {
    let mut files = BTreeSet::new();
    for directory in std::fs::read_dir(root.join(".atomic/changes")).unwrap() {
        for file in std::fs::read_dir(directory.unwrap().path()).unwrap() {
            let path = file.unwrap().path();
            if path
                .extension()
                .is_some_and(|extension| extension == "change")
            {
                files.insert(path);
            }
        }
    }
    files
}

/// The one change a command wrote: its hash, and the stored change.
fn change_written_by(root: &Path, before: &BTreeSet<PathBuf>) -> (Hash, Change) {
    let after = change_files(root);
    let added: Vec<_> = after.difference(before).collect();
    assert_eq!(added.len(), 1, "exactly one change was written");
    let name = added[0].file_stem().unwrap().to_str().unwrap();
    let hash = Hash::from_base32(name.as_bytes()).unwrap();
    let change = Repository::open_readonly(root)
        .unwrap()
        .load_change(&hash)
        .unwrap();
    (hash, change)
}

fn assert_signed_by(change: &Change, hash: &Hash, key: &[u8; 32]) {
    let signature = change.signature.as_ref().expect("the change is signed");
    verify_change_signature(signature, key, hash).expect("the signature verifies");
}

/// Whether a command said its change is unsigned.
fn warned_unsigned(output: &Output) -> bool {
    String::from_utf8_lossy(&output.stderr).contains("UNSIGNED")
}

#[test]
fn record_is_signed_by_the_identity_that_supplies_the_author() {
    let fixture = Fixture::new();
    fixture.identity("alice", true);
    fixture.identity("bob", false);
    fixture.track("a.txt", "one\n");

    // No identity named: the default one is the author and the signer.
    let before = change_files(fixture.root());
    let output = fixture.run(&["record", "-m", "plain"]);
    assert!(
        !warned_unsigned(&output),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (hash, change) = change_written_by(fixture.root(), &before);
    assert_signed_by(&change, &hash, &fixture.member("alice").key());

    // A named identity: the author and the signer are that identity.
    std::fs::write(fixture.root().join("a.txt"), "two\n").unwrap();
    let before = change_files(fixture.root());
    let output = fixture.run(&["record", "-m", "named", "--identity", "bob"]);
    assert!(!warned_unsigned(&output));
    let (hash, change) = change_written_by(fixture.root(), &before);
    assert_signed_by(&change, &hash, &fixture.member("bob").key());
    assert!(
        verify_change_signature(
            change.signature.as_ref().unwrap(),
            &fixture.member("alice").key(),
            &hash
        )
        .is_err(),
        "the default identity did not sign bob's change"
    );
}

#[test]
fn record_warns_when_nothing_on_the_host_can_sign() {
    let fixture = Fixture::new();
    fixture.track("a.txt", "one\n");

    let before = change_files(fixture.root());
    let output = fixture.run(&["record", "-m", "plain"]);
    assert!(
        warned_unsigned(&output),
        "an unsigned record is announced: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (_hash, change) = change_written_by(fixture.root(), &before);
    assert!(change.signature.is_none());
}

#[test]
fn revise_content_is_signed_by_its_author() {
    let fixture = Fixture::new();
    fixture.identity("alice", true);
    fixture.track("a.txt", "one\n");
    let alice = fixture.member("alice");
    fixture.seed_change(Some(&alice), "alice's change", "recorded\n");

    // The working-copy edit the revise re-captures into the change.
    std::fs::write(fixture.root().join("a.txt"), "edited\n").unwrap();
    let before = change_files(fixture.root());
    let output = fixture.run(&["revise", "-m", "alice's change, edited"]);
    assert!(
        !warned_unsigned(&output),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (hash, change) = change_written_by(fixture.root(), &before);
    assert_signed_by(&change, &hash, &alice.key());
}

#[test]
fn revise_reword_is_signed_by_the_author_not_by_the_host_default() {
    let fixture = Fixture::new();
    fixture.identity("alice", true);
    fixture.identity("bob", false);
    fixture.track("a.txt", "one\n");
    let bob = fixture.member("bob");
    fixture.seed_change(Some(&bob), "bob's change", "recorded\n");

    // Bob's change, reworded on a host whose default identity is alice.
    let before = change_files(fixture.root());
    let output = fixture.run(&["revise", "--reword", "-m", "bob's change, reworded"]);
    assert!(!warned_unsigned(&output));
    let (hash, change) = change_written_by(fixture.root(), &before);
    assert_signed_by(&change, &hash, &bob.key());
}

#[test]
fn revise_warns_when_the_authors_key_is_not_on_this_host() {
    let fixture = Fixture::new();
    fixture.identity("alice", true);
    fixture.track("a.txt", "one\n");
    let carol = Member::elsewhere("carol");
    fixture.seed_change(Some(&carol), "carol's change", "recorded\n");

    // Carol's change, reworded on a host that holds alice's key only: the host
    // cannot sign as carol, and must say so rather than sign as alice.
    let before = change_files(fixture.root());
    let output = fixture.run(&["revise", "--reword", "-m", "carol's change, reworded"]);
    assert!(
        warned_unsigned(&output),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let (_hash, change) = change_written_by(fixture.root(), &before);
    assert_eq!(change.hashed.header.authors[0].name, "carol");
    assert!(change.signature.is_none(), "the host signed as no one");
}

#[test]
fn revise_reword_with_a_bare_author_is_signed_by_the_host_default() {
    let fixture = Fixture::new();
    fixture.identity("alice", true);
    fixture.track("a.txt", "one\n");
    let alice = fixture.member("alice");
    fixture.seed_change(Some(&alice), "alice's change", "recorded\n");

    // `--author "dan <...>"` names an author with no key claim, as
    // `atomic record --author` does: the host's default identity signs.
    let before = change_files(fixture.root());
    let output = fixture.run(&[
        "revise",
        "--reword",
        "-m",
        "reworded",
        "--author",
        "dan <dan@example.com>",
    ]);
    assert!(!warned_unsigned(&output));
    let (hash, change) = change_written_by(fixture.root(), &before);
    assert_signed_by(&change, &hash, &alice.key());
    assert_eq!(change.hashed.header.authors[0].name, "dan");
}
