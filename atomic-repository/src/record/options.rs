//! Record options and configuration types.
//!
//! This module contains the [`RecordOptions`] builder for controlling
//! which files are recorded and how they are processed.

use atomic_canonical::did::did_for_public_key;
use atomic_core::change::{Author, Encoding, Provenance};
use atomic_core::diff::Algorithm;
use atomic_core::record::workflow::{
    AssemblyOptions, GlobalizeOptions, RecordingOptions as CoreRecordingOptions,
};
use atomic_identity::{IdentityStore, IdentityUsage};

/// Options for recording changes.
///
/// Controls which files are recorded and how they are processed.
///
/// # Example
///
/// ```rust
/// use atomic_repository::record::RecordOptions;
/// use atomic_core::diff::Algorithm;
///
/// let options = RecordOptions::new()
///     .with_algorithm(Algorithm::Patience)
///     .with_all(true)
///     .message("Fix bug in parser");
///
/// assert_eq!(options.algorithm(), Algorithm::Patience);
/// assert!(options.all());
/// ```
#[derive(Debug, Clone)]
pub struct RecordOptions {
    /// Specific paths to record (empty = all modified files).
    paths: Vec<String>,

    /// Whether to record all changes (ignore paths filter).
    all: bool,

    /// Whether untracked files should be included as additions.
    ///
    /// Kept separate from `all` because internal callers commonly use `all` to
    /// mean every already-tracked change, while CLI `record --all` opts into
    /// untracked discovery explicitly.
    include_untracked: bool,

    /// Diff algorithm to use.
    algorithm: Algorithm,

    /// Default encoding for new files.
    default_encoding: Encoding,

    /// Maximum file size to diff (bytes).
    max_file_size: u64,

    /// Whether to skip binary files.
    skip_binary: bool,

    /// Whether to record empty files.
    record_empty_files: bool,

    /// Number of context lines for display.
    context_lines: usize,

    /// View to record to (None = current view).
    view: Option<String>,

    /// Change message (can also be set in header).
    message: Option<String>,

    /// Whether to apply the change after recording.
    apply_after_record: bool,

    /// Whether to save the change to the store.
    save_to_store: bool,

    /// Whether to refresh the file index after applying the recorded change.
    update_file_index: bool,

    /// Whether to deflate vault working-copy files after recording.
    sync_vault: bool,

    /// Whether to enrich the knowledge graph for the newly recorded change.
    enrich_kg: bool,

    /// Unhashed data carried on the recorded change (the agent's condensed
    /// transcript, reasoning) — attached before the change is serialized, so
    /// it rides BOTH the local change store and a remote sandbox's
    /// `SubmitChange` bytes. Outside the content hash by construction: the
    /// change's identity is unaffected.
    unhashed: Option<serde_json::Value>,

    /// AI provenance information for this change.
    ///
    /// When recording AI-assisted changes, this captures metadata about
    /// the AI involvement (vendor, model, tokens, cost, etc.).
    provenance: Vec<Provenance>,

    /// Opaque metadata bytes to store in `HashedChange.metadata`.
    ///
    /// These bytes become part of the change's cryptographic hash, making
    /// them tamper-evident. Used by `atomic-agent` to embed the
    /// `SessionEnvelope` (turn number, session ID, timing, files) so that
    /// session structure is part of the change's identity.
    ///
    /// Empty by default — most non-agent recordings don't need this.
    metadata_bytes: Vec<u8>,

    /// Whether to allow recording files that still contain conflict markers.
    ///
    /// Defaults to `false`: `record` refuses a file whose on-disk content
    /// carries `>>>>>>>`/`=======`/`<<<<<<<` markers, so a merge conflict is
    /// resolved before it is baked into history. Set true to override (for
    /// the rare case where such lines are legitimate content).
    allow_conflict_markers: bool,

