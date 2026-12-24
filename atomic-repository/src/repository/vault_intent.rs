//! Vault intent lifecycle: create, list, show, update, link.
//!
//! Intents are units of work (like JIRA issues) with auto-generated
//! IDs in the format PREFIX-N (e.g., "PIMO-1", "ATOM-42").
//! The prefix is derived from the project directory name.
//!
//! Intent paths are view-scoped and session-scoped:
//! `intents/<view_name>/<session_id>/<turn_id>/intent.md`
//!
//! When session/turn info is unavailable (manual CLI usage),
//! paths fall back to: `intents/<view_name>/_manual/<N>/intent.md`
//!
//! The intent scaffold template lives at `atomic-repository/vault/templates/intent.md`.

/// Intent scaffold template. `{{title}}` is replaced with the actual title.
const INTENT_TEMPLATE: &str = include_str!("../../vault/templates/intent.md");

use super::*;
use atomic_core::pristine::vault::{
    IntentSummary, VaultEntry, VaultEntryType, VaultManifest, HUMAN_KEY_SEP,
};
use atomic_core::pristine::{VaultMutTxnT, VaultTxnT};
use std::fs;

/// Options for creating a new intent.
#[derive(Debug, Clone)]
pub struct IntentCreateOptions {
    /// Title of the intent (required).
    pub title: String,
    /// Priority: low, medium, high, critical. Defaults to "medium".
    pub priority: Option<String>,
    /// Initial assignee.
    pub assignee: Option<String>,
    /// Labels/tags for categorization.
    pub labels: Vec<String>,
    /// Agent session ID (if running inside an agent session).
    pub session_id: Option<String>,
    /// Turn number within the session (if running inside an agent session).
    pub turn_id: Option<u32>,
    /// Classification (an `INTENT_KIND` member: `feature`/`review`/`bug`/
    /// `chore`/`remediation`). `None` ⇒ the default `feature`, which is omitted
    /// from the intent's frontmatter so ordinary intents stay hash-stable.
    pub kind: Option<String>,
}

/// Result of creating an intent.
#[derive(Debug, Clone)]
pub struct IntentCreateResult {
    /// The human display key (e.g., "PIMO::lee-faus::3").
    pub id: String,
    /// The stable primary identity (ULID).
    pub uid: String,
    /// Vault-relative path to the intent directory.
    pub intent_dir: String,
    /// Vault-relative path to the intent.md file.
    pub intent_file: String,
    /// The view the intent was created on.
    pub view_name: String,
}

/// Result of deleting an intent.
#[derive(Debug, Clone)]
pub struct IntentDeleteResult {
    /// The normalized intent ID that was deleted.
    pub id: String,
    /// Vault-relative path to the removed intent.md file.
    pub intent_file: String,
}

/// Options for updating an intent.
///
/// `content` replaces the intent's Markdown body. When it is `None`, the
/// existing body is preserved unchanged.
#[derive(Debug, Clone, Default)]
pub struct IntentUpdateOptions {
    /// New status (backlog, planned, in-progress, review, done).
    pub status: Option<String>,
    /// New assignee.
    pub assignee: Option<String>,
    /// New priority.
    pub priority: Option<String>,
    /// New title.
    pub title: Option<String>,
    /// Replace the source-memory RDF ids that informed this Intent.
    pub informed_by: Option<Vec<String>>,
    /// New Markdown body content. When `None`, the existing body is kept.
    pub content: Option<String>,
    /// Icebox reason. When set, persists `icebox_reason` and stamps
    /// `iceboxed_at` (normally accompanies `status = icebox`).
    pub reason: Option<String>,
    /// Allow rewriting the body after the intent has started or been linked.
    pub force: bool,
}

/// Info for listing intents.
#[derive(Debug, Clone)]
pub struct IntentInfo {
    pub id: String,
    pub title: String,
    pub status: String,
    pub priority: String,
    pub assignee: Option<String>,
    pub goals: u32,
    pub blocked_by: Vec<String>,
}

impl Repository {
    /// Create a new vault intent.
    ///
    /// Allocates a JIRA-style ID (e.g., "PIMO-1") and creates an intent
    /// directory with an `intent.md` scaffold.
    ///
    /// The prefix is derived from the project directory name on first use
    /// (first 4 alphanumeric chars, uppercased).
    ///
    /// Intent paths are view-scoped and session-scoped:
    /// `intents/<view>/<session>/<turn>/intent.md`
    pub fn vault_intent_create(
        &self,
        options: IntentCreateOptions,
    ) -> Result<IntentCreateResult, RepositoryError> {
        self.vault_intent_create_with_key(options, None)
    }

    /// Create a new vault intent, with an optional caller-supplied human key.
    ///
    /// The human key is decided against the WHOLE repository state, never
    /// just the current view's slice: the manifest summaries of every view,
    /// every intent entry in the database (covering rows the manifest has
    /// not reconciled yet), and the per-author counters — which survive
    /// deletes, so a sequence number is never reused after `intent delete`.
    ///
    /// `explicit_key` is a full `PROJECT::author::seq` key. When it is
    /// `None` (the common path — including the service-side RPC), the next
    /// free sequence is assigned here. When a key IS supplied it is
    /// verified against that same full state, and a collision is a loud
    /// error ([`RepositoryError::IntentKeyExists`]), never a silent
    /// duplicate: a duplicated key would register only on the creating
    /// view and be invisible to every other one.
    pub fn vault_intent_create_with_key(
        &self,
        options: IntentCreateOptions,
        explicit_key: Option<&str>,
    ) -> Result<IntentCreateResult, RepositoryError> {
        if !self.has_vault()? {
            return Err(RepositoryError::InvalidOperation {
                message: "Vault not initialized. Run `atomic vault init` first.".to_string(),
            });
        }

        let priority = options.priority.unwrap_or_else(|| "medium".to_string());
        // Classification, defaulting to `feature`. Stored on the summary always;
        // written to frontmatter only when non-default (so ordinary intents keep
        // no `kind` key and their canonical hashes are unchanged).
        let kind = options
            .kind
            .clone()
            .unwrap_or_else(|| "feature".to_string());
        let view_name = self.current_view().to_string();

        // Stable primary identity: a ULID. The path, URN, and KG node all key
        // off this, so it never collides regardless of team size or offline
        // work. The human key is a per-author display alias.
        let uid = ulid::Ulid::new().to_string();
        let intent_dir = self.intent_dir_for(&uid);
        let intent_file = self.intent_file_for(&uid);

        // Allocate the human key inside a write transaction.
        let human_key;
        let project;
        let seq;
        let author;

        // A remote sandbox's cache sees only its own view's slice of the
        // vault, so a locally scanned sequence cannot be unique
        // repository-wide. The serving repository assigns the key instead —
        // service-side allocation, the same number a host checkout would get
        // next. This runs BEFORE the local write transaction: the round trip
        // to the owner must not hold this cache's database lock.
        let remote_key = if explicit_key.is_none() && self.is_remote_sandbox() {
            Some(
                self.allocate_remote_intent_key(&slug_author(&self.resolve_vault_identity().name))?,
            )
        } else {
            None
        };

        {
            let mut txn = self
                .pristine
                .write_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let mut manifest = txn
                .get_vault_manifest()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;

            // The full key history this database remembers — the state a new
            // key must be unique against (see `IntentKeyHistory`).
            let history = IntentKeyHistory::scan(&txn, &manifest)?;

            // Set the project code on first use.
            //
            // `ATOMIC_PROJECT_CODE` wins when set, because the directory name
            // is not always the project's name: an agent sandbox roots the
            // repository at the sandbox directory, so the first intent created
            // inside one stamped every intent in that project `SAND::…`
            // forever (the prefix is set once and kept). Callers that know the
            // real project — an orchestrator working from a project slug — set
            // the variable and get a stable, meaningful code.
            if manifest.intent_prefix.is_empty() {
                let from_env = std::env::var("ATOMIC_PROJECT_CODE")
                    .ok()
                    .map(|v| v.trim().to_string())
                    .filter(|v| !v.is_empty());
                let project_name = match from_env {
                    Some(code) => code,
                    None => self
                        .root
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("vault")
                        .to_string(),
                };
                manifest.intent_prefix = VaultManifest::derive_intent_prefix(&project_name);
                if manifest.intent_prefix.is_empty() {
                    manifest.intent_prefix = "VAULT".to_string();
                }
            }

            match (explicit_key, remote_key) {
                (Some(key), _) => {
                    // The caller chose the key. Verify it against the FULL
                    // repository state and fail loudly on a collision — a
                    // duplicated key would silently orphan the intent from
                    // every other view.
                    let parsed = parse_human_key(key)?;
                    if history.used.contains(&parsed.key) {
                        return Err(RepositoryError::IntentKeyExists { key: parsed.key });
                    }
                    if manifest.intent_prefix.is_empty() {
                        manifest.intent_prefix = parsed.project.clone();
                    }
                    project = parsed.project;
                    author = parsed.author;
                    seq = parsed.seq;
                    human_key = parsed.key;
                }
                (None, Some(allocated)) => {
                    let parsed = parse_human_key(&allocated)?;
                    // Defense in depth: a key the owner reserved must
                    // still be free here. If it is not, the reservation
                    // and this cache disagree — refuse rather than
                    // mint a duplicate.
                    if history.used.contains(&parsed.key) {
                        return Err(RepositoryError::IntentKeyExists { key: parsed.key });
                    }
                    if manifest.intent_prefix.is_empty() {
                        manifest.intent_prefix = parsed.project.clone();
                    }
                    project = parsed.project;
                    author = parsed.author;
                    seq = parsed.seq;
                    human_key = parsed.key;
                }
                (None, None) => {
                    author = slug_author(&self.resolve_vault_identity().name);
                    project = manifest.project_code().to_string();
                    seq = history.next_free_seq(&project, &author);
                    human_key = VaultManifest::compose_human_key(&project, &author, seq);
                }
            }

            // The counter stays ahead of every key ever handed out — for an
            // explicit or owner-reserved key too — so a number is never
            // reused, including after the intent is deleted.
            let next = manifest.intent_seq.entry(author.clone()).or_insert(1);
            if *next <= seq {
                *next = seq.saturating_add(1);
            }

            // The manifest is keyed by the human key; the ULID is stored on the
            // summary as the stable identity. Per-author keys never collide
            // across teammates, and the ULID disambiguates the rare
            // same-author-two-clones case.
            manifest.intents.insert(
                human_key.clone(),
                IntentSummary {
                    status: "backlog".to_string(),
                    priority: priority.clone(),
                    assignee: options.assignee.clone(),
                    goals: 0,
                    blocked_by: Vec::new(),
                    title: options.title.clone(),
                    vault_path: intent_file.clone(),
                    uid: uid.clone(),
                    human_key: human_key.clone(),
                    project: project.clone(),
                    author: author.clone(),
                    seq,
                    session: options.session_id.clone(),
                    turn: options.turn_id,
                    done_substance_hash: None,
                    done_lapsed_reason: None,
                    // Mirror the intent's classification into the manifest index
                    // (default `feature`; a `review`/etc. is carried through).
                    kind: kind.clone(),
                },
            );

            txn.put_vault_manifest(&manifest)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }

        let now = chrono::Utc::now().to_rfc3339();
        let identity = self.resolve_vault_identity();

        // Build frontmatter. `uid` is the primary identity (lifted to the
        // canonical URN); `id` is the human display key. `project`/`author`/
        // `seq` are the human-key components; `session`/`turn` are provenance,
        // no longer encoded in the path.
        let mut fm = serde_json::Map::new();
        fm.insert("uid".to_string(), serde_json::Value::String(uid.clone()));
        fm.insert(
            "id".to_string(),
            serde_json::Value::String(human_key.clone()),
        );
        fm.insert(
            "project".to_string(),
            serde_json::Value::String(project.clone()),
        );
        fm.insert(
            "author".to_string(),
            serde_json::Value::String(author.clone()),
        );
        fm.insert(
            "seq".to_string(),
            serde_json::Value::Number(serde_json::Number::from(seq)),
        );
        fm.insert(
            "title".to_string(),
            serde_json::Value::String(options.title.clone()),
        );
        fm.insert(
            "status".to_string(),
            serde_json::Value::String("backlog".to_string()),
        );
        fm.insert(
            "priority".to_string(),
            serde_json::Value::String(priority.clone()),
        );
        fm.insert(
            "view".to_string(),
            serde_json::Value::String(view_name.clone()),
        );
        if let Some(ref session_id) = options.session_id {
            fm.insert(
                "session".to_string(),
                serde_json::Value::String(session_id.clone()),
            );
        }
        if let Some(turn_id) = options.turn_id {
            fm.insert(
                "turn".to_string(),
                serde_json::Value::Number(serde_json::Number::from(turn_id)),
            );
        }
        if let Some(ref assignee) = options.assignee {
            fm.insert(
                "assignee".to_string(),
                serde_json::Value::String(assignee.clone()),
            );
        }
        fm.insert(
            "created_at".to_string(),
            serde_json::Value::String(now.clone()),
        );
        if !options.labels.is_empty() {
            let labels: Vec<serde_json::Value> = options
                .labels
                .iter()
                .map(|l| serde_json::Value::String(l.clone()))
                .collect();
            fm.insert("labels".to_string(), serde_json::Value::Array(labels));
        }
        fm.insert("goals".to_string(), serde_json::Value::Array(Vec::new()));
        fm.insert(
            "created_by".to_string(),
            serde_json::Value::String(identity.to_string()),
        );
        // Only a non-default kind is written to frontmatter (an ordinary
        // `feature` intent omits the key entirely — canonical-hash back-compat).
        if kind != "feature" {
            fm.insert("kind".to_string(), serde_json::Value::String(kind.clone()));
        }

        let frontmatter_json = serde_json::to_string(&fm).unwrap_or_else(|_| "{}".to_string());

        // Build scaffold content from template. The legacy template shows the
        // human key; the directive scaffold (via `atomic intent new`) uses the
        // ULID for child-id namespacing.
        let content = INTENT_TEMPLATE
            .replace("{{title}}", &options.title)
            .replace("{{id}}", &human_key)
            .replace("{{priority}}", &priority)
            .replace("{{created_by}}", &identity.to_string())
            .replace("{{created_at}}", &now);

        // Store in vault
        self.vault_store(
            &intent_file,
            VaultEntryType::Intent,
            content.into_bytes(),
            frontmatter_json,
        )?;

        // Materialize to disk
        self.vault_materialize(&intent_file)?;

        Ok(IntentCreateResult {
            id: human_key,
            uid,
            intent_dir,
            intent_file,
            view_name,
        })
    }

