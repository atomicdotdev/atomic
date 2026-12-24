//! Integration tests for change signing (CB: intent ATOM::aaron::27).
//!
//! Covers:
//! - AC-1: record with a signing identity produces a `.change` file whose
//!   signature verifies against the identity's public key; the SIGNATURE
//!   section does not affect the change hash.
//! - AC-3: out-of-band verification — the forge scenario (attacker signs
//!   with their own key and embeds their own DID) must fail verification
//!   against the victim's known key.
//! - AC-5: backward compatibility — unsigned changes still load and apply;
//!   the change hash is identical with and without a signature.

use std::fs;
use std::path::Path;

use atomic_canonical::did::did_for_public_key;
use atomic_core::change::format_v3::{ChangeReader, ChangeSignature, SectionType};
use atomic_core::change::signing::{sign_change, verify_change_signature, ChangeSignatureError};
use atomic_core::change::{Author, Change, ChangeHeader};
use atomic_core::types::{Base32, Hash};
use atomic_core::WorkingCopyId;
use atomic_identity::{Identity, IdentityStore, KeyPair};
use atomic_repository::record::{ChangeSigner, RecordOptions, SigningIdentity, UnsignedReason};
use atomic_repository::Repository;
use tempfile::TempDir;

fn working_copy(repo: &Repository) -> WorkingCopyId {
    repo.require_working_copy_id().expect("working copy id")
}

fn add_file(repo: &Repository, repo_path: &Path, name: &str, content: &str) {
    fs::write(repo_path.join(name), content).expect("write file");
    repo.add(working_copy(repo), name, Default::default())
        .expect("add file");
}

fn record_unsigned(repo: &Repository, message: &str) -> Hash {
    let header = ChangeHeader::builder()
        .message(message)
        .author(Author::new("Test", Some("test@example.com")))
        .build();
    *repo
        .record(working_copy(repo), header, RecordOptions::default())
        .expect("record")
        .hash()
}

fn signing_identity(name: &str) -> (SigningIdentity, [u8; 32]) {
    // Deterministic test keypair — the seed IS the key material, so the
    // test doesn't need the identity store.
    let mut seed = [0u8; 32];
    for (i, b) in name.bytes().cycle().take(32).enumerate() {
        seed[i] = b;
    }
    let signing_key = ed25519_dalek::SigningKey::from_bytes(&seed);
    let public = signing_key.verifying_key().to_bytes();
    let pk_base32 = data_encoding::BASE32_NOPAD.encode(&public);
    let did = format!("did:atomic:{}", &pk_base32[..16]);
    (
        SigningIdentity {
            signer_did: did,
            secret_key: seed,
        },
        public,
    )
}

fn record_signed(repo: &Repository, message: &str, signing: &SigningIdentity) -> (Hash, Change) {
    let header = ChangeHeader::builder()
        .message(message)
        .author(Author::new("Test", Some("test@example.com")))
        .build();
    let outcome = repo
        .record(
            working_copy(repo),
            header,
            RecordOptions::default().with_signing_identity(signing.clone()),
        )
        .expect("record");
    let hash = *outcome.hash();
    let change = repo.load_change(&hash).expect("load change");
    (hash, change)
}

// ═══════════════════════════════════════════════════════════════════════
// AC-1: signed records verify; signature does not change the hash
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn signed_record_verifies_against_public_key() {
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path().to_path_buf();
    let repo = Repository::init(&repo_path).expect("init");

    add_file(&repo, &repo_path, "signed.txt", "signed content\n");
    let (signing, public) = signing_identity("alice");
    let (hash, change) = record_signed(&repo, "signed change", &signing);

    // The change carries a signature.
    let signature = change.signature.as_ref().expect("signature present");
    assert!(signature.is_ed25519());

    // The signature verifies against the OUT-OF-BAND public key.
    verify_change_signature(signature, &public, &hash).expect("verify");

    // The stored .change file on disk parses and its SIGNATURE section
    // round-trips.
    let base32 = hash.to_base32();
    let file_path = repo_path
        .join(".atomic/changes")
        .join(&base32[..2])
        .join(format!("{}.change", base32));
    let bytes = fs::read(&file_path).expect("read .change file");

    let mut cursor = std::io::Cursor::new(&bytes);
    let mut reader = ChangeReader::open(&mut cursor).expect("open reader");
    let mut found_signature: Option<ChangeSignature> = None;
    while let Some(section) = reader.next_section().expect("section") {
        if section.section_type == SectionType::Signature {
            found_signature = Some(
                section
                    .deserialize()
                    .expect("deserialize signature section"),
            );
        }
    }
    let file_hash_bytes = reader.verify().expect("verify file hash");
    let file_hash = Hash::from_bytes(file_hash_bytes);

    let file_signature = found_signature.expect("SIGNATURE section present in file");
    assert_eq!(file_signature, *signature);
    assert_eq!(file_hash, hash, "file hash equals change identity");
    verify_change_signature(&file_signature, &public, &file_hash).expect("verify from file");
}