    /// Whether to detect raw filesystem renames by matching deleted tracked
    /// files with byte-identical untracked files.
    ///
    /// Defaults to `true`. Internal callers that already know every path they
    /// intend to record may disable this to avoid an unrelated untracked scan.
    detect_raw_renames: bool,

    /// Explicit name-conflict resolution targets (::15 blocker support, the
    /// user's "Preserve current files" decision): these paths are resolved
    /// as name conflicts even when the working bytes match MULTIPLE alive
    /// claimants — the surviving claimant is the canonical TREE-bound
    /// incarnation among the byte-equal sides, so the resolution preserves
    /// the current working content and retains every competing recorded
    /// incarnation (the supersede is append-only metadata).
    resolve_name_conflicts: Vec<String>,

    /// Signing credentials: who signs this change, and with what key.
    ///
    /// When set, the recorded change carries a SIGNATURE section — an
    /// Ed25519 signature over the change's content hash made with the
    /// supplied secret key. When `None`, the change is recorded unsigned
    /// (legacy behavior).
    signing_identity: Option<SigningIdentity>,
}

/// Credentials for signing a recorded change.
#[derive(Debug, Clone)]
pub struct SigningIdentity {
    /// The signer's DID (`did:atomic:...`). A discovery hint only — the
    /// trust root is always the caller-resolved public key.
    pub signer_did: String,

    /// The signer's Ed25519 seed (32 bytes).
    pub secret_key: [u8; 32],
}

/// Why a change was written without a signature.
///
/// A caller that may use the host's keys learns this through a record or
/// revise outcome, so that an unsigned change is never silent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnsignedReason {
    /// No identity on this host can sign the change: none was offered to
    /// this caller, or no default identity has a usable key.
    NoSigningIdentity,
    /// The author claims a key this host does not hold. The host never signs
    /// a change as another identity.
    AuthorKeyUnavailable,
}

/// Which identities the host may sign a change with, for one caller.
///
/// Signing keys belong to the host, so the boundary that admits a caller
/// decides whether to offer them: a trusted in-process caller gets the host's
/// identity store ([`ChangeSigner::host`]), and a request that arrived over a
/// transport, or that carries a restricted credential, gets
/// [`ChangeSigner::Unsigned`].
#[derive(Default)]
pub enum ChangeSigner {
    /// The host signs nothing for this caller.
    #[default]
    Unsigned,
    /// The host's identity store. A change is signed as its author.
    Local(IdentityStore),
}

impl ChangeSigner {
    /// The host's default identity store, when there is one. Opening it
    /// creates nothing.
    pub fn host() -> Self {
        IdentityStore::open_default_existing().map_or(Self::Unsigned, Self::Local)
    }

    /// The signer for a change authored by `author`; `None` leaves it unsigned.
    ///
    /// A signature must come from the key the header claims, so the author
    /// decides:
    ///
    /// * An author that claims a public key ([`Author::identity`]) is signed by
    ///   that key and no other: the identity in the store that holds it, when
    ///   its keypair is on this host. A signature by any other key would
    ///   contradict the header, so an author whose key is not here is left
    ///   unsigned rather than signed as someone else.
    /// * An author that claims no key — a bare `--author` name, or no author at
    ///   all — is signed by the store's default identity, as
    ///   `atomic record --author` is.
    ///
    /// # Examples
    ///
    /// ```no_run
    /// use atomic_core::change::Author;
    /// use atomic_repository::record::ChangeSigner;
    ///
    /// # fn main() {
    /// let store = atomic_identity::IdentityStore::open_default_existing().unwrap();
    /// let signer = ChangeSigner::Local(store);
    /// let bare = Author::new("Ada Lovelace", Some("ada@example.com"));
    /// // Signed by the store's default identity, when it has a key.
    /// let signing = signer.for_author(Some(&bare));
    /// assert_eq!(signing.is_some(), signer.for_author(None).is_some());
    /// # }
    /// ```
    pub fn for_author(&self, author: Option<&Author>) -> Option<SigningIdentity> {
        self.for_author_in(author, None)
    }