    /// Reserve the next `count` human intent keys for `author`, advancing the
    /// per-author counter so nothing else can be handed the same numbers
    /// while the caller mints its intents.
    ///
    /// This is the service side of intent-key allocation: the repository
    /// database this runs against holds EVERY view's intents (and the
    /// monotonic counters that survive deletes), so the sequence numbers it
    /// returns are unique repository-wide — unlike a sandbox cache's, which
    /// sees only its own view's slice. Returns the composed keys,
    /// `PROJECT::author::seq`, in order.
    pub fn vault_reserve_intent_keys(
        &self,
        author: &str,
        count: u32,
    ) -> Result<Vec<String>, RepositoryError> {
        let author = author.trim();
        if author.is_empty() {
            return Err(RepositoryError::InvalidOperation {
                message: "intent-key reservation needs an author".to_string(),
            });
        }
        if count == 0 || count > 64 {
            return Err(RepositoryError::InvalidOperation {
                message: format!("intent-key reservation count must be 1..=64, got {count}"),
            });
        }

        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        use atomic_core::pristine::VaultMutTxnT;
        let mut manifest = txn
            .get_vault_manifest()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;

        // Same first-use project-code rule as `vault_intent_create`: the
        // environment's code wins over the directory name (a sandbox roots
        // the repository at its own directory).
        if manifest.intent_prefix.is_empty() {
            let from_env = std::env::var("ATOMIC_PROJECT_CODE")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty());
            let project_name = match from_env {
                Some(code) => code,
                None => self
                    .root
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("vault")
                    .to_string(),
            };
            manifest.intent_prefix = VaultManifest::derive_intent_prefix(&project_name);
            if manifest.intent_prefix.is_empty() {
                manifest.intent_prefix = "VAULT".to_string();
            }
        }

        let project = manifest.project_code().to_string();
        let history = IntentKeyHistory::scan(&txn, &manifest)?;
        let mut keys = Vec::with_capacity(count as usize);
        let mut seq = history.next_free_seq(&project, author);
        for _ in 0..count {
            let key = VaultManifest::compose_human_key(&project, author, seq);
            keys.push(key);
            seq = seq.saturating_add(1);
        }
        // The reservation IS the counter advance: a number handed out here is
        // burned even if the caller never mints its intent.
        let next = manifest.intent_seq.entry(author.to_string()).or_insert(1);
        if *next < seq {
            *next = seq;
        }