#[test]
fn signature_does_not_change_change_hash() {
    // A signed change's hash is a pure function of content+header+deps:
    // stripping the signature and re-serializing must yield the SAME hash,
    // and re-signing with a DIFFERENT key must also yield the same hash.
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path().to_path_buf();
    let repo = Repository::init(&repo_path).expect("init");

    add_file(&repo, &repo_path, "h.txt", "hash stability\n");
    let (signing_alice, _alice_public) = signing_identity("alice-signing");
    let (signing_mallory, _mallory_public) = signing_identity("mallory-signing");

    let (_hash, change) = record_signed(&repo, "signed by alice", &signing_alice);

    // Strip the signature and re-serialize — the hash must not change.
    let signed_hash = Change::hash(&change).expect("hash signed");
    let mut unsigned = change.clone();
    unsigned.signature = None;
    let unsigned_hash_of_same = unsigned.hash().expect("hash unsigned variant");
    assert_eq!(
        signed_hash, unsigned_hash_of_same,
        "removing the signature must not change the change hash"
    );

    // Re-sign with a different key — hash still must not change.
    let did = signing_mallory.signer_did.clone();
    unsigned
        .sign_with(&did, &signing_mallory.secret_key, 999)
        .expect("re-sign with mallory's key");
    let mallory_hash = unsigned.hash().expect("hash mallory-signed");
    assert_eq!(
        signed_hash, mallory_hash,
        "re-signing with a different key must not change the change hash"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// AC-3: the forge scenario — embedded key is not a trust root
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn forge_with_attacker_key_fails_against_victim_key() {
    // An attacker signs content with THEIR key and claims to be the victim
    // (their DID is embedded in the signature). Verification against the
    // victim's known public key must FAIL.
    let attacker = ed25519_dalek::SigningKey::from_bytes(
        b"attacker-attacker-attacker-32byte!!"[..32]
            .try_into()
            .unwrap(),
    );
    let victim = ed25519_dalek::SigningKey::from_bytes(
        b"victim--victim--victim--victim--32b!!"[..32]
            .try_into()
            .unwrap(),
    );

    let hash = Hash::of(b"malicious content claiming to be Aaron");
    let attacker_did = "did:atomic:ATTACKERCLAIMINGTOBEVICTIM00000000";

    // Attacker forges the signature section.
    let forged = sign_change(
        attacker_did,
        attacker.to_bytes().as_slice().try_into().unwrap(),
        &hash,
        1739290034,
    );

    // Verifier resolves the VICTIM's public key out-of-band (identity store,
    // lookup-key, whatever) and checks.
    let victim_public = victim.verifying_key().to_bytes();
    let err = verify_change_signature(&forged, &victim_public, &hash).unwrap_err();
    assert!(
        matches!(
            err,
            ChangeSignatureError::SignatureVerificationFailed { .. }
        ),
        "forged signature must fail against victim's key, got: {err:?}"
    );

    // Sanity: it WOULD verify against the attacker's own key — proving that
    // self-referential verification (checking against the embedded key) is
    // broken and must never be used.
    let attacker_public = attacker.verifying_key().to_bytes();
    verify_change_signature(&forged, &attacker_public, &hash).expect(
        "forged sig verifies against attacker key — demonstrating why embedded-key trust is broken",
    );
}

#[test]
fn unsigned_change_has_no_signature_and_still_works() {
    // AC-5 (backward compat): an unsigned change loads fine; its signature
    // is None; its content applies.
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path().to_path_buf();
    let repo = Repository::init(&repo_path).expect("init");

    add_file(&repo, &repo_path, "legacy.txt", "legacy content\n");
    let hash = record_unsigned(&repo, "legacy unsigned change");

    let change = repo.load_change(&hash).expect("load unsigned change");
    assert!(
        change.signature.is_none(),
        "unsigned change has no signature"
    );

    // Round-trip through serialize/deserialize still works.
    let mut bytes = Vec::new();
    let re_hash = change.serialize(&mut bytes).expect("serialize");
    assert_eq!(re_hash, hash);
    let (re_change, _) =
        Change::deserialize(&mut std::io::Cursor::new(&bytes)).expect("deserialize");
    assert!(re_change.signature.is_none());
}

// ═══════════════════════════════════════════════════════════════════════
// AC-5: signed and unsigned changes coexist in one repository
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn signed_and_unsigned_changes_coexist() {
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path().to_path_buf();
    let repo = Repository::init(&repo_path).expect("init");

    // Unsigned first (simulates a pre-signing change).
    add_file(&repo, &repo_path, "old.txt", "old\n");
    let old = record_unsigned(&repo, "old unsigned");

    // Then signed (new binary).
    let (signing, public) = signing_identity("carol");
    add_file(&repo, &repo_path, "new.txt", "new\n");
    let new = {
        let header = ChangeHeader::builder()
            .message("new signed")
            .author(Author::new("Test", Some("test@example.com")))
            .build();
        let outcome = repo
            .record(
                working_copy(&repo),
                header,
                RecordOptions::default().with_signing_identity(signing.clone()),
            )
            .expect("record");
        *outcome.hash()
    };

    // Both load; only the new one carries a signature.
    let old_change = repo.load_change(&old).expect("load old");
    let new_change = repo.load_change(&new).expect("load new");
    assert!(old_change.signature.is_none());
    assert!(new_change.signature.is_some());

    // The signature verifies out-of-band.
    verify_change_signature(new_change.signature.as_ref().unwrap(), &public, &new)
        .expect("verify signed change");

    // History shows both.
    let history = repo
        .log(atomic_repository::history::HistoryOptions::default())
        .expect("log");
    let hashes: Vec<Hash> = history.into_iter().map(|e| e.hash).collect();
    assert!(hashes.contains(&old));
    assert!(hashes.contains(&new));
}

// ═══════════════════════════════════════════════════════════════════════
// Revise: each rewritten change is signed as its author
// ═══════════════════════════════════════════════════════════════════════

struct Member {
    identity: Identity,
    keypair: KeyPair,
}

impl Member {
    fn new(name: &str) -> Self {
        let keypair = KeyPair::generate();
        Self {
            identity: Identity::new(name, &keypair),
            keypair,
        }
    }

    fn author(&self) -> Author {
        Author::with_identity(
            &self.identity.name,
            self.identity.email.clone(),
            self.identity.public_key_base32(),
        )
    }

    fn signing(&self) -> SigningIdentity {
        SigningIdentity {
            signer_did: did_for_public_key(&self.identity.public_key),
            secret_key: *self.keypair.secret.as_bytes(),
        }
    }

    fn key(&self) -> [u8; 32] {
        *self.identity.public_key.as_bytes()
    }
}

fn key_holder(store: &IdentityStore, member: &Member) {
    store
        .save_with_keypair(&member.identity, &member.keypair, None)
        .expect("save identity with its key");
}

/// Record a change authored and signed by `member`, as that member's own
/// `atomic record` would have.
fn record_as(
    repo: &Repository,
    repo_path: &Path,
    member: Option<&Member>,
    message: &str,
    content: &str,
) -> Hash {
    write(&repo_path.join("notes.txt"), content);
    let mut header = ChangeHeader::builder().message(message);
    let mut options = RecordOptions::default();
    if let Some(member) = member {
        header = header.author(member.author());
        options = options.with_signing_identity(member.signing());
    }
    *repo
        .record(working_copy(repo), header.build(), options)
        .expect("record")
        .hash()
}

fn signed_by(repo: &Repository, hash: &Hash, key: &[u8; 32]) {
    let change = repo.load_change(hash).expect("load change");
    let signature = change.signature.as_ref().expect("the change is signed");
    verify_change_signature(signature, key, hash).expect("the signature verifies");
}

fn unsigned(repo: &Repository, hash: &Hash) -> Change {
    let change = repo.load_change(hash).expect("load change");
    assert!(change.signature.is_none(), "the change is unsigned");
    change
}

fn write(path: &Path, content: &str) {
    fs::write(path, content).expect("write file");
}

#[test]
fn a_revise_signs_each_rewritten_change_as_its_author() {
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path();
    let mut repo = Repository::init(repo_path).expect("init");
    let mut store = IdentityStore::open(&temp.path().join("identities")).unwrap();
    let alice = Member::new("alice");
    let bob = Member::new("bob");
    key_holder(&store, &alice);
    key_holder(&store, &bob);
    store.set_default(&alice.identity.id).unwrap();
    add_file(&repo, repo_path, "notes.txt", "start\n");

    // Alice's change, with bob's building on it.
    let first = record_as(
        &repo,
        repo_path,
        Some(&alice),
        "alice's change",
        "alice edited\n",
    );
    let second = record_as(
        &repo,
        repo_path,
        Some(&bob),
        "bob builds on it",
        "bob edited\n",
    );

    // Rewording alice's change re-records bob's above it. Alice is the host's
    // default identity, yet bob's re-recorded change is signed with bob's
    // key: the header is his.
    let outcome = repo
        .revise_change(
            &first,
            "alice's change, reworded",
            None,
            None,
            &ChangeSigner::Local(store),
        )
        .expect("revise");
    assert!(outcome.unsigned.is_empty(), "every rewrite is signed");
    signed_by(&repo, &outcome.new_hash, &alice.key());
    assert_eq!(outcome.reinserted.len(), 1);
    assert_ne!(
        outcome.reinserted[0], second,
        "bob's change was re-recorded"
    );
    signed_by(&repo, &outcome.reinserted[0], &bob.key());
    assert_eq!(
        repo.load_change(&outcome.reinserted[0])
            .unwrap()
            .hashed
            .header
            .authors,
        vec![bob.author()]
    );
    // The original change keeps its own signature.
    signed_by(&repo, &first, &alice.key());
}

#[test]
fn a_revise_leaves_an_author_whose_key_is_not_here_unsigned_and_says_so() {
    let temp = TempDir::new().unwrap();
    let repo_path = temp.path();
    let mut repo = Repository::init(repo_path).expect("init");
    let mut store = IdentityStore::open(&temp.path().join("identities")).unwrap();
    let alice = Member::new("alice");
    key_holder(&store, &alice);
    store.set_default(&alice.identity.id).unwrap();
    add_file(&repo, repo_path, "notes.txt", "start\n");

    // Carol signed her change on her own host. Alice's key is here, but alice
    // must not sign under carol's name: the rewrite is unsigned, keeps carol
    // as author, and the outcome says why.
    let carol = Member::new("carol");
    let hers = record_as(
        &repo,
        repo_path,
        Some(&carol),
        "carol's change",
        "carol edited\n",
    );
    let outcome = repo
        .revise_change(
            &hers,
            "reworded here",
            None,
            None,
            &ChangeSigner::Local(store),
        )
        .expect("revise");
    assert_eq!(
        outcome.unsigned,
        vec![(outcome.new_hash, UnsignedReason::AuthorKeyUnavailable)]
    );
    assert_eq!(
        unsigned(&repo, &outcome.new_hash).hashed.header.authors,
        vec![carol.author()]
    );
    assert!(outcome.reinserted.is_empty());

    // A bare `--author` makes no key claim, so the default identity signs.
    let store = IdentityStore::open(&temp.path().join("identities")).unwrap();
    let outcome = repo
        .revise_change(
            &outcome.new_hash,
            "reworded as dan",
            Some(Author::new("dan", Some("dan@example.com"))),
            None,
            &ChangeSigner::Local(store),
        )
        .expect("revise");
    assert!(outcome.unsigned.is_empty());
    signed_by(&repo, &outcome.new_hash, &alice.key());
}

#[test]
fn the_repository_signs_only_with_the_signer_it_is_given() {
    // The host has a default identity with a key. The repository layer never
    // reaches for it on its own: without a signer every rewrite is unsigned.
    struct Relocated(Option<std::ffi::OsString>);
    impl Drop for Relocated {
        fn drop(&mut self) {
            match &self.0 {
                Some(value) => std::env::set_var("ATOMIC_CONFIG_DIR", value),
                None => std::env::remove_var("ATOMIC_CONFIG_DIR"),
            }
        }
    }
    let temp = TempDir::new().unwrap();
    let _relocated = Relocated(std::env::var_os("ATOMIC_CONFIG_DIR"));
    std::env::set_var("ATOMIC_CONFIG_DIR", temp.path().join("config"));
    let mut store = IdentityStore::open_default().unwrap();
    let alice = Member::new("alice");
    key_holder(&store, &alice);
    store.set_default(&alice.identity.id).unwrap();

    let repo_path = temp.path().join("repo");
    let mut repo = Repository::init(&repo_path).expect("init");
    add_file(&repo, &repo_path, "notes.txt", "start\n");
    let first = record_as(
        &repo,
        &repo_path,
        Some(&alice),
        "signed when recorded",
        "edited\n",
    );
    signed_by(&repo, &first, &alice.key());

    let reworded = repo
        .reword_change(&first, "reworded unsigned", None)
        .expect("reword");
    unsigned(&repo, &reworded.new_hash);
    let revised = repo
        .revise_change(
            &reworded.new_hash,
            "revised unsigned",
            None,
            Some(vec!["notes.txt".into()]),
            &ChangeSigner::Unsigned,
        )
        .expect("revise");
    assert_eq!(
        revised.unsigned,
        vec![(revised.new_hash, UnsignedReason::NoSigningIdentity)]
    );
    unsigned(&repo, &revised.new_hash);
}