    /// The signer for a change authored by `author`, where an author with no
    /// key claim is signed by the default identity for `usage` when one is
    /// given, as `atomic record --author --usage` does. See
    /// [`Self::for_author`], which is this without a usage context.
    pub fn for_author_in(
        &self,
        author: Option<&Author>,
        usage: Option<&IdentityUsage>,
    ) -> Option<SigningIdentity> {
        let store = match self {
            Self::Unsigned => return None,
            Self::Local(store) => store,
        };
        let identity = match author.and_then(|author| author.identity.as_deref()) {
            Some(key) => store
                .list()
                .ok()?
                .into_iter()
                .find(|identity| identity.public_key_base32() == key)?,
            None => match usage {
                Some(usage) => store.get_default_for_usage(usage).ok()??,
                None => store.get_default().ok()??,
            },
        };
        // A verification-only identity has no secret key on disk: it cannot sign.
        let keypair = store.load_keypair(&identity.id, None).ok()?;
        Some(SigningIdentity {
            signer_did: did_for_public_key(&identity.public_key),
            secret_key: *keypair.secret.as_bytes(),
        })
    }

    /// Why a change authored by `author` gets no signature from this signer.
    pub fn unmet(&self, author: Option<&Author>) -> UnsignedReason {
        match self {
            Self::Unsigned => UnsignedReason::NoSigningIdentity,
            Self::Local(_) if author.is_some_and(|author| author.identity.is_some()) => {
                UnsignedReason::AuthorKeyUnavailable
            }
            Self::Local(_) => UnsignedReason::NoSigningIdentity,
        }
    }
}

impl RecordOptions {
    /// Default maximum file size (10 MB).
    pub const DEFAULT_MAX_FILE_SIZE: u64 = 10 * 1024 * 1024;

    /// Default number of context lines.
    pub const DEFAULT_CONTEXT_LINES: usize = 3;

    /// Create new options with defaults.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set specific paths to record.
    ///
    /// When paths are specified, only changes in those files will be recorded.
    /// Other modified files will be ignored.
    #[must_use]
    pub fn paths(mut self, paths: Vec<impl Into<String>>) -> Self {
        self.paths = paths.into_iter().map(Into::into).collect();
        self
    }

    /// Add a single path to record.
    #[must_use]
    pub fn add_path(mut self, path: impl Into<String>) -> Self {
        self.paths.push(path.into());
        self
    }

    /// Set whether to record all changes.
    ///
    /// When true, ignores the paths filter and records all modified files.
    #[must_use]
    pub fn with_all(mut self, all: bool) -> Self {
        self.all = all;
        self
    }

    /// Set whether untracked files should be included as additions.
    #[must_use]
    pub fn include_untracked(mut self, include: bool) -> Self {
        self.include_untracked = include;
        self
    }

    /// Set the diff algorithm.
    #[must_use]
    pub fn with_algorithm(mut self, algorithm: Algorithm) -> Self {
        self.algorithm = algorithm;
        self
    }

    /// Set the default encoding for new files.
    #[must_use]
    pub fn with_default_encoding(mut self, encoding: Encoding) -> Self {
        self.default_encoding = encoding;
        self
    }

    /// Set maximum file size for diffing. Files larger than this are treated as binary.
    #[must_use]
    pub fn with_max_file_size(mut self, size: u64) -> Self {
        self.max_file_size = size;
        self
    }

    /// Set whether to skip binary files.
    #[must_use]
    pub fn with_skip_binary(mut self, skip: bool) -> Self {
        self.skip_binary = skip;
        self
    }

    /// Set whether to record empty files.
    #[must_use]
    pub fn record_empty_files(mut self, record: bool) -> Self {
        self.record_empty_files = record;
        self
    }

    /// Set the number of context lines.
    #[must_use]
    pub fn context_lines(mut self, lines: usize) -> Self {
        self.context_lines = lines;
        self
    }