        txn.put_vault_manifest(&manifest)
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        txn.commit()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        Ok(keys)
    }

    /// Rebuild missing summaries and reconcile explicit intent classifications.
    ///
    /// Intent entries can reach the vault without `vault_intent_create` ever
    /// running: clone bootstrap and `vault sync` deflate inherited
    /// `.vault/intents/**` files straight into redb, and
    /// `update_manifest_for_store` deliberately leaves intent summaries to
    /// "higher-level methods". This is that higher-level method for the
    /// ingestion path. Existing summaries retain their other fields.
    ///
    /// Also adopts the authoring repo's intent prefix when the local one is
    /// unset, and advances the per-author sequence allocator past inherited
    /// keys so a later `vault_intent_create` cannot re-issue one.
    ///
    /// Returns the number of summaries added.
    pub fn vault_reconcile_intent_manifest(&self) -> Result<usize, RepositoryError> {
        if !self.has_vault()? {
            return Ok(0);
        }

        let entries = self.vault_list("intents/", Some(VaultEntryType::Intent))?;
        if entries.is_empty() {
            return Ok(0);
        }

        let mut txn = self
            .pristine
            .write_txn()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let mut manifest = txn
            .get_vault_manifest()
            .map_err(|e| RepositoryError::Database(e.to_string()))?;
        let mut added = 0usize;
        let mut changed = false;

        for meta in &entries {
            let Some(entry) = txn
                .get_vault_entry(&meta.path)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
            else {
                continue;
            };
            let Ok(fm) = serde_json::from_str::<serde_json::Value>(&entry.frontmatter_json) else {
                log::warn!(
                    "vault reconcile: skipping intent entry {} with unparsable frontmatter",
                    meta.path
                );
                continue;
            };
            if let Some(summary) = manifest
                .intents
                .values_mut()
                .find(|s| s.vault_path == meta.path)
            {
                if let Some(kind) = fm.get("kind").and_then(|v| v.as_str()) {
                    if summary.kind != kind {
                        summary.kind = kind.to_owned();
                        changed = true;
                    }
                }
                continue;
            }
            // `id` is the human key; an entry without one is not a canonical
            // intent scaffold and has nothing to index.
            let Some(human_key) = fm.get("id").and_then(|v| v.as_str()).map(str::to_owned) else {
                continue;
            };
            if manifest.intents.contains_key(&human_key) {
                continue;
            }

            let text = |key: &str| fm.get(key).and_then(|v| v.as_str()).map(str::to_owned);
            let seq = fm.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            let author = text("author").unwrap_or_default();

            if manifest.intent_prefix.is_empty() {
                if let Some(project) = text("project").filter(|p| !p.is_empty()) {
                    manifest.intent_prefix = project;
                }
            }
            if !author.is_empty() && seq > 0 {
                let next = manifest.intent_seq.entry(author.clone()).or_insert(1);
                if *next <= seq {
                    *next = seq + 1;
                }
            }

            manifest.intents.insert(
                human_key.clone(),
                IntentSummary {
                    status: text("status").unwrap_or_else(|| "backlog".to_string()),
                    priority: text("priority").unwrap_or_else(|| "medium".to_string()),
                    assignee: text("assignee"),
                    goals: fm
                        .get("goals")
                        .and_then(|v| v.as_array())
                        .map(|a| a.len() as u32)
                        .unwrap_or(0),
                    blocked_by: fm
                        .get("blocked_by")
                        .and_then(|v| v.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|b| b.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                    title: text("title").unwrap_or_default(),
                    vault_path: meta.path.clone(),
                    uid: text("uid").unwrap_or_default(),
                    human_key: human_key.clone(),
                    project: text("project").unwrap_or_default(),
                    author,
                    seq,
                    session: text("session"),
                    turn: fm.get("turn").and_then(|v| v.as_u64()).map(|t| t as u32),
                    done_substance_hash: text("doneSubstanceHash"),
                    done_lapsed_reason: text("doneLapsedReason"),
                    kind: text("kind").unwrap_or_else(|| "feature".to_string()),
                },
            );
            added += 1;
        }

        if added > 0 || changed {
            manifest.updated_at = chrono::Utc::now().to_rfc3339();
            txn.put_vault_manifest(&manifest)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }
        Ok(added)
    }

    /// Prefer an explicit stored classification over a stale manifest summary.
    /// Legacy entries without a kind continue to use their manifest value.
    pub fn vault_intent_effective_kind(&self, path: &str, fallback: &str) -> String {
        self.vault_retrieve(path)
            .ok()
            .flatten()
            .and_then(|entry| {
                serde_json::from_str::<serde_json::Value>(&entry.frontmatter_json).ok()
            })
            .and_then(|fm| fm.get("kind").and_then(|v| v.as_str()).map(str::to_owned))
            .unwrap_or_else(|| fallback.to_owned())
    }

    /// List vault intents.
    ///
    /// Optionally filtered by status. Pass `Some("all")` or `None` for all intents.
    pub fn vault_intent_list(
        &self,
        status_filter: Option<&str>,
    ) -> Result<Vec<IntentInfo>, RepositoryError> {
        let manifest = self.vault_manifest()?;
        let mut intents: Vec<IntentInfo> = Vec::new();

        for (id, summary) in &manifest.intents {
            if let Some(filter) = status_filter {
                if filter != "all" && summary.status != filter {
                    continue;
                }
            }

            // Use the title stored in the manifest summary.
            // Fall back to path-based lookup only for legacy entries without a title.
            let title = if !summary.title.is_empty() {
                summary.title.clone()
            } else if !summary.vault_path.is_empty() {
                self.vault_retrieve(&summary.vault_path)?
                    .and_then(|entry| {
                        let fm: serde_json::Map<String, serde_json::Value> =
                            serde_json::from_str(&entry.frontmatter_json).ok()?;
                        fm.get("title")?.as_str().map(String::from)
                    })
                    .unwrap_or_else(|| id.clone())
            } else {
                // Legacy entry with neither title nor vault_path — try scanning
                self.find_intent_path(id)?
                    .and_then(|path| self.vault_retrieve(&path).ok().flatten())
                    .and_then(|entry| {
                        let fm: serde_json::Map<String, serde_json::Value> =
                            serde_json::from_str(&entry.frontmatter_json).ok()?;
                        fm.get("title")?.as_str().map(String::from)
                    })
                    .unwrap_or_else(|| id.clone())
            };

            intents.push(IntentInfo {
                id: id.clone(),
                title,
                status: summary.status.clone(),
                priority: summary.priority.clone(),
                assignee: summary.assignee.clone(),
                goals: summary.goals,
                blocked_by: summary.blocked_by.clone(),
            });
        }

        // Sort by ID (which sorts by number within same prefix)
        intents.sort_by(|a, b| a.id.cmp(&b.id));

        Ok(intents)
    }

    /// Show an intent's full content.
    pub fn vault_intent_show(&self, intent_id: &str) -> Result<VaultEntry, RepositoryError> {
        let full_id = self.normalize_intent_id(intent_id)?;
        let intent_file =
            self.find_intent_path(&full_id)?
                .ok_or_else(|| RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                })?;

        self.vault_retrieve(&intent_file)?
            .ok_or_else(|| RepositoryError::InvalidOperation {
                message: format!("Intent '{}' not found", full_id),
            })
    }

    /// Resolve an Intent display ID to its current Vault path.
    ///
    /// This exposes the same legacy-manifest fallback used by `intent show` so
    /// read-only consumers do not need to assume `IntentSummary.vault_path` is
    /// populated.
    pub fn vault_intent_path(&self, intent_id: &str) -> Result<Option<String>, RepositoryError> {
        let full_id = self.normalize_intent_id(intent_id)?;
        self.find_intent_path(&full_id)
    }

    /// Delete an unstarted backlog intent.
    ///
    /// This is intentionally conservative: only backlog intents with no linked
    /// goals can be deleted. Started work should be closed or superseded
    /// instead of removed from the vault.
    pub fn vault_intent_delete(
        &self,
        intent_id: &str,
    ) -> Result<IntentDeleteResult, RepositoryError> {
        let full_id = self.normalize_intent_id(intent_id)?;
        let intent_file =
            self.find_intent_path(&full_id)?
                .ok_or_else(|| RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                })?;

        let manifest = self.vault_manifest()?;
        let summary =
            manifest
                .intents
                .get(&full_id)
                .ok_or_else(|| RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                })?;

        if summary.status != "backlog" {
            return Err(RepositoryError::InvalidOperation {
                message: format!(
                    "Intent '{}' has status '{}'; only backlog intents can be deleted",
                    full_id, summary.status
                ),
            });
        }

        let referenced_goals = manifest
            .goals
            .values()
            .filter(|goal| {
                goal.intent
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(&full_id))
            })
            .count() as u32;
        let linked_goals = summary.goals.max(referenced_goals);

        if linked_goals > 0 {
            return Err(RepositoryError::InvalidOperation {
                message: format!(
                    "Intent '{}' is linked to {} goal(s); unlink or close the work instead",
                    full_id, linked_goals
                ),
            });
        }

        let deleted = self.vault_delete(&intent_file)?;
        if !deleted {
            return Err(RepositoryError::InvalidOperation {
                message: format!("Intent '{}' not found", full_id),
            });
        }

        {
            let mut txn = self
                .pristine
                .write_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let mut manifest = txn
                .get_vault_manifest()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            manifest.intents.remove(&full_id);
            txn.put_vault_manifest(&manifest)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }

        let materialized = self.vault_dir().join(&intent_file);
        match fs::remove_file(&materialized) {
            Ok(()) => {
                if let Some(parent) = materialized.parent() {
                    let _ = remove_empty_dirs_up_to(parent, &self.vault_dir().join("intents"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(RepositoryError::Io(e)),
        }

        Ok(IntentDeleteResult {
            id: full_id,
            intent_file,
        })
    }

    /// Update an intent's fields.
    pub fn vault_intent_update(
        &self,
        intent_id: &str,
        options: IntentUpdateOptions,
    ) -> Result<IntentInfo, RepositoryError> {
        let full_id = self.normalize_intent_id(intent_id)?;
        let intent_file =
            self.find_intent_path(&full_id)?
                .ok_or_else(|| RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                })?;

        // Read from disk first so we pick up any user/agent edits to the
        // markdown body. If the file doesn't exist on disk, fall back to
        // the redb entry.
        let disk_path = self.vault_dir().join(&intent_file);
        let (content_bytes, frontmatter_json) = if disk_path.exists() {
            let file_content = std::fs::read_to_string(&disk_path)?;
            let (fm_json, body) = crate::repository::vault::parse_vault_frontmatter_at(
                Some(&intent_file),
                &file_content,
            );
            (body.into_bytes(), fm_json)
        } else {
            let entry = self.vault_retrieve(&intent_file)?.ok_or_else(|| {
                RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                }
            })?;
            (entry.content_bytes.clone(), entry.frontmatter_json.clone())
        };

        // Update frontmatter
        let mut fm: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&frontmatter_json).unwrap_or_default();

        // The status as stored on disk BEFORE this update mutates anything. The
        // T5b lapse check keys off this: a substance edit on an already-`done`
        // intent (that is not itself re-asserting a status) can lapse the grant.
        let prior_status = fm
            .get("status")
            .and_then(|v| v.as_str())
            .map(str::to_string);
        // The status the vault last accepted for this intent. The file on disk
        // can already say `done` before any gate has seen that transition, and
        // an update that names no status would otherwise store it as it is.
        let stored_status = self.vault_retrieve(&intent_file)?.and_then(|entry| {
            serde_json::from_str::<serde_json::Value>(&entry.frontmatter_json)
                .ok()
                .and_then(|stored| {
                    stored
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
        });
        let carries_unsynced_done = options.status.is_none()
            && prior_status.as_deref() == Some("done")
            && stored_status.as_deref() != Some("done");
        // The authoring view is frozen in frontmatter at create time.
        // TODO(T5b-follow-up): scope-gating uses this frozen authoring `view`
        // (recon gaps #3/#4). A Draft-authored intent whose changes were already
        // inserted into a Shared view still reads its original Draft view here;
        // precise "Shared doneness is immutable" needs the visibility walk.
        let fm_view_name = fm.get("view").and_then(|v| v.as_str()).map(str::to_string);

        if options.content.is_some() && !options.force {
            let manifest = self.vault_manifest()?;
            let summary = manifest.intents.get(&full_id);
            let current_status = summary
                .map(|intent| intent.status.as_str())
                .or_else(|| fm.get("status").and_then(|value| value.as_str()))
                .unwrap_or("unknown");
            let has_linked_goal = summary.is_some_and(|intent| intent.goals > 0)
                || manifest.goals.values().any(|goal| {
                    goal.intent
                        .as_deref()
                        .is_some_and(|id| id.eq_ignore_ascii_case(&full_id))
                });

            if current_status != "backlog" || has_linked_goal {
                return Err(RepositoryError::InvalidOperation {
                    message: format!(
                        "Intent '{}' has started or is linked to a goal; rewriting its body would \
                         change the execution context. Retry with force enabled.",
                        full_id
                    ),
                });
            }
        }

        let intent_kind = fm
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("feature")
            .to_string();
        if options.status.as_deref() == Some("done") {
            self.guard_unsigned_done_transition(&full_id, &intent_kind)?;
        } else if carries_unsynced_done {
            let current_body = String::from_utf8_lossy(&content_bytes).into_owned();
            self.guard_done_without_signed_review(&full_id, &intent_kind, &fm, &current_body)?;
        } else if prior_status.as_deref() == Some("done")
            && options.status.as_deref().is_some_and(|s| s != "done")
        {
            let current_body = String::from_utf8_lossy(&content_bytes).into_owned();
            if let Ok(prior_node) = atomic_canonical::lift::lift_intent(&fm, &current_body) {
                let prior_inputs = crate::intent_bridge::LiftInputs {
                    frontmatter: fm.clone(),
                    body: current_body,
                };
                let prior_hash = crate::intent_bridge::source_content_hash(&prior_inputs);
                if self.has_signed_review_approval(&full_id, &prior_node, Some(&prior_hash))? {
                    return Err(RepositoryError::InvalidOperation {
                        message: format!(
                            "review workflow: intent '{}' already has a verified signed review approval and cannot be reopened",
                            full_id
                        ),
                    });
                }
            }
            // Reopening an unsigned done intent clears stale done-pin metadata
            // (and unsigned approvedBy on review intents) so it does not taint
            // source_content_hash or fresh attestations.
            fm.remove("doneSubstanceHash");
            fm.remove("doneLapsedReason");
            if intent_kind == "review" {
                fm.remove("approvedBy");
            }
        }

        if let Some(ref status) = options.status {
            fm.insert(
                "status".to_string(),
                serde_json::Value::String(status.clone()),
            );
        }
        if let Some(ref assignee) = options.assignee {
            fm.insert(
                "assignee".to_string(),
                serde_json::Value::String(assignee.clone()),
            );
        }
        if let Some(ref priority) = options.priority {
            fm.insert(
                "priority".to_string(),
                serde_json::Value::String(priority.clone()),
            );
        }
        if let Some(ref title) = options.title {
            fm.insert(
                "title".to_string(),
                serde_json::Value::String(title.clone()),
            );
        }
        if let Some(ref reason) = options.reason {
            fm.insert(
                "icebox_reason".to_string(),
                serde_json::Value::String(reason.clone()),
            );
            fm.insert(
                "iceboxed_at".to_string(),
                serde_json::Value::String(chrono::Utc::now().to_rfc3339()),
            );
        }
        if let Some(ref sources) = options.informed_by {
            let mut unique = Vec::new();
            for source in sources.iter().map(|source| source.trim()) {
                if !source.is_empty() && !unique.iter().any(|existing| existing == source) {
                    unique.push(source.to_string());
                }
            }
            fm.insert(
                "informedBy".to_string(),
                serde_json::Value::Array(
                    unique.into_iter().map(serde_json::Value::String).collect(),
                ),
            );
        }
        let new_content = match options.content {
            Some(ref body) => body.clone().into_bytes(),
            None => content_bytes,
        };

        // Gate enforcement: a `done` intent must be internally consistent with
        // its own checklist — every task `done` and every acceptance criterion
        // `met` (the rollup rule), with valid task/criterion vocabulary. Enforce
        // here so `--status done` (or rewriting the body of a done intent)
        // cannot bypass the gate the way a raw frontmatter write would.
        //
        // We validate only when completion is actively asserted — setting `done`
        // or editing the body of a done intent — so unrelated metadata edits are
        // never retroactively blocked. We deliberately scope enforcement to the
        // checklist shapes (TaskShape, AcceptanceCriterionShape) and the rollup
        // (IntentShape/status): the broader structural gate (why, scope-out,
        // proof, attributedTo) belongs to `atomic intent attest`/`validate` and
        // must not force the canonical authoring format onto freeform intents.
        let resulting_status = fm
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        // An explicit `--status done` is the grant moment (T5b): the only place
        // we stamp the granted-at substance pin. A content edit that merely
        // leaves an already-done intent done is NOT a fresh grant — it flows to
        // the lapse check below instead.
        let explicit_grant = options.status.as_deref() == Some("done");
        let asserting_done = explicit_grant
            || (options.content.is_some() && resulting_status == "done")
            || carries_unsynced_done;

        // A `needs-review` flip is the review handoff — implementation
        // complete, awaiting independent review. It is NOT a grant (no
        // substance pin is stamped), but it gets the same write-time checklist
        // guard as a done grant so an incomplete intent cannot be flagged
        // ready for review.
        let asserting_handoff = options.status.as_deref() == Some("needs-review");

        // Lift once from the post-edit frontmatter+body; reused by the rollup
        // gate, the done-grant stamp, and the lapse check. A body we cannot lift
        // carries no canonical checklist/substance, so all three become no-ops;
        // the full gate at attest/validate time still surfaces malformed
        // directives.
        let body_str = String::from_utf8_lossy(&new_content).into_owned();
        let lifted = atomic_canonical::lift::lift_intent(&fm, &body_str).ok();

        if asserting_done || asserting_handoff {
            if let Some(ref node) = lifted {
                let report = atomic_canonical::validate_intent(node);
                let blocking: Vec<_> = report
                    .results
                    .iter()
                    .filter(|v| {
                        matches!(v.shape.as_str(), "TaskShape" | "AcceptanceCriterionShape")
                            || (v.shape == "IntentShape" && v.path.as_deref() == Some("status"))
                    })
                    .collect();
                if !blocking.is_empty() {
                    let details = blocking
                        .iter()
                        .map(|v| format!("  - {}", v.message))
                        .collect::<Vec<_>>()
                        .join("\n");
                    return Err(RepositoryError::InvalidOperation {
                        message: format!(
                            "Intent '{}' cannot be marked {}: its checklist is not complete.\n{}",
                            full_id, resulting_status, details
                        ),
                    });
                }
            }
        }

        // (i) STAMP the granted-at pin. On an explicit done-grant, record the
        // intent's current `intentSubstanceHash` in frontmatter (and clear any
        // stale lapse reason). The substance hash excludes review state, so
        // stamping the pin can never move the hash it pins; and frontmatter is
        // not lifted into the CanonicalNode, so this touches neither the entry
        // content_hash nor intentSubstanceHash.
        if explicit_grant {
            if let Some(ref node) = lifted {
                let pin = atomic_canonical::intent_substance_hash(node);
                fm.insert(
                    "doneSubstanceHash".to_string(),
                    serde_json::Value::String(pin),
                );
                fm.remove("doneLapsedReason");
            }
        }

        // (ii) LAPSE on substance drift. When an update sets no status of its own
        // (`options.status.is_none()`) and the intent was already `done`, an edit
        // to the reviewable substance (an AC/task/scope/why edit) lapses the
        // grant: Draft doneness is derived-and-refutable, so it demotes to
        // `in_progress` with the drift recorded as the reason. An unrelated
        // metadata edit leaves the substance hash unchanged and is a no-op (stays
        // done). Shared with the record-time path via `maybe_lapse_done_intent`
        // (demote-only, no recursion) so both entry points apply identical rules.
        if options.status.is_none() && prior_status.as_deref() == Some("done") {
            if let Some(ref node) = lifted {
                // Fallback to the manifest mirror when the frontmatter pin is
                // absent (e.g. a pre-T5b done intent).
                let fallback_pin = self
                    .vault_manifest()
                    .ok()
                    .and_then(|m| m.intents.get(&full_id).cloned())
                    .and_then(|s| s.done_substance_hash);
                self.maybe_lapse_done_intent(
                    &mut fm,
                    node,
                    prior_status.as_deref(),
                    fm_view_name.as_deref(),
                    fallback_pin.as_deref(),
                );
            }
        }

        // Serialize AFTER the stamp/lapse mutations so the persisted entry
        // reflects them.
        let new_fm = serde_json::to_string(&fm).unwrap_or_else(|_| "{}".to_string());

        self.vault_store(&intent_file, VaultEntryType::Intent, new_content, new_fm)?;

        // Update manifest
        {
            let mut txn = self
                .pristine
                .write_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let mut manifest = txn
                .get_vault_manifest()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            if let Some(summary) = manifest.intents.get_mut(&full_id) {
                // Mirror the FINAL frontmatter status, not just an explicit
                // `options.status`: a T5b lapse demotes `done -> in_progress`
                // without the caller setting a status, and the manifest must
                // track that.
                if let Some(status) = fm.get("status").and_then(|v| v.as_str()) {
                    summary.status = status.to_string();
                }
                if let Some(ref assignee) = options.assignee {
                    summary.assignee = Some(assignee.clone());
                }
                if let Some(ref priority) = options.priority {
                    summary.priority = priority.clone();
                }
                if let Some(ref title) = options.title {
                    summary.title = title.clone();
                }
                // Mirror the T5b done-pin / lapse-reason so triage and queries
                // can read them without re-parsing the intent frontmatter.
                summary.done_substance_hash = fm
                    .get("doneSubstanceHash")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                summary.done_lapsed_reason = fm
                    .get("doneLapsedReason")
                    .and_then(|v| v.as_str())
                    .map(str::to_string);
                // Mirror the (possibly edited) classification. Absent `kind`
                // frontmatter ⇒ the default `feature`, so the summary never goes
                // stale or empty when an ordinary intent is edited.
                summary.kind = fm
                    .get("kind")
                    .and_then(|v| v.as_str())
                    .unwrap_or("feature")
                    .to_string();
            }
            txn.put_vault_manifest(&manifest)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }

        self.vault_materialize(&intent_file)?;

        let title = fm
            .get("title")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let manifest = self.vault_manifest()?;
        let summary = manifest.intents.get(&full_id);

        Ok(IntentInfo {
            id: full_id,
            title,
            status: summary.map(|s| s.status.clone()).unwrap_or_default(),
            priority: summary.map(|s| s.priority.clone()).unwrap_or_default(),
            assignee: summary.and_then(|s| s.assignee.clone()),
            goals: summary.map(|s| s.goals).unwrap_or(0),
            blocked_by: summary.map(|s| s.blocked_by.clone()).unwrap_or_default(),
        })
    }

    /// T5b grant-lapse, shared by the interactive `vault_intent_update` path and
    /// the record-time `vault_record_working_copy` path so both apply identical
    /// rules and cannot diverge.
    ///
    /// **DEMOTE-ONLY.** It never promotes, stamps, or otherwise mutates status;
    /// the only write it performs is `done -> in_progress` on a genuine lapse.
    /// It never recurses (it mutates the passed frontmatter map in place; the
    /// caller performs the single store).
    ///
    /// Rule: if the intent was `done` (`prior_status`), its authoring
    /// `view_name` is Draft, and the reviewable substance of `lifted` no longer
    /// matches the granted-at pin (`fm["doneSubstanceHash"]`, else
    /// `fallback_pin`), then set `fm["status"] = "in_progress"`, record
    /// `fm["doneLapsedReason"]`, and clear the stale pin. Returns whether it
    /// demoted. Any other case is a no-op returning `false` (an unrelated edit,
    /// a non-done intent, a Shared/unknown view, or a missing pin).
    //
    // TODO(T5b-follow-up): Draft-gating uses the frozen authoring `view` (recon
    // gaps #3/#4). Precise "Shared doneness is immutable" needs the
    // change-visibility walk; unknown/Shared views conservatively do not lapse.
    pub(crate) fn maybe_lapse_done_intent(
        &self,
        fm: &mut serde_json::Map<String, serde_json::Value>,
        lifted: &atomic_canonical::node::CanonicalNode,
        prior_status: Option<&str>,
        view_name: Option<&str>,
        fallback_pin: Option<&str>,
    ) -> bool {
        if prior_status != Some("done") {
            return false;
        }
        let pin = fm
            .get("doneSubstanceHash")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .or_else(|| fallback_pin.map(str::to_string));
        let Some(pin) = pin else {
            return false;
        };
        let is_draft = view_name
            .and_then(|name| self.get_view_info(name).ok())
            .map(|vi| vi.scope.is_draft())
            .unwrap_or(false);
        if !is_draft {
            return false;
        }
        let current = atomic_canonical::intent_substance_hash(lifted);
        if pin == current {
            return false;
        }
        fm.insert(
            "status".to_string(),
            serde_json::Value::String("in_progress".to_string()),
        );
        fm.insert(
            "doneLapsedReason".to_string(),
            serde_json::Value::String(format!(
                "substance drifted from triage pin {pin} (now {current})"
            )),
        );
        fm.remove("doneSubstanceHash");
        true
    }

    /// Link a goal to an intent.
    pub fn vault_intent_link(
        &self,
        intent_id: &str,
        goal_name: &str,
    ) -> Result<(), RepositoryError> {
        let full_id = self.normalize_intent_id(intent_id)?;
        let intent_file =
            self.find_intent_path(&full_id)?
                .ok_or_else(|| RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                })?;

        // Read from disk first so we pick up any user/agent edits to the
        // markdown body (same pattern as vault_intent_update).
        let disk_path = self.vault_dir().join(&intent_file);
        let (content_bytes, frontmatter_json) = if disk_path.exists() {
            let file_content = std::fs::read_to_string(&disk_path)?;
            let (fm_json, body) = crate::repository::vault::parse_vault_frontmatter_at(
                Some(&intent_file),
                &file_content,
            );
            (body.into_bytes(), fm_json)
        } else {
            let entry = self.vault_retrieve(&intent_file)?.ok_or_else(|| {
                RepositoryError::InvalidOperation {
                    message: format!("Intent '{}' not found", full_id),
                }
            })?;
            (entry.content_bytes.clone(), entry.frontmatter_json.clone())
        };

        // Verify goal exists
        let goal_file = format!("goals/{}/_goal.md", goal_name);
        if self.vault_retrieve(&goal_file)?.is_none() {
            return Err(RepositoryError::InvalidOperation {
                message: format!("Goal '{}' not found", goal_name),
            });
        }

        // Update frontmatter to add goal to the list
        let mut fm: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&frontmatter_json).unwrap_or_default();

        let goals = fm
            .entry("goals".to_string())
            .or_insert_with(|| serde_json::Value::Array(Vec::new()));
        let goals = goals
            .as_array_mut()
            .ok_or_else(|| RepositoryError::InvalidOperation {
                message: format!("Intent '{}' has a non-array goals field", full_id),
            })?;
        let goal_val = serde_json::Value::String(goal_name.to_string());
        if !goals.contains(&goal_val) {
            goals.push(goal_val);
        }
        let goal_count = goals.len() as u32;
        let new_fm = serde_json::to_string(&fm).unwrap_or_else(|_| "{}".to_string());

        self.vault_store(&intent_file, VaultEntryType::Intent, content_bytes, new_fm)?;

        // Update manifest goal count
        {
            let mut txn = self
                .pristine
                .write_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let mut manifest = txn
                .get_vault_manifest()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            if let Some(summary) = manifest.intents.get_mut(&full_id) {
                summary.goals = goal_count;
            }
            if let Some(goal) = manifest.goals.get_mut(goal_name) {
                goal.intent = Some(full_id.clone());
            }
            txn.put_vault_manifest(&manifest)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }

        self.vault_materialize(&intent_file)?;

        Ok(())
    }

    /// Build the vault-relative directory for an intent: `intents/<ulid>/`.
    ///
    /// The ULID alone guarantees a unique, collision-free path — no view,
    /// session, or turn nesting is needed (those are recorded as provenance
    /// metadata on the intent instead).
    fn intent_dir_for(&self, uid: &str) -> String {
        format!("intents/{}", uid)
    }

    /// Build the vault-relative path for an intent file: `intents/<ulid>/intent.md`.
    fn intent_file_for(&self, uid: &str) -> String {
        format!("{}/intent.md", self.intent_dir_for(uid))
    }

    /// The vault path of the intent that a **stored** reference names, with
    /// no interpretation: `reference` must be a full 26-character ULID
    /// (matched case-insensitively against intent uids) or a manifest key
    /// verbatim (a full human key such as `PIMO::alice::3`, or a legacy key).
    ///
    /// Unlike [`Self::vault_intent_path`], nothing is composed from the
    /// current identity and no ULID prefix is accepted, so the answer does
    /// not depend on who asks or on which other intents exist. Kind refs
    /// resolve through this; [`Self::canonical_intent_reference`] turns a
    /// user-typed id into a form it accepts.
    pub(crate) fn intent_path_strict(&self, reference: &str) -> Option<String> {
        let manifest = self.vault_manifest().ok()?;
        let key = if reference.len() == 26
            && atomic_canonical::kind_spec::is_valid_ulid(&reference.to_ascii_uppercase())
        {
            manifest
                .intents
                .iter()
                .find(|(_, summary)| summary.uid.eq_ignore_ascii_case(reference))
                .map(|(key, _)| key.clone())?
        } else if manifest.intents.contains_key(reference) {
            reference.to_string()
        } else {
            manifest
                .intents
                .iter()
                .find(|(_, summary)| {
                    !summary.human_key.is_empty() && summary.human_key == reference
                })
                .map(|(key, _)| key.clone())?
        };
        self.find_intent_path(&key).ok().flatten()
    }

    /// The stored form of a user-typed intent reference: the intent's full
    /// human key when it has one, else its full ULID (else, for a legacy
    /// intent with neither, its manifest key). Accepts everything
    /// [`Self::vault_intent_path`] does — `3`, `alice::3`, a unique ULID
    /// prefix — and always yields a form [`Self::intent_path_strict`]
    /// accepts.
    ///
    /// `Ok(None)` when no intent matches; an error when the reference is
    /// ambiguous.
    pub(crate) fn canonical_intent_reference(
        &self,
        reference: &str,
    ) -> Result<Option<String>, RepositoryError> {
        let key = match self.normalize_intent_id(reference) {
            Ok(key) => key,
            Err(e @ RepositoryError::AmbiguousIntent { .. }) => return Err(e),
            Err(_) => return Ok(None),
        };
        let manifest = self.vault_manifest()?;
        let Some(summary) = manifest.intents.get(&key) else {
            return Ok(None);
        };
        let canonical = if !summary.human_key.is_empty() {
            summary.human_key.clone()
        } else if !summary.uid.is_empty() {
            summary.uid.clone()
        } else {
            key
        };
        Ok(self
            .intent_path_strict(&canonical)
            .is_some()
            .then_some(canonical))
    }

    /// Find the vault path for an intent by its resolved manifest key.
    ///
    /// First checks the manifest's `vault_path` field (fast path), then
    /// falls back to scanning `intents/` for a file whose frontmatter `id`
    /// (human key) matches.
    fn find_intent_path(&self, full_id: &str) -> Result<Option<String>, RepositoryError> {
        // Fast path: check the manifest for a stored vault_path
        let manifest = self.vault_manifest()?;
        if let Some(summary) = manifest.intents.get(full_id) {
            if !summary.vault_path.is_empty() {
                // Verify the path still exists
                if self.vault_retrieve(&summary.vault_path)?.is_some() {
                    return Ok(Some(summary.vault_path.clone()));
                }
            }
        }

        // Slow path: scan all intents (paths are now flat `intents/<ulid>/`).
        let prefixes = ["intents/".to_string(), "intents/manual/".to_string()];
        for prefix in &prefixes {
            let entries = self.vault_list(prefix, None)?;
            for meta in entries {
                if !meta.path.ends_with("/intent.md") {
                    continue;
                }
                if let Some(entry) = self.vault_retrieve(&meta.path)? {
                    if let Ok(fm) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(
                        &entry.frontmatter_json,
                    ) {
                        if fm.get("id").and_then(|v| v.as_str()) == Some(full_id) {
                            return Ok(Some(meta.path));
                        }
                    }
                }
            }
        }
        Ok(None)
    }

    /// Resolve a user-supplied intent reference to its manifest key (human
    /// key). Public entry point so callers outside the repository (e.g. the
    /// CLI attestation bridge) share a single resolution implementation.
    pub fn resolve_intent_key(&self, id: &str) -> Result<String, RepositoryError> {
        self.normalize_intent_id(id)
    }

    /// Normalize a user-supplied intent reference to its manifest key (the
    /// human key `PROJECT::author::seq`).
    ///
    /// Accepts, filling in the current project and author so the common case
    /// is just a number:
    /// - `3`               -> `PROJECT::<current-author>::3`
    /// - `alice::3`        -> `PROJECT::alice::3`
    /// - `PIMO::alice::3`  -> exact (project uppercased)
    /// - a ULID or prefix  -> resolved to the matching intent's human key
    /// - a legacy `PIMO-1` -> matched case-insensitively against manifest keys
    ///
    /// Note that a legacy dash-style id reaches the manifest-key match through
    /// the `Uid` arm, not the `HumanKey` arm: `parse_intent_reference` only
    /// produces a `HumanKey` for `::`-separated or all-digit input, so anything
    /// else — including `PIMO-1` — arrives here classified as a ULID.
    fn normalize_intent_id(&self, id: &str) -> Result<String, RepositoryError> {
        use atomic_core::pristine::vault::{parse_intent_reference, IntentRef};

        let manifest = self.vault_manifest()?;
        let project = manifest.project_code().to_string();
        let author = slug_author(&self.resolve_vault_identity().name);

        match parse_intent_reference(id, &project, &author) {
            IntentRef::HumanKey(key) => {
                // Exact manifest key, or a case-insensitive / legacy match.
                if manifest.intents.contains_key(&key) {
                    return Ok(key);
                }
                if let Some(k) = manifest
                    .intents
                    .keys()
                    .find(|k| k.eq_ignore_ascii_case(&key) || k.eq_ignore_ascii_case(id))
                {
                    return Ok(k.clone());
                }
                // No entry yet (e.g. freshly composed key): return the composed
                // form so callers can still address it.
                Ok(key)
            }
            IntentRef::Uid(uid) => {
                // Prefer an exact UID. A prefix is accepted only when it
                // identifies exactly one intent.
                let mut matches: Vec<_> = manifest
                    .intents
                    .values()
                    .filter(|summary| summary.uid.eq_ignore_ascii_case(&uid))
                    .collect();
                if matches.is_empty() {
                    let prefix = uid.to_ascii_uppercase();
                    matches = manifest
                        .intents
                        .values()
                        .filter(|summary| summary.uid.to_ascii_uppercase().starts_with(&prefix))
                        .collect();
                }
                matches.sort_by(|a, b| a.uid.cmp(&b.uid));

                if matches.len() == 1 {
                    let summary = matches[0];
                    return Ok(if summary.human_key.is_empty() {
                        summary.uid.clone()
                    } else {
                        summary.human_key.clone()
                    });
                }
                if matches.len() > 1 {
                    return Err(RepositoryError::AmbiguousIntent {
                        prefix: id.to_string(),
                        matches: matches
                            .into_iter()
                            .map(|summary| summary.uid.clone())
                            .collect(),
                    });
                }

                // Legacy fallback: a pre-ULID intent is keyed in the manifest by
                // its dash-style id (`TEST-1`), which `parse_intent_reference`
                // classifies as a Uid because it has neither `::` nor an
                // all-digit form. Such summaries carry no ULID (`uid` is
                // documented as empty on legacy entries), so neither lookup
                // above can match and the intent would be unaddressable even
                // though `vault_intent_list` still reports it.
                //
                // Fall back to the manifest key itself — the same
                // case-insensitive match the `HumanKey` arm performs — so
                // intents created before the ULID migration stay resolvable by
                // `show` / `update` / `attest` / `link`. Ambiguity is reported
                // rather than silently picking one, matching how a colliding
                // ULID prefix is handled.
                let legacy: Vec<&String> = manifest
                    .intents
                    .keys()
                    .filter(|key| key.eq_ignore_ascii_case(id))
                    .collect();
                if legacy.len() == 1 {
                    return Ok(legacy[0].clone());
                }
                if legacy.len() > 1 {
                    return Err(RepositoryError::AmbiguousIntent {
                        prefix: id.to_string(),
                        matches: legacy.into_iter().cloned().collect(),
                    });
                }

                Err(RepositoryError::InvalidOperation {
                    message: format!("No intent matches reference '{}'", id),
                })
            }
        }
    }
}