    /// Set the target view. If not set, uses the current view.
    #[must_use]
    pub fn view(mut self, view: impl Into<String>) -> Self {
        self.view = Some(view.into());
        self
    }

    /// Set the change message.
    #[must_use]
    pub fn message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Set whether to apply the change after recording. Default is true.
    #[must_use]
    pub fn apply_after_record(mut self, apply: bool) -> Self {
        self.apply_after_record = apply;
        self
    }

    /// Set whether to save the change to the store. Default is true.
    #[must_use]
    pub fn save_to_store(mut self, save: bool) -> Self {
        self.save_to_store = save;
        self
    }

    /// Set whether to refresh the file index after applying the recorded change.
    ///
    /// Defaults to true for normal user records. Agent hooks may disable this
    /// to keep turn-end latency low.
    #[must_use]
    pub fn update_file_index(mut self, update: bool) -> Self {
        self.update_file_index = update;
        self
    }

    /// Set whether to deflate vault working-copy files after recording.
    ///
    /// Defaults to true for normal user records. Agent hooks may disable this
    /// because vault sync is best-effort maintenance, not required for the
    /// recorded change itself.
    #[must_use]
    pub fn sync_vault(mut self, sync: bool) -> Self {
        self.sync_vault = sync;
        self
    }

    /// Attach unhashed data to the recorded change — the agent's condensed
    /// transcript and reasoning. Applied before serialization, so it rides
    /// the local change store's file AND a remote sandbox's SubmitChange
    /// bytes. The content hash is unaffected (the section is unhashed).
    #[must_use]
    pub fn with_unhashed(mut self, unhashed: serde_json::Value) -> Self {
        self.unhashed = Some(unhashed);
        self
    }

    /// Set whether to enrich the knowledge graph after recording.
    ///
    /// Defaults to true for normal user records. Agent hooks may disable this
    /// so enrichment can happen explicitly instead of blocking Stop hooks.
    #[must_use]
    pub fn enrich_kg(mut self, enrich: bool) -> Self {
        self.enrich_kg = enrich;
        self
    }

    /// Set opaque metadata bytes for `HashedChange.metadata`.
    ///
    /// These bytes are included in the change's cryptographic hash,
    /// making them tamper-evident. Used by `atomic-agent` to embed
    /// the `SessionEnvelope` (turn number, session ID, timing, files).
    #[must_use]
    pub fn metadata_bytes(mut self, bytes: Vec<u8>) -> Self {
        self.metadata_bytes = bytes;
        self
    }

    /// Get the metadata bytes.
    #[must_use]
    pub fn get_metadata_bytes(&self) -> &[u8] {
        &self.metadata_bytes
    }

    /// Set whether to allow recording files that contain conflict markers.
    #[must_use]
    pub fn allow_conflict_markers(mut self, allow: bool) -> Self {
        self.allow_conflict_markers = allow;
        self
    }

    /// Explicit name-conflict resolution targets: the named paths are
    /// resolved as name conflicts (append-only supersede of the losing
    /// claims) with the canonical TREE-bound claimant among the working-
    /// byte-equal sides surviving. See the field docs.
    #[must_use]
    pub fn resolve_name_conflicts(mut self, paths: Vec<String>) -> Self {
        self.resolve_name_conflicts = paths;
        self
    }

    /// The explicit name-conflict resolution targets.
    #[must_use]
    pub fn get_resolve_name_conflicts(&self) -> &[String] {
        &self.resolve_name_conflicts
    }

    /// Get whether recording marker-laden files is allowed.
    #[must_use]
    pub fn get_allow_conflict_markers(&self) -> bool {
        self.allow_conflict_markers
    }

    /// Set whether raw filesystem renames should be detected.
    #[must_use]
    pub fn detect_raw_renames(mut self, detect: bool) -> Self {
        self.detect_raw_renames = detect;
        self
    }

    /// Get whether raw filesystem rename detection is enabled.
    #[must_use]
    pub fn get_detect_raw_renames(&self) -> bool {
        self.detect_raw_renames
    }

    /// Set AI provenance information for this change.
    ///
    /// Use this when recording changes that were assisted by AI tools.
    /// The provenance information will be stored in the change and included
    /// in its cryptographic hash.
    #[must_use]
    pub fn provenance(mut self, provenance: Vec<Provenance>) -> Self {
        self.provenance = provenance;
        self
    }

    /// Add a single provenance entry.
    #[must_use]
    pub fn add_provenance(mut self, entry: Provenance) -> Self {
        self.provenance.push(entry);
        self
    }

    // Getters

    /// Get the paths to record.
    #[must_use]
    pub fn get_paths(&self) -> &[String] {
        &self.paths
    }

    /// Get whether to record all changes.
    #[must_use]
    pub fn all(&self) -> bool {
        self.all
    }

    /// Get whether untracked files should be included as additions.
    #[must_use]
    pub fn get_include_untracked(&self) -> bool {
        self.include_untracked
    }

    /// Get the diff algorithm.
    #[must_use]
    pub fn algorithm(&self) -> Algorithm {
        self.algorithm
    }

    /// Get the default encoding.
    #[must_use]
    pub fn default_encoding(&self) -> Encoding {
        self.default_encoding
    }

    /// Get the maximum file size.
    #[must_use]
    pub fn max_file_size(&self) -> u64 {
        self.max_file_size
    }

    /// Get whether to skip binary files.
    #[must_use]
    pub fn skip_binary(&self) -> bool {
        self.skip_binary
    }

    /// Get whether to record empty files.
    #[must_use]
    pub fn get_record_empty_files(&self) -> bool {
        self.record_empty_files
    }

    /// Get the number of context lines.
    #[must_use]
    pub fn get_context_lines(&self) -> usize {
        self.context_lines
    }

    /// Get the target view.
    #[must_use]
    pub fn get_view(&self) -> Option<&str> {
        self.view.as_deref()
    }

    /// Get the change message.
    #[must_use]
    pub fn get_message(&self) -> Option<&str> {
        self.message.as_deref()
    }

    /// Get whether to apply after recording.
    #[must_use]
    pub fn get_apply_after_record(&self) -> bool {
        self.apply_after_record
    }

    /// Get whether to save to store.
    #[must_use]
    pub fn get_save_to_store(&self) -> bool {
        self.save_to_store
    }

    /// Get whether to refresh the file index after applying.
    #[must_use]
    pub fn get_update_file_index(&self) -> bool {
        self.update_file_index
    }

    /// Get whether to deflate vault working-copy files after recording.
    #[must_use]
    pub fn get_sync_vault(&self) -> bool {
        self.sync_vault
    }

    /// Get whether to enrich the knowledge graph after recording.
    #[must_use]
    pub fn get_enrich_kg(&self) -> bool {
        self.enrich_kg
    }

    /// Get the AI provenance information.
    #[must_use]
    /// The unhashed data to carry on the recorded change, if any.
    pub fn get_unhashed(&self) -> Option<&serde_json::Value> {
        self.unhashed.as_ref()
    }

    pub fn get_provenance(&self) -> &[Provenance] {
        &self.provenance
    }

    /// Check if this change has AI provenance.
    #[must_use]
    pub fn has_provenance(&self) -> bool {
        !self.provenance.is_empty()
    }

    /// Check if a path should be included based on the configured paths filter.
    #[must_use]
    pub fn should_include(&self, path: &str) -> bool {
        if self.all || self.paths.is_empty() {
            return true;
        }
        self.paths
            .iter()
            .any(|p| path == p || path.starts_with(&format!("{}/", p)))
    }