/// A well-formed human intent key, split into its parts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ParsedHumanKey {
    /// The project code (uppercased).
    pub project: String,
    /// The author handle.
    pub author: String,
    /// The per-author sequence number (> 0).
    pub seq: u32,
    /// The normalized key (`PROJECT::author::seq`).
    pub key: String,
}

/// Parse a caller-supplied human key. The key must be a full
/// `PROJECT::author::seq` triple with a positive sequence number; the
/// project part is uppercased so `pimo::lee::3` and `PIMO::lee::3` are the
/// same key.
pub(crate) fn parse_human_key(key: &str) -> Result<ParsedHumanKey, RepositoryError> {
    let malformed = |reason: String| RepositoryError::MalformedIntentKey {
        key: key.to_string(),
        reason,
    };
    let trimmed = key.trim();
    let parts: Vec<&str> = trimmed.split(HUMAN_KEY_SEP).collect();
    if parts.len() != 3 {
        return Err(malformed(format!(
            "expected {project}{sep}{author}{sep}{seq}, e.g. `PIMO::lee::3`",
            project = "PROJECT",
            author = "author",
            seq = "seq",
            sep = HUMAN_KEY_SEP
        )));
    }
    let (project, author, seq) = (parts[0].trim(), parts[1].trim(), parts[2].trim());
    if project.is_empty() {
        return Err(malformed("the project part is empty".to_string()));
    }
    if author.is_empty() {
        return Err(malformed("the author part is empty".to_string()));
    }
    let seq: u32 = seq
        .parse()
        .map_err(|_| malformed("the sequence part is not a number".to_string()))?;
    if seq == 0 {
        return Err(malformed(
            "the sequence number must be at least 1".to_string(),
        ));
    }
    let key = VaultManifest::compose_human_key(project, author, seq);
    Ok(ParsedHumanKey {
        project: project.to_uppercase(),
        author: author.to_string(),
        seq,
        key,
    })
}

/// Every human intent key a repository's database remembers, and the next
/// free sequence per author.
///
/// This is the state a new key must be unique against — deliberately the
/// WHOLE repository, never just the current view's slice:
///
/// - the manifest's summaries, which cover every view's intents;
/// - every intent entry still in the database, covering rows the manifest
///   has not reconciled yet (clone bootstrap deflates files straight into
///   the entries table);
/// - the per-author counters, which advance monotonically and survive
///   deletes — so a sequence number is never reused after `intent delete`
///   (or after a sandbox reserves one and dies before its intent lands).
#[derive(Debug, Default)]
pub(crate) struct IntentKeyHistory {
    used: std::collections::HashSet<String>,
    next_by_author: std::collections::HashMap<String, u32>,
}

impl IntentKeyHistory {
    /// Scan the write transaction's vault state and the manifest.
    pub(crate) fn scan(
        txn: &impl VaultTxnT,
        manifest: &VaultManifest,
    ) -> Result<Self, RepositoryError> {
        let mut history = Self::default();
        // Summaries: every view's intents, keyed by human key.
        for (key, summary) in &manifest.intents {
            history.used.insert(key.clone());
            history.bump(&summary.author, summary.seq.saturating_add(1));
        }
        // Counters: the next sequence each author would get. They survive
        // deletes and reservations, so they lower-bound the next free number.
        for (author, next) in &manifest.intent_seq {
            history.bump(author, *next);
        }
        // Entries: rows the manifest may not have reconciled yet.
        for meta in txn
            .list_vault_entries("intents/", Some(VaultEntryType::Intent))
            .map_err(|e| RepositoryError::Database(e.to_string()))?
        {
            let Some(entry) = txn
                .get_vault_entry(&meta.path)
                .map_err(|e| RepositoryError::Database(e.to_string()))?
            else {
                continue;
            };
            let Ok(fm) = serde_json::from_str::<serde_json::Value>(&entry.frontmatter_json) else {
                continue;
            };
            if let Some(id) = fm.get("id").and_then(|v| v.as_str()) {
                history.used.insert(id.to_string());
            }
            let author = fm.get("author").and_then(|v| v.as_str());
            let seq = fm.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
            if let Some(author) = author.filter(|a| !a.is_empty() && seq > 0) {
                history.bump(author, seq.saturating_add(1));
            }
        }
        Ok(history)
    }

    fn bump(&mut self, author: &str, next: u32) {
        let entry = self.next_by_author.entry(author.to_string()).or_insert(1);
        if *entry < next {
            *entry = next;
        }
    }

    /// The next sequence number for `author` under `project` that no key in
    /// the history uses.
    pub(crate) fn next_free_seq(&self, project: &str, author: &str) -> u32 {
        let mut seq = self.next_by_author.get(author).copied().unwrap_or(1).max(1);
        while self
            .used
            .contains(&VaultManifest::compose_human_key(project, author, seq))
        {
            seq = seq.saturating_add(1);
        }
        seq
    }
}

/// Slug an identity display name into a human-key author handle.
///
/// Lowercases, converts whitespace runs to single `-`, drops characters other
/// than `[a-z0-9-]`, and collapses/trims hyphens. Interior hyphens are kept —
/// the human key separates fields with `::`, so `lee-faus` stays unambiguous.
/// Falls back to `unknown` when the result would be empty.
pub(crate) fn slug_author(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for ch in name.trim().chars() {
        let c = ch.to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if (c.is_whitespace() || c == '-' || c == '_') && !out.is_empty() && !last_dash {
            out.push('-');
            last_dash = true;
        }
        // any other char is dropped
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "unknown".to_string()
    } else {
        out
    }
}