    /// Convert to core recording options.
    #[must_use]
    pub fn to_core_options(&self) -> CoreRecordingOptions {
        CoreRecordingOptions::new()
            .algorithm(self.algorithm)
            .default_encoding(self.default_encoding)
            .max_file_size(self.max_file_size as usize)
            .skip_binary(self.skip_binary)
            .record_empty_files(self.record_empty_files)
            .context_lines(self.context_lines)
    }

    /// Convert to assembly options.
    #[must_use]
    pub fn to_assembly_options(&self) -> AssemblyOptions {
        // CB-9C: the assembled change must carry the full tracked content —
        // the 500 MB opaque-binary corpus exceeds the default 100 MB
        // assembly content cap, and an import refusal for a tracked blob is
        // exactly the silent-loss class the corpus forbids. The record-side
        // file-size policy still governs ordinary local records; assembly
        // follows this option's file-size budget when it is set, otherwise
        // the default applies.
        let assembly = {
            let bytes_budget = self.max_file_size.saturating_mul(4).max(1024 * 1024);
            AssemblyOptions::new().max_content_size(bytes_budget as usize)
        };
        assembly
            .include_empty_files(self.record_empty_files)
            .globalize_options(
                GlobalizeOptions::new()
                    .with_include_empty_files(self.record_empty_files)
                    .with_default_encoding(self.default_encoding),
            )
            .provenance(self.provenance.clone())
            .metadata_bytes(self.metadata_bytes.clone())
    }
}

impl Default for RecordOptions {
    fn default() -> Self {
        Self {
            unhashed: None,
            paths: Vec::new(),
            all: false,
            include_untracked: false,
            algorithm: Algorithm::Myers,
            default_encoding: Encoding::Utf8,
            metadata_bytes: Vec::new(),
            max_file_size: Self::DEFAULT_MAX_FILE_SIZE,
            skip_binary: false,
            record_empty_files: true,
            context_lines: Self::DEFAULT_CONTEXT_LINES,
            view: None,
            message: None,
            apply_after_record: true,
            save_to_store: true,
            update_file_index: true,
            sync_vault: true,
            enrich_kg: true,
            provenance: Vec::new(),
            allow_conflict_markers: false,
            detect_raw_renames: true,
            resolve_name_conflicts: Vec::new(),
            signing_identity: None,
        }
    }
}

impl RecordOptions {
    /// Set the signing identity for this change.
    ///
    /// When set, the recorded change carries an Ed25519 signature over its
    /// content hash. See [`SigningIdentity`].
    pub fn with_signing_identity(mut self, signing: SigningIdentity) -> Self {
        self.signing_identity = Some(signing);
        self
    }

    /// The signing identity, if configured.
    pub fn signing_identity(&self) -> Option<&SigningIdentity> {
        self.signing_identity.as_ref()
    }
}

#[cfg(test)]
mod change_signer_tests {
    use super::*;
    use atomic_identity::{Identity, KeyPair};

    struct Member {
        identity: Identity,
        keypair: KeyPair,
    }

    fn member(name: &str) -> Member {
        let keypair = KeyPair::generate();
        let identity = Identity::new(name, &keypair);
        Member { identity, keypair }
    }

    /// An author claiming `identity`'s public key.
    fn claiming(identity: &Identity) -> Author {
        Author::with_identity(&identity.name, None::<String>, identity.public_key_base32())
    }

    /// An author with no key claim, as a bare `--author` name gives.
    fn bare(name: &str) -> Author {
        Author::new(name, None::<String>)
    }

    fn seed_of(member: &Member) -> [u8; 32] {
        *member.keypair.secret.as_bytes()
    }

    #[test]
    fn an_author_is_signed_by_the_key_it_claims_and_only_that_key() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = IdentityStore::open(&dir.path().join("identities")).unwrap();
        let alice = member("alice");
        let bob = member("bob");
        let carol = member("carol");
        for keyed in [&alice, &bob] {
            store
                .save_with_keypair(&keyed.identity, &keyed.keypair, None)
                .unwrap();
        }
        // Known by public key only: no secret key on this host.
        store.save(&carol.identity).unwrap();
        store.set_default(&alice.identity.id).unwrap();
        let signer = ChangeSigner::Local(store);