fn remove_empty_dirs_up_to(
    mut dir: &std::path::Path,
    stop_at: &std::path::Path,
) -> Result<(), std::io::Error> {
    while dir.starts_with(stop_at) && dir != stop_at {
        match fs::remove_dir(dir) {
            Ok(()) => {
                if let Some(parent) = dir.parent() {
                    dir = parent;
                } else {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if let Some(parent) = dir.parent() {
                    dir = parent;
                } else {
                    break;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Directive scaffolds (shared with the daemon's CreateVaultEntity path)
// ---------------------------------------------------------------------------

pub const FEATURE_SCAFFOLD: &str = "\
:::why
<!-- Why does this intent exist? State the reason this work matters. The
     content is never graded — but it must be present. Replace this stub. -->
:::

:::acceptance-criterion{#{id}-ac-1 status=unmet}
<!-- A single, checkable outcome that means this intent is done. -->
:::

:::task{#{id}-1 status=open criteria={id}-ac-1}
<!-- A concrete work item toward the criterion above. Name the file(s) it
     touches with one or more ::file-ref leaves. -->
::file-ref{path=path/to/file}
:::

:::scope-in
<!-- What this intent will change. -->
:::

:::scope-out
<!-- What this intent will deliberately NOT change (the boundaries the agent
     must respect). -->
:::

:::constraint
<!-- A rule the implementation must respect. -->
:::
";

/// The directive scaffold emitted for a `--review <TARGET>` intent.
///
/// A review needs linked work, tasks and criteria rather than a second rationale.
/// Carries a
/// `:::ref{to=<TARGET> edge=reviews}` leaf. The gate's `ReviewShape` couples the
/// `review` kind to the `reviews` edge (kind==review ⟺ exactly-a-reviews-edge),
/// so seeding the ref here makes a `--review` intent conform out of the box. The
/// acceptance-criterion stub is phrased as a review verdict.
///
/// `{id}` is replaced with the intent's ULID (child-id namespacing) and
/// `{target}` with the reviewed intent reference.
pub const REVIEW_SCAFFOLD: &str = "\
:::acceptance-criterion{#{id}-ac-1 status=unmet}
<!-- Review verdict: the reviewed work is correct, tested, in scope, and its
     own acceptance criteria are genuinely met. A single checkable outcome. -->
:::

:::task{#{id}-1 status=open criteria={id}-ac-1}
<!-- Review the target intent's work and record the findings. -->
::file-ref{path=path/to/file}
:::

:::ref{to={target} edge=reviews}
:::
";

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn init_repo_with_vault(dir: &std::path::Path) -> Repository {
        let repo = Repository::init(dir).unwrap();
        repo.init_vault().unwrap();
        repo
    }

    /// Helper to build IntentCreateOptions with session info for tests.
    fn create_opts(title: &str) -> IntentCreateOptions {
        IntentCreateOptions {
            title: title.to_string(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: Some("test-session".to_string()),
            turn_id: Some(1),
            kind: None,
        }
    }

    /// Helper to build IntentCreateOptions for a specific session/turn.
    fn create_opts_with_session(
        title: &str,
        session_id: &str,
        turn_id: u32,
    ) -> IntentCreateOptions {
        IntentCreateOptions {
            title: title.to_string(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: Some(session_id.to_string()),
            turn_id: Some(turn_id),
            kind: None,
        }
    }

    /// Helper to build IntentCreateOptions for manual mode (no session info).
    fn create_opts_manual(title: &str) -> IntentCreateOptions {
        IntentCreateOptions {
            title: title.to_string(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: None,
        }
    }

    /// Slice-3 (a): `vault_intent_create` mirrors the classification into the
    /// manifest `IntentSummary.kind`. An ordinary create is a `feature` (and
    /// omits the `kind` frontmatter key); a `kind: review` create is a `review`
    /// (and carries the key).
    #[test]
    fn create_mirrors_kind_into_manifest_summary() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        // Ordinary create → feature, no `kind` frontmatter key.
        let ordinary = repo.vault_intent_create(create_opts("Ordinary")).unwrap();
        assert_eq!(
            repo.vault_manifest()
                .unwrap()
                .intents
                .get(&ordinary.id)
                .unwrap()
                .kind,
            "feature"
        );
        let ord_fm: serde_json::Value = serde_json::from_str(
            &repo
                .vault_intent_show(&ordinary.id)
                .unwrap()
                .frontmatter_json,
        )
        .unwrap();
        assert!(
            ord_fm.get("kind").is_none(),
            "an ordinary (feature) intent must omit the kind frontmatter key"
        );

        // Create with kind=review → the summary records `review`, frontmatter has it.
        let mut opts = create_opts("A review");
        opts.kind = Some("review".to_string());
        let review = repo.vault_intent_create(opts).unwrap();
        assert_eq!(
            repo.vault_manifest()
                .unwrap()
                .intents
                .get(&review.id)
                .unwrap()
                .kind,
            "review"
        );
        let rev_fm: serde_json::Value =
            serde_json::from_str(&repo.vault_intent_show(&review.id).unwrap().frontmatter_json)
                .unwrap();
        assert_eq!(rev_fm["kind"], "review");
    }

    #[test]
    fn sync_mirrors_edited_kind_and_preserves_legacy_fallback() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let created = repo
            .vault_intent_create(create_opts_manual("Kind edit"))
            .unwrap();
        assert_eq!(
            repo.vault_intent_effective_kind(&created.intent_file, "review"),
            "review"
        );
        let path = repo.vault_dir().join(&created.intent_file);
        let content = std::fs::read_to_string(&path).unwrap();
        std::fs::write(&path, content.replacen("---\n", "---\nkind: bug\n", 1)).unwrap();
        repo.vault_record_working_copy().unwrap();
        assert_eq!(
            repo.vault_manifest().unwrap().intents[&created.id].kind,
            "bug"
        );
        assert_eq!(
            repo.vault_intent_effective_kind(&created.intent_file, "feature"),
            "bug"
        );
    }

    /// Reproduces the clone-inheritance gap: an intent file that arrives as
    /// bytes (clone materializes it; `vault sync` deflates it) must become
    /// listable and resolvable — `vault_intent_create` never runs on the
    /// receiving side, so the sync path itself must index the entry.
    #[test]
    fn ingested_intent_is_indexed_by_vault_sync() {
        // Author repo: create an intent the normal way.
        let author_dir = tempdir().unwrap();
        let author = init_repo_with_vault(author_dir.path());
        let created = author
            .vault_intent_create(create_opts_manual("Inherited intent"))
            .unwrap();

        // Receiver repo: inherit only the materialized intent file — exactly
        // what clone delivers.
        let receiver_dir = tempdir().unwrap();
        let receiver = init_repo_with_vault(receiver_dir.path());
        let src = author_dir.path().join(".vault").join(&created.intent_file);
        let dst = receiver_dir
            .path()
            .join(".vault")
            .join(&created.intent_file);
        fs::create_dir_all(dst.parent().unwrap()).unwrap();
        fs::copy(&src, &dst).unwrap();

        // Sync deflates the inherited file into redb…
        let synced = receiver.vault_record_working_copy().unwrap();
        assert!(
            synced.iter().any(|p| p == &created.intent_file),
            "sync should ingest the inherited file, got: {synced:?}"
        );

        // …and must also index it: the list shows it and the human key
        // resolves.
        let intents = receiver.vault_intent_list(None).unwrap();
        assert_eq!(intents.len(), 1, "inherited intent must appear in the list");
        assert_eq!(intents[0].id, created.id);
        assert_eq!(intents[0].title, "Inherited intent");
        assert_eq!(
            receiver.resolve_intent_key(&created.id).unwrap(),
            created.id
        );

        // The allocator must not re-issue the inherited seq for the same
        // author — a later local create gets a fresh human key.
        let second = receiver
            .vault_intent_create(create_opts_manual("New local intent"))
            .unwrap();
        assert_ne!(
            second.id, created.id,
            "allocator must not collide with inherited human keys"
        );
        assert_eq!(
            receiver.vault_intent_list(None).unwrap().len(),
            2,
            "both intents must be listed"
        );

        // Reconciliation is idempotent: a second sync with nothing to do
        // leaves the index intact.
        receiver.vault_record_working_copy().unwrap();
        assert_eq!(receiver.vault_intent_list(None).unwrap().len(), 2);
    }

    #[test]
    fn test_intent_create() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo
            .vault_intent_create(IntentCreateOptions {
                title: "Fix authentication".to_string(),
                priority: Some("high".to_string()),
                assignee: Some("alice".to_string()),
                labels: vec!["auth".to_string(), "security".to_string()],
                session_id: Some("sess-abc".to_string()),
                turn_id: Some(1),
                kind: None,
            })
            .unwrap();

        // Human key ends with the per-author seq (`::1`); the ULID is the id.
        assert!(result.id.ends_with("::1"), "human key was: {}", result.id);
        assert_eq!(result.uid.len(), 26, "uid should be a 26-char ULID");
        // Path is flat and ULID-scoped.
        assert_eq!(
            result.intent_file,
            format!("intents/{}/intent.md", result.uid),
            "Path was: {}",
            result.intent_file
        );
        assert_eq!(result.view_name, repo.current_view());

        // Should be in manifest, keyed by the human key.
        let manifest = repo.vault_manifest().unwrap();
        assert!(manifest.intents.contains_key(&result.id));
        assert_eq!(manifest.intents[&result.id].priority, "high");
        assert_eq!(manifest.intents[&result.id].title, "Fix authentication");
        assert_eq!(manifest.intents[&result.id].vault_path, result.intent_file);
        assert_eq!(manifest.intents[&result.id].uid, result.uid);
        assert_eq!(manifest.intents[&result.id].seq, 1);

        // File should exist on disk
        assert!(repo.vault_dir().join(&result.intent_file).exists());
    }

    #[test]
    fn test_intent_create_auto_increment() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let r1 = repo
            .vault_intent_create(create_opts_with_session("First", "sess-1", 1))
            .unwrap();

        let r2 = repo
            .vault_intent_create(create_opts_with_session("Second", "sess-1", 2))
            .unwrap();

        // Same author → per-author sequence increments.
        assert!(r1.id.ends_with("::1"), "first key: {}", r1.id);
        assert!(r2.id.ends_with("::2"), "second key: {}", r2.id);
        // Distinct ULIDs → distinct flat paths.
        assert_ne!(r1.uid, r2.uid);
        assert_ne!(r1.intent_file, r2.intent_file);
    }

    #[test]
    fn test_intent_list() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        repo.vault_intent_create(create_opts_with_session("Task A", "sess-1", 1))
            .unwrap();
        repo.vault_intent_create(create_opts_with_session("Task B", "sess-1", 2))
            .unwrap();

        let all = repo.vault_intent_list(None).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].title, "Task A");
        assert_eq!(all[1].title, "Task B");
    }

    #[test]
    fn test_intent_list_with_status_filter() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let r1 = repo
            .vault_intent_create(create_opts_with_session("Backlog item", "s1", 1))
            .unwrap();

        let r2 = repo
            .vault_intent_create(create_opts_with_session("In progress item", "s1", 2))
            .unwrap();

        // Move second intent to in-progress
        repo.vault_intent_update(
            &r2.id,
            IntentUpdateOptions {
                status: Some("in-progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let backlog = repo.vault_intent_list(Some("backlog")).unwrap();
        assert_eq!(backlog.len(), 1);
        assert_eq!(backlog[0].id, r1.id);

        let in_progress = repo.vault_intent_list(Some("in-progress")).unwrap();
        assert_eq!(in_progress.len(), 1);
        assert_eq!(in_progress[0].id, r2.id);

        let all = repo.vault_intent_list(Some("all")).unwrap();
        assert_eq!(all.len(), 2);
    }

    #[test]
    fn test_intent_show() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Show me")).unwrap();

        let entry = repo.vault_intent_show(&result.id).unwrap();
        assert_eq!(entry.entry_type, VaultEntryType::Intent);
        let content = String::from_utf8_lossy(&entry.content_bytes);
        assert!(content.contains("# Show me"));
    }

    #[test]
    fn test_intent_update() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Update me")).unwrap();

        let updated = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("in-progress".to_string()),
                    assignee: Some("bob".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(updated.status, "in-progress");
        assert_eq!(updated.assignee, Some("bob".to_string()));

        // Manifest should reflect update
        let manifest = repo.vault_manifest().unwrap();
        assert_eq!(manifest.intents[&result.id].status, "in-progress");
    }

    #[test]
    fn test_intent_update_preserves_reason_and_lineage_metadata() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo
            .vault_intent_create(create_opts("Use prior project knowledge"))
            .unwrap();

        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                status: Some("icebox".to_string()),
                reason: Some("Waiting for the upstream API".to_string()),
                informed_by: Some(vec![
                    "memory:auth-decision".to_string(),
                    "urn:atomic:memory:retry-policy".to_string(),
                    "memory:auth-decision".to_string(),
                ]),
                ..Default::default()
            },
        )
        .unwrap();

        let entry = repo.vault_intent_show(&result.id).unwrap();
        let fm: serde_json::Value = serde_json::from_str(&entry.frontmatter_json).unwrap();
        assert_eq!(fm["icebox_reason"], "Waiting for the upstream API");
        assert!(fm["iceboxed_at"].is_string());
        assert_eq!(
            fm["informedBy"],
            serde_json::json!(["memory:auth-decision", "urn:atomic:memory:retry-policy"])
        );

        for name in ["auth-decision", "retry-policy"] {
            repo.vault_store(
                &format!("memory/{name}.md"),
                VaultEntryType::Memory,
                name.as_bytes().to_vec(),
                "{}".into(),
            )
            .unwrap();
        }
        let project = repo.project_id().unwrap();
        let (_, edges) = repo.vault_extract_kg(&result.intent_file, &entry).unwrap();
        assert!(edges.iter().any(|edge| {
            edge.kind == atomic_core::kg::ontology::Predicate::InformedBy
                && edge.to_id == atomic_core::kg::iri::mint_memory(&project, "auth-decision")
        }));
        let retry_policy = edges
            .iter()
            .find(|edge| {
                edge.kind == atomic_core::kg::ontology::Predicate::InformedBy
                    && edge.to_id == atomic_core::kg::iri::mint_memory(&project, "retry-policy")
            })
            .expect("missing retry-policy lineage edge");
        let metadata = retry_policy.metadata.as_ref().unwrap();
        assert_eq!(metadata["rdf_target"], "urn:atomic:memory:retry-policy");
        assert_eq!(
            metadata["derived_from_vault_path"],
            result.intent_file.as_str()
        );
    }

    #[test]
    fn test_intent_update_preserves_disk_edits() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo
            .vault_intent_create(create_opts("Preserve me"))
            .unwrap();

        // Simulate user/agent editing the intent file on disk
        let intent_path = repo.vault_dir().join(&result.intent_file);
        assert!(intent_path.exists(), "intent file should exist on disk");

        // Read the current file, replace the template body with real content
        let original = std::fs::read_to_string(&intent_path).unwrap();
        assert!(
            original.contains("REPLACE"),
            "template should have REPLACE placeholders"
        );

        // Write a fully filled-in intent body (keep frontmatter, replace body)
        let edited = original.split("---\n").collect::<Vec<_>>();
        // edited[0] is empty (before first ---), edited[1] is frontmatter, edited[2..] is body
        let new_body = r#"
## Problem
The authentication module has no rate limiting.

## Acceptance Criteria
- [ ] Login attempts are rate-limited to 5 per minute
- [ ] Failed attempts return 429 status code

## TODOs
- [ ] `PRES-1/1` Add rate limiter middleware
"#;
        let new_content = format!("---\n{}---\n{}", edited[1], new_body);
        std::fs::write(&intent_path, &new_content).unwrap();

        // Now run update — this should preserve the disk body
        let updated = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("done".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(updated.status, "done");

        // Read the file back from disk — body must still have our edits
        let final_content = std::fs::read_to_string(&intent_path).unwrap();
        assert!(
            final_content.contains("rate limiting"),
            "Problem statement should survive update. Got:\n{}",
            final_content
        );
        assert!(
            final_content.contains("429 status code"),
            "Acceptance criteria should survive update. Got:\n{}",
            final_content
        );
        assert!(
            final_content.contains("PRES-1/1"),
            "TODOs should survive update. Got:\n{}",
            final_content
        );
        assert!(
            !final_content.contains("REPLACE"),
            "Template placeholders should NOT reappear. Got:\n{}",
            final_content
        );

        // Also verify redb has the updated content
        let entry = repo.vault_intent_show(&result.id).unwrap();
        let stored_body = String::from_utf8_lossy(&entry.content_bytes);
        assert!(
            stored_body.contains("rate limiting"),
            "redb body should have disk edits. Got:\n{}",
            stored_body
        );
    }

    #[test]
    fn test_intent_update_done_rejected_when_task_incomplete() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo
            .vault_intent_create(create_opts("Rate limiting"))
            .unwrap();

        // A canonical body whose task is still open while we assert `done`.
        let body = "\
:::why\nNeed rate limiting.\n:::\n\n\
:::acceptance-criterion{#ac-1 status=met verifiedBy=did:atomic:lee evidence=urn:atomic:change:01J8}\n\
Login attempts are rate-limited.\n:::\n\n\
:::task{#t1 status=open satisfies=ac-1}\nAdd rate limiter middleware.\n:::";

        let err = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("done".to_string()),
                    content: Some(body.to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();

        let msg = err.to_string();
        assert!(
            msg.contains("checklist is not complete") && msg.contains("every task must be done"),
            "unexpected error: {msg}"
        );

        // The rejected write must not have flipped the manifest status.
        let manifest = repo.vault_manifest().unwrap();
        assert_ne!(manifest.intents[&result.id].status, "done");
    }

    #[test]
    fn test_intent_update_done_allowed_when_checklist_complete() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo
            .vault_intent_create(create_opts("Rate limiting"))
            .unwrap();

        // Same intent, but every task done and every criterion met.
        let body = "\
:::why\nNeed rate limiting.\n:::\n\n\
:::acceptance-criterion{#ac-1 status=met verifiedBy=did:atomic:lee evidence=urn:atomic:change:01J8}\n\
Login attempts are rate-limited.\n:::\n\n\
:::task{#t1 status=done satisfies=ac-1}\nAdd rate limiter middleware.\n:::";

        let updated = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("done".to_string()),
                    content: Some(body.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.status, "done");
    }

    #[test]
    fn test_intent_update_needs_review_rejected_when_task_incomplete() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo
            .vault_intent_create(create_opts("Rate limiting"))
            .unwrap();

        // A canonical body whose task is still open while we flag
        // `needs-review` — the same write-time guard as a done grant.
        let body = "\
:::why\nNeed rate limiting.\n:::\n\n\
:::acceptance-criterion{#ac-1 status=met verifiedBy=did:atomic:lee evidence=urn:atomic:change:01J8}\n\
Login attempts are rate-limited.\n:::\n\n\
:::task{#t1 status=open satisfies=ac-1}\nAdd rate limiter middleware.\n:::";

        let err = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("needs-review".to_string()),
                    content: Some(body.to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();

        let msg = err.to_string();
        assert!(
            msg.contains("checklist is not complete") && msg.contains("every task must be done"),
            "unexpected error: {msg}"
        );

        // The rejected write must not have flipped the manifest status.
        let manifest = repo.vault_manifest().unwrap();
        assert_ne!(manifest.intents[&result.id].status, "needs-review");
    }

    #[test]
    fn test_intent_update_needs_review_allowed_when_checklist_complete() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo
            .vault_intent_create(create_opts("Rate limiting"))
            .unwrap();

        let updated = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("needs-review".to_string()),
                    content: Some(DONE_BODY.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.status, "needs-review");

        // A handoff is not a grant: no done-substance pin is stamped.
        let manifest = repo.vault_manifest().unwrap();
        assert!(manifest.intents[&result.id].done_substance_hash.is_none());
    }

    /// A canonical intent body whose checklist is complete (every AC met, every
    /// task done) so the rollup gate admits a `done` grant.
    const DONE_BODY: &str = "\
:::why\nNeed rate limiting.\n:::\n\n\
:::acceptance-criterion{#ac-1 status=met verifiedBy=did:atomic:lee evidence=urn:atomic:change:01J8}\n\
Login attempts are rate-limited.\n:::\n\n\
:::task{#t1 status=done satisfies=ac-1}\nAdd rate limiter middleware.\n:::";

    /// (c) Granting `done` stamps the intent's current `intentSubstanceHash`
    /// into frontmatter (`doneSubstanceHash`) and mirrors it into the manifest.
    #[test]
    fn test_done_grant_stamps_substance_pin() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo.vault_intent_create(create_opts("Pin me")).unwrap();

        let updated = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("done".to_string()),
                    content: Some(DONE_BODY.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(updated.status, "done");

        // Frontmatter carries the granted-at pin, and it is a real content hash.
        let entry = repo.vault_intent_show(&result.id).unwrap();
        let fm: serde_json::Value = serde_json::from_str(&entry.frontmatter_json).unwrap();
        let pin = fm["doneSubstanceHash"]
            .as_str()
            .expect("doneSubstanceHash must be stamped on a done grant");
        assert!(pin.starts_with("blake3:"), "pin is a content hash: {pin}");

        // The pin equals the intent's current substance hash (excludes review
        // state, so the stamp itself cannot have moved it).
        let node = atomic_canonical::lift::lift_intent(
            fm.as_object().unwrap(),
            &String::from_utf8_lossy(&entry.content_bytes),
        )
        .unwrap();
        assert_eq!(pin, atomic_canonical::intent_substance_hash(&node));

        // The manifest mirror is set too.
        let manifest = repo.vault_manifest().unwrap();
        let summary = manifest
            .intents
            .get(&result.id)
            .expect("intent present in manifest");
        assert_eq!(summary.done_substance_hash.as_deref(), Some(pin));
    }

    /// (a) A `done` Draft intent whose AC definition is edited lapses back to
    /// `in_progress`, recording the drift as the reason and clearing the pin.
    #[test]
    fn test_done_draft_intent_lapses_on_substance_edit() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo.vault_intent_create(create_opts("Lapse me")).unwrap();

        // The authoring view must be Draft for the lapse to apply (the default
        // `dev` view is Shared).
        let view_name = repo.current_view().to_string();
        repo.set_view_scope(&view_name, atomic_core::pristine::ViewScope::Draft)
            .unwrap();

        let granted = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("done".to_string()),
                    content: Some(DONE_BODY.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(granted.status, "done");

        // Edit the AC's definition text — the reviewable substance drifts.
        // `force` is required because the done-body-edit gate rejects body
        // rewrites of a started (non-backlog) intent.
        let edited = "\
:::why\nNeed rate limiting.\n:::\n\n\
:::acceptance-criterion{#ac-1 status=met verifiedBy=did:atomic:lee evidence=urn:atomic:change:01J8}\n\
Login attempts are rate-limited to five per minute, precisely.\n:::\n\n\
:::task{#t1 status=done satisfies=ac-1}\nAdd rate limiter middleware.\n:::";

        let lapsed = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    content: Some(edited.to_string()),
                    force: true,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            lapsed.status, "in_progress",
            "a Draft done grant must lapse when its substance drifts"
        );

        let entry = repo.vault_intent_show(&result.id).unwrap();
        let fm: serde_json::Value = serde_json::from_str(&entry.frontmatter_json).unwrap();
        assert_eq!(fm["status"], "in_progress");
        assert!(
            fm["doneLapsedReason"]
                .as_str()
                .unwrap()
                .contains("substance drifted"),
            "lapse reason recorded: {:?}",
            fm["doneLapsedReason"]
        );
        assert!(
            fm.get("doneSubstanceHash").is_none(),
            "pin cleared on lapse"
        );

        let manifest = repo.vault_manifest().unwrap();
        let summary = manifest.intents.get(&result.id).unwrap();
        assert_eq!(summary.status, "in_progress");
        assert!(summary.done_lapsed_reason.is_some());
        assert!(summary.done_substance_hash.is_none());
    }

    /// (b) An unrelated metadata edit on a `done` Draft intent does NOT lapse it
    /// (the substance hash is unchanged) — it stays `done` with its pin intact.
    #[test]
    fn test_done_draft_intent_survives_unrelated_metadata_edit() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let result = repo
            .vault_intent_create(create_opts("Keep me done"))
            .unwrap();

        let view_name = repo.current_view().to_string();
        repo.set_view_scope(&view_name, atomic_core::pristine::ViewScope::Draft)
            .unwrap();

        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                status: Some("done".to_string()),
                content: Some(DONE_BODY.to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        // A metadata-only edit (assignee) leaves the substance untouched.
        let after = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    assignee: Some("someone-else".to_string()),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(
            after.status, "done",
            "an unrelated metadata edit must not lapse a done grant"
        );

        let entry = repo.vault_intent_show(&result.id).unwrap();
        let fm: serde_json::Value = serde_json::from_str(&entry.frontmatter_json).unwrap();
        assert_eq!(fm["status"], "done");
        assert!(
            fm["doneSubstanceHash"].is_string(),
            "pin retained across an unrelated edit"
        );
        assert!(fm.get("doneLapsedReason").is_none());
    }

    #[test]
    fn test_intent_update_body_content() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Body edit")).unwrap();
        let new_body = "# Body edit\n\n## Problem\n\nThe widget leaks memory.\n";

        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                content: Some(new_body.to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let after = repo.vault_intent_show(&result.id).unwrap();
        assert_eq!(String::from_utf8_lossy(&after.content_bytes), new_body);
    }

    #[test]
    fn test_intent_update_without_content_preserves_body() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Keep body")).unwrap();
        // Read the original content from disk (since update without content reads from disk)
        let intent_path = repo.vault_dir().join(&result.intent_file);
        let disk_content = std::fs::read_to_string(&intent_path).unwrap();
        let (_, original_body) =
            crate::repository::vault::parse_vault_frontmatter_at(None, &disk_content);

        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                priority: Some("high".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let after = repo.vault_intent_show(&result.id).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&after.content_bytes),
            original_body,
            "body should be unchanged after frontmatter-only update"
        );
    }

    #[test]
    fn test_intent_update_body_and_frontmatter_together() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Combined")).unwrap();
        let new_body = "# Combined\n\nFully rewritten.\n";
        let updated = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    status: Some("review".to_string()),
                    priority: Some("high".to_string()),
                    content: Some(new_body.to_string()),
                    ..Default::default()
                },
            )
            .unwrap();

        assert_eq!(updated.status, "review");
        assert_eq!(updated.priority, "high");
        assert_eq!(
            String::from_utf8_lossy(&repo.vault_intent_show(&result.id).unwrap().content_bytes),
            new_body
        );
    }

    #[test]
    fn test_intent_delete_backlog_removes_manifest_entry_and_file() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Delete me")).unwrap();
        let materialized = repo.vault_dir().join(&result.intent_file);
        assert!(materialized.exists());

        let deleted = repo.vault_intent_delete(&result.id).unwrap();
        assert_eq!(deleted.id, result.id);
        assert_eq!(deleted.intent_file, result.intent_file);

        let manifest = repo.vault_manifest().unwrap();
        assert!(!manifest.intents.contains_key(&result.id));
        assert!(repo.vault_retrieve(&result.intent_file).unwrap().is_none());
        assert!(!materialized.exists());
    }

    #[test]
    fn test_intent_delete_rejects_non_backlog_intent() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Started")).unwrap();
        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                status: Some("in-progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let err = repo.vault_intent_delete(&result.id).unwrap_err();
        assert!(err
            .to_string()
            .contains("only backlog intents can be deleted"));
        assert!(repo.vault_retrieve(&result.intent_file).unwrap().is_some());
    }

    #[test]
    fn test_intent_delete_rejects_linked_goal() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let intent = repo.vault_intent_create(create_opts("Linked")).unwrap();
        repo.vault_store(
            "goals/test-goal/_goal.md",
            VaultEntryType::Session,
            b"# Goal".to_vec(),
            r#"{"goal_id":"test-goal","status":"active"}"#.to_string(),
        )
        .unwrap();
        repo.vault_intent_link(&intent.id, "test-goal").unwrap();

        let err = repo.vault_intent_delete(&intent.id).unwrap_err();
        assert!(err.to_string().contains("linked to 1 goal"));
        assert!(repo.vault_retrieve(&intent.intent_file).unwrap().is_some());
    }

    #[test]
    fn test_intent_delete_rejects_goal_started_with_intent() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let intent = repo
            .vault_intent_create(create_opts("Started from goal"))
            .unwrap();
        repo.vault_goal_start(GoalStartOptions {
            name: Some("test-goal".to_string()),
            intent: Some(intent.id.clone()),
            ..Default::default()
        })
        .unwrap();

        // Goal start stores the canonical relationship on the goal summary.
        // Deletion must not rely only on the intent's cached goal count.
        let manifest = repo.vault_manifest().unwrap();
        assert_eq!(manifest.intents[&intent.id].goals, 0);
        assert_eq!(
            manifest.goals["test-goal"].intent.as_deref(),
            Some(intent.id.as_str())
        );

        let err = repo.vault_intent_delete(&intent.id).unwrap_err();
        assert!(err.to_string().contains("linked to 1 goal"));
        assert!(repo.vault_retrieve(&intent.intent_file).unwrap().is_some());
    }

    #[test]
    fn test_intent_update_body_rejects_started_intent_without_force() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Started")).unwrap();
        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                status: Some("in-progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let before = repo.vault_intent_show(&result.id).unwrap().content_bytes;
        let err = repo
            .vault_intent_update(
                &result.id,
                IntentUpdateOptions {
                    content: Some("# Rewritten".to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();

        assert!(err.to_string().contains("Retry with force enabled"));
        assert_eq!(
            repo.vault_intent_show(&result.id).unwrap().content_bytes,
            before
        );
    }

    #[test]
    fn test_intent_update_body_rejects_goal_reference_without_force() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let intent = repo.vault_intent_create(create_opts("Linked")).unwrap();
        repo.vault_goal_start(GoalStartOptions {
            name: Some("test-goal".to_string()),
            intent: Some(intent.id.clone()),
            ..Default::default()
        })
        .unwrap();

        let err = repo
            .vault_intent_update(
                &intent.id,
                IntentUpdateOptions {
                    content: Some("# Rewritten".to_string()),
                    ..Default::default()
                },
            )
            .unwrap_err();

        assert!(err.to_string().contains("Retry with force enabled"));
    }

    #[test]
    fn test_intent_update_body_force_allows_started_intent() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("Started")).unwrap();
        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                status: Some("in-progress".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let new_body = "# Rewritten with explicit force\n";
        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                content: Some(new_body.to_string()),
                force: true,
                ..Default::default()
            },
        )
        .unwrap();

        assert_eq!(
            String::from_utf8_lossy(&repo.vault_intent_show(&result.id).unwrap().content_bytes),
            new_body
        );
    }

    #[test]
    fn test_intent_link_goal() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        // Create intent
        let intent = repo.vault_intent_create(create_opts("Link test")).unwrap();

        // Manually store a goal entry so the link check passes
        repo.vault_store(
            "goals/test-goal/_goal.md",
            VaultEntryType::Session,
            b"# Goal".to_vec(),
            r#"{"goal_id":"test-goal","status":"active"}"#.to_string(),
        )
        .unwrap();

        // Link
        repo.vault_intent_link(&intent.id, "test-goal").unwrap();

        // Manifest should show 1 linked goal
        let manifest = repo.vault_manifest().unwrap();
        assert_eq!(manifest.intents[&intent.id].goals, 1);
    }

    #[test]
    fn test_intent_link_nonexistent_goal() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let intent = repo.vault_intent_create(create_opts("Link test")).unwrap();

        assert!(repo.vault_intent_link(&intent.id, "nonexistent").is_err());
    }

    #[test]
    fn test_normalize_intent_id() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        // Create one intent; capture its human key + ULID.
        let created = repo.vault_intent_create(create_opts("Test")).unwrap();
        let human_key = created.id.clone();

        // A bare number resolves to the current project + author + seq.
        assert_eq!(repo.normalize_intent_id("1").unwrap(), human_key);

        // The full human key resolves to itself (project case-normalized).
        assert_eq!(repo.normalize_intent_id(&human_key).unwrap(), human_key);
        assert_eq!(
            repo.normalize_intent_id(&human_key.to_lowercase()).unwrap(),
            human_key
        );

        // A ULID (and a prefix of it) resolves to the same intent's human key.
        assert_eq!(repo.normalize_intent_id(&created.uid).unwrap(), human_key);
        assert_eq!(
            repo.normalize_intent_id(&created.uid[..8]).unwrap(),
            human_key
        );
    }

    #[test]
    fn test_normalize_intent_id_rejects_ambiguous_prefix() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let first = repo.vault_intent_create(create_opts("First")).unwrap();
        let second = repo.vault_intent_create(create_opts("Second")).unwrap();
        let first_uid = "01KTEST0000000000000000001";
        let second_uid = "01KTEST0000000000000000002";

        let mut txn = repo.pristine.write_txn().unwrap();
        let mut manifest = txn.get_vault_manifest().unwrap();
        manifest.intents.get_mut(&first.id).unwrap().uid = first_uid.into();
        manifest.intents.get_mut(&second.id).unwrap().uid = second_uid.into();
        txn.put_vault_manifest(&manifest).unwrap();
        txn.commit().unwrap();

        // A complete UID remains exact.
        assert_eq!(repo.normalize_intent_id(first_uid).unwrap(), first.id);

        // A shared prefix must never pick whichever HashMap entry appears first.
        let error = repo.normalize_intent_id("01KTEST").unwrap_err();
        match error {
            RepositoryError::AmbiguousIntent { prefix, matches } => {
                assert_eq!(prefix, "01KTEST");
                assert_eq!(matches, vec![first_uid.to_string(), second_uid.to_string()]);
            }
            other => panic!("expected ambiguous intent error, got {other:?}"),
        }
    }

    #[test]
    fn test_intent_show_not_found() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        assert!(repo.vault_intent_show("VAULT-999").is_err());
    }

    #[test]
    fn test_vault_intent_path_resolves_legacy_manifest_entry() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let intent = repo
            .vault_intent_create(create_opts("Legacy path lookup"))
            .unwrap();

        // Simulate a manifest created before IntentSummary.vault_path existed.
        let mut txn = repo.pristine.write_txn().unwrap();
        let mut manifest = txn.get_vault_manifest().unwrap();
        manifest
            .intents
            .get_mut(&intent.id)
            .unwrap()
            .vault_path
            .clear();
        txn.put_vault_manifest(&manifest).unwrap();
        txn.commit().unwrap();

        assert_eq!(
            repo.vault_intent_path(&intent.id).unwrap(),
            Some(intent.intent_file)
        );
    }

    /// A pre-ULID intent is keyed in the manifest by its dash-style id and has
    /// no `uid`. `parse_intent_reference` classifies such a reference as a ULID
    /// (no `::`, not all digits), so resolution must fall back to the manifest
    /// key or the intent becomes unaddressable while still being listed.
    #[test]
    fn test_resolve_legacy_dash_id_without_uid() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let intent = repo
            .vault_intent_create(create_opts("Legacy dash id"))
            .unwrap();

        // Rewrite the manifest to look like a pre-ULID entry: keyed `TEST-1`,
        // with no uid and no human key.
        let mut txn = repo.pristine.write_txn().unwrap();
        let mut manifest = txn.get_vault_manifest().unwrap();
        let mut summary = manifest.intents.remove(&intent.id).unwrap();
        summary.uid.clear();
        summary.human_key.clear();
        manifest.intents.insert("TEST-1".to_string(), summary);
        txn.put_vault_manifest(&manifest).unwrap();
        txn.commit().unwrap();

        assert_eq!(repo.resolve_intent_key("TEST-1").unwrap(), "TEST-1");
        // Case-insensitively too, matching the `HumanKey` arm's behavior.
        assert_eq!(repo.resolve_intent_key("test-1").unwrap(), "TEST-1");
        // A genuinely absent reference must still fail rather than resolve.
        assert!(repo.resolve_intent_key("NOPE-9").is_err());
    }

    /// The legacy fallback must not shadow ULID resolution: a modern intent is
    /// still resolvable by full key, bare sequence, and ULID prefix.
    #[test]
    fn test_resolve_modern_intent_unaffected_by_legacy_fallback() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());
        let intent = repo
            .vault_intent_create(create_opts("Modern identity"))
            .unwrap();

        let uid = {
            let manifest = repo.vault_manifest().unwrap();
            manifest.intents[&intent.id].uid.clone()
        };
        assert!(!uid.is_empty(), "a new intent must have a ULID");

        assert_eq!(repo.resolve_intent_key(&intent.id).unwrap(), intent.id);
        assert_eq!(repo.resolve_intent_key(&uid).unwrap(), intent.id);
        assert_eq!(repo.resolve_intent_key(&uid[..10]).unwrap(), intent.id);
    }

    #[test]
    fn test_intent_create_without_vault() {
        let dir = tempdir().unwrap();
        let repo = Repository::init(dir.path()).unwrap();
        // Do NOT init vault
        let result = repo.vault_intent_create(IntentCreateOptions {
            title: "Should fail".to_string(),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: None,
        });
        assert!(result.is_err());
    }

    #[test]
    fn test_intent_create_default_priority() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo
            .vault_intent_create(create_opts("Default priority"))
            .unwrap();

        let manifest = repo.vault_manifest().unwrap();
        assert_eq!(manifest.intents[&result.id].priority, "medium");
    }

    #[test]
    fn test_intent_link_idempotent_frontmatter() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let intent = repo
            .vault_intent_create(create_opts("Idempotent link"))
            .unwrap();

        // Create a goal entry
        repo.vault_store(
            "goals/my-goal/_goal.md",
            VaultEntryType::Session,
            b"# Goal".to_vec(),
            r#"{"goal_id":"my-goal","status":"active"}"#.to_string(),
        )
        .unwrap();

        // Link twice
        repo.vault_intent_link(&intent.id, "my-goal").unwrap();
        repo.vault_intent_link(&intent.id, "my-goal").unwrap();

        // Frontmatter goals array should have the entry only once
        let entry = repo.vault_intent_show(&intent.id).unwrap();
        let fm: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&entry.frontmatter_json).unwrap();
        let goals = fm.get("goals").unwrap().as_array().unwrap();
        assert_eq!(goals.len(), 1);

        // The manifest count follows unique links as well.
        let manifest = repo.vault_manifest().unwrap();
        assert_eq!(manifest.intents[&intent.id].goals, 1);
    }

    #[test]
    fn test_normalize_invalid_id() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.normalize_intent_id("notanumber");
        assert!(result.is_err());
    }

    #[test]
    fn test_intent_create_manual_mode() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        // "Manual" (no session/turn) intents use the same flat ULID path;
        // session/turn are provenance metadata, not a path namespace.
        let result = repo
            .vault_intent_create(create_opts_manual("Manual intent"))
            .unwrap();

        assert_eq!(
            result.intent_file,
            format!("intents/{}/intent.md", result.uid)
        );

        // Should still be retrievable by its human key.
        let entry = repo.vault_intent_show(&result.id).unwrap();
        let content = String::from_utf8_lossy(&entry.content_bytes);
        assert!(content.contains("# Manual intent"));
    }

    #[test]
    fn test_intent_create_view_name_in_result() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo.vault_intent_create(create_opts("View check")).unwrap();

        // The view_name should match the repo's current view.
        assert_eq!(result.view_name, repo.current_view());
        // The path is flat and ULID-scoped (the view lives in frontmatter now).
        assert_eq!(
            result.intent_file,
            format!("intents/{}/intent.md", result.uid)
        );
    }

    #[test]
    fn test_intent_create_view_in_frontmatter() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo
            .vault_intent_create(create_opts("Frontmatter view"))
            .unwrap();

        let entry = repo.vault_intent_show(&result.id).unwrap();
        let fm: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(&entry.frontmatter_json).unwrap();
        assert_eq!(
            fm.get("view").and_then(|v| v.as_str()),
            Some(repo.current_view())
        );
    }

    #[test]
    fn test_intent_update_syncs_title_to_manifest() {
        let dir = tempdir().unwrap();
        let repo = init_repo_with_vault(dir.path());

        let result = repo
            .vault_intent_create(create_opts("Original title"))
            .unwrap();

        repo.vault_intent_update(
            &result.id,
            IntentUpdateOptions {
                title: Some("Updated title".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        // Manifest should have the updated title
        let manifest = repo.vault_manifest().unwrap();
        assert_eq!(manifest.intents[&result.id].title, "Updated title");

        // List should show the updated title
        let all = repo.vault_intent_list(None).unwrap();
        assert_eq!(all[0].title, "Updated title");
    }

    /// Split a created key into `(project, author, seq)`.
    fn key_parts(key: &str) -> (String, String, u32) {
        let parts: Vec<&str> = key.split(HUMAN_KEY_SEP).collect();
        assert_eq!(parts.len(), 3, "not a human key: {key}");
        (
            parts[0].to_string(),
            parts[1].to_string(),
            parts[2].parse().unwrap(),
        )
    }

    /// The client sends no key: the next free sequence is assigned against
    /// the repository's FULL intent history — entries in the database count
    /// even when no manifest row knows them (a sandbox cache's bootstrap
    /// shape), and the per-author counter advances past everything.
    #[test]
    fn assignment_scans_full_intent_history() {
        let (repo, _dir) = {
            let dir = tempdir().unwrap();
            (init_repo_with_vault(dir.path()), dir)
        };
        let first = repo.vault_intent_create(create_opts("First")).unwrap();
        let (project, author, seq) = key_parts(&first.id);
        assert_eq!(seq, 1);

        // An intent entry the manifest has no row for — a higher sequence
        // that only the entry's frontmatter remembers (the shape a clone or
        // sandbox cache bootstraps from files).
        let ghost_key = VaultManifest::compose_human_key(&project, &author, 7);
        let ghost_fm = serde_json::json!({
            "uid": ulid::Ulid::new().to_string(),
            "id": ghost_key,
            "project": project,
            "author": author,
            "seq": 7,
            "title": "Ghost",
            "status": "backlog",
        });
        repo.vault_store(
            "intents/_manual/_ghost/intent.md",
            VaultEntryType::Intent,
            b"# Ghost".to_vec(),
            ghost_fm.to_string(),
        )
        .unwrap();

        // The next assigned sequence skips the ghost: 8, not 2.
        let second = repo.vault_intent_create(create_opts("Second")).unwrap();
        let (_, _, seq) = key_parts(&second.id);
        assert_eq!(
            seq, 8,
            "the full history, not just the manifest, bounds the sequence"
        );
    }

    /// An explicit key is verified against the full repository state, and a
    /// collision is refused loudly — including a key only an entry (not the
    /// manifest) knows, and including from a sibling view.
    #[test]
    fn explicit_colliding_key_is_rejected() {
        let (mut repo, _dir) = {
            let dir = tempdir().unwrap();
            (init_repo_with_vault(dir.path()), dir)
        };
        let first = repo.vault_intent_create(create_opts("First")).unwrap();

        // Same view: refused.
        let err = repo
            .vault_intent_create_with_key(create_opts("Dup"), Some(&first.id))
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::IntentKeyExists { ref key } if *key == first.id),
            "expected a loud collision, got {err:?}"
        );

        // A sibling view the manifest has no row for: still refused.
        let base = repo.current_view().to_string();
        repo.create_view_from("sibling", &base).unwrap();
        let working_copy = repo.require_working_copy_id().unwrap();
        repo.switch_view(working_copy, "sibling").unwrap();
        let err = repo
            .vault_intent_create_with_key(create_opts("Dup"), Some(&first.id))
            .unwrap_err();
        assert!(
            matches!(err, RepositoryError::IntentKeyExists { .. }),
            "a sibling view must not reuse the key either, got {err:?}"
        );

        // Malformed explicit keys are refused before anything is written.
        for bad in ["no-separator", "PROJ::alice::0", "PROJ::alice::x"] {
            let err = repo
                .vault_intent_create_with_key(create_opts("Bad"), Some(bad))
                .unwrap_err();
            assert!(
                matches!(err, RepositoryError::MalformedIntentKey { .. }),
                "expected {bad} to be refused as malformed, got {err:?}"
            );
        }
        assert_eq!(repo.vault_intent_list(None).unwrap().len(), 1);
    }

    /// A number is never reused after the intent is deleted: the counter
    /// survives the delete, and a fresh clone that bootstraps from files
    /// (no counter memory at all) still scans the history of live entries.
    #[test]
    fn numbers_are_not_reused_after_delete() {
        let (repo, _dir) = {
            let dir = tempdir().unwrap();
            (init_repo_with_vault(dir.path()), dir)
        };
        let first = repo.vault_intent_create(create_opts("Doomed")).unwrap();
        let second = repo.vault_intent_create(create_opts("Keeper")).unwrap();

        repo.vault_intent_delete(&first.id).unwrap();

        let third = repo.vault_intent_create(create_opts("After")).unwrap();
        let (_, _, seq) = key_parts(&third.id);
        let (_, _, second_seq) = key_parts(&second.id);
        assert_eq!(
            seq,
            second_seq + 1,
            "the deleted key's number must stay burned"
        );

        // And a fresh database bootstrapped from the surviving files (the
        // clone/pull shape: no counter memory, only entries) continues past
        // the live keys rather than re-issuing one.
        let (fresh, _fresh_dir) = {
            let fresh_dir = tempdir().unwrap();
            (init_repo_with_vault(fresh_dir.path()), fresh_dir)
        };
        let entries = repo
            .vault_list("intents/", Some(VaultEntryType::Intent))
            .unwrap();
        assert!(!entries.is_empty());
        for meta in &entries {
            let entry = repo.vault_retrieve(&meta.path).unwrap().unwrap();
            fresh
                .vault_store(
                    &meta.path,
                    VaultEntryType::Intent,
                    entry.content_bytes,
                    entry.frontmatter_json,
                )
                .unwrap();
        }
        let created = fresh.vault_intent_create(create_opts("Fresh")).unwrap();
        let (_, author, seq) = key_parts(&created.id);
        let max_live = entries
            .iter()
            .filter_map(|meta| {
                let entry = repo.vault_retrieve(&meta.path).unwrap().unwrap();
                let fm: serde_json::Value = serde_json::from_str(&entry.frontmatter_json).ok()?;
                let a = fm.get("author")?.as_str()?;
                let s = fm.get("seq")?.as_u64()? as u32;
                (a == author).then_some(s)
            })
            .max()
            .unwrap();
        assert_eq!(seq, max_live + 1);
    }
}