        // Bob claims his own key while alice is the default: bob's key signs.
        let signing = signer.for_author(Some(&claiming(&bob.identity))).unwrap();
        assert_eq!(signing.secret_key, seed_of(&bob));
        assert_eq!(
            signing.signer_did,
            did_for_public_key(&bob.identity.public_key)
        );

        // No key claim: the default identity signs, as `atomic record --author` does.
        let signing = signer.for_author(Some(&bare("dan"))).unwrap();
        assert_eq!(signing.secret_key, seed_of(&alice));
        let signing = signer.for_author(None).unwrap();
        assert_eq!(signing.secret_key, seed_of(&alice));

        // A claimed key this host does not hold, or cannot use, signs nothing
        // — and nobody signs in its place.
        let elsewhere = member("elsewhere");
        for author in [&claiming(&elsewhere.identity), &claiming(&carol.identity)] {
            assert!(signer.for_author(Some(author)).is_none());
            assert_eq!(
                signer.unmet(Some(author)),
                UnsignedReason::AuthorKeyUnavailable
            );
        }
        assert_eq!(signer.unmet(None), UnsignedReason::NoSigningIdentity);
    }

    #[test]
    fn without_a_default_identity_only_a_claimed_key_signs() {
        let dir = tempfile::tempdir().unwrap();
        let store = IdentityStore::open(&dir.path().join("identities")).unwrap();
        let bob = member("bob");
        store
            .save_with_keypair(&bob.identity, &bob.keypair, None)
            .unwrap();
        let signer = ChangeSigner::Local(store);

        let signing = signer.for_author(Some(&claiming(&bob.identity))).unwrap();
        assert_eq!(signing.secret_key, seed_of(&bob));
        assert!(signer.for_author(Some(&bare("dan"))).is_none());
        assert_eq!(
            signer.unmet(Some(&bare("dan"))),
            UnsignedReason::NoSigningIdentity
        );
        assert!(signer.for_author(None).is_none());
    }

    #[test]
    fn a_bare_author_is_signed_by_the_usage_contexts_default_when_one_is_given() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = IdentityStore::open(&dir.path().join("identities")).unwrap();
        let alice = member("alice");
        let work = member("alice-work");
        let bob = member("bob");
        for keyed in [&alice, &work, &bob] {
            store
                .save_with_keypair(&keyed.identity, &keyed.keypair, None)
                .unwrap();
        }
        store.set_default(&alice.identity.id).unwrap();
        store
            .set_default_for_usage(&IdentityUsage::Work, &work.identity.id)
            .unwrap();
        let signer = ChangeSigner::Local(store);
        let dan = bare("dan");

        let signing = signer
            .for_author_in(Some(&dan), Some(&IdentityUsage::Work))
            .unwrap();
        assert_eq!(signing.secret_key, seed_of(&work));
        // Without a context, or with one that has no default of its own, the
        // global default signs.
        for usage in [None, Some(&IdentityUsage::Community)] {
            let signing = signer.for_author_in(Some(&dan), usage).unwrap();
            assert_eq!(signing.secret_key, seed_of(&alice));
        }
        // An author's own key claim still decides, whatever the context.
        let signing = signer
            .for_author_in(Some(&claiming(&bob.identity)), Some(&IdentityUsage::Work))
            .unwrap();
        assert_eq!(signing.secret_key, seed_of(&bob));
    }

    #[test]
    fn a_caller_the_host_does_not_sign_for_gets_no_signature() {
        let signer = ChangeSigner::Unsigned;
        let bob = member("bob");
        assert!(signer.for_author(Some(&claiming(&bob.identity))).is_none());
        assert!(signer.for_author(None).is_none());
        assert_eq!(
            signer.unmet(Some(&claiming(&bob.identity))),
            UnsignedReason::NoSigningIdentity
        );
    }
}
