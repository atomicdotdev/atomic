//! Directive-based review work, pinned evidence and coordinated human approval.
//!
//! Report generation is not approval. Only an explicit approval action signs the
//! decision and advances the review and its source intent in one transaction.

use std::collections::{BTreeMap, BTreeSet};

use atomic_canonical::{review_graph::ReviewScope, CanonicalNode};
use atomic_core::{
    pristine::{VaultEntry, VaultEntryType},
    types::{Base32, Hash},
};
use atomic_identity::{identity::Identity, keypair::KeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{Repository, RepositoryError};
use crate::intent_bridge as bridge;

mod cards;
use atomic_canonical::review_work::{CardOutcome, CriterionEvidence, ReviewWorklist};

fn criterion_sources(node: &CanonicalNode, state: &str) -> Vec<CriterionEvidence> {
    node.has_acceptance_criterion
        .iter()
        .map(|criterion| {
            let mut anchors: Vec<_> = criterion.evidence.iter().cloned().collect();
            anchors.extend(
                criterion
                    .verifications
                    .iter()
                    .filter(|v| v.scope == "ac" && v.observed_at_merkle == state)
                    .filter_map(|v| v.reference.clone()),
            );
            CriterionEvidence {
                intent: node.id.clone(),
                criterion: criterion.id.clone(),
                text: criterion.text.clone(),
                anchors,
            }
        })
        .collect()
}

pub const PREFIX: &str = "review-workflows/";
const SCHEMA: &str = "atomic.review-workflow.v1";
const CRITERION_SCHEMA: &str = "atomic.review-workflow.v2";
const SOURCE_SCHEMA: &str = "atomic.review-workflow.v3";
const REVIEW_TEMPLATE: &str = include_str!("../../vault/templates/review.md");

fn refused(message: impl std::fmt::Display) -> RepositoryError {
    RepositoryError::InvalidOperation {
        message: format!("review workflow: {message}"),
    }
}

fn digest(value: &impl Serialize) -> Result<String, RepositoryError> {
    let value = serde_json::to_value(value).map_err(refused)?;
    Ok(Hash::of(atomic_canonical::jcs::canonicalize(&value).as_bytes()).to_base32())
}

pub(super) fn approval_hash(approval: &Value) -> Result<String, RepositoryError> {
    digest(approval)
}

/// Self-contained authentication, not an independent-review or trust-policy grant.
pub(super) fn verified_approval(bytes: &[u8]) -> Result<Value, RepositoryError> {
    let value = atomic_canonical::jcs::admit_document(bytes).map_err(refused)?;
    if !matches!(
        value["schema"].as_str(),
        Some("atomic.review-approval.v1" | "atomic.review-approval.v2")
    ) || value["outcome"] != "approved"
    {
        return Err(refused("unsupported approval document"));
    }
    let key = atomic_identity::keypair::PublicKey::from_base32(
        value["publicKey"]
            .as_str()
            .ok_or_else(|| refused("approval public key missing"))?,
    )
    .map_err(refused)?;
    let did = atomic_canonical::did::did_for_public_key(&key);
    if value["approvedBy"] != did || value["signedBy"] != did || value["attributedTo"] != did {
        return Err(refused("approval identity/key mismatch"));
    }
    atomic_canonical::proof::verify_value(&value, &key).map_err(refused)?;
    if value["schema"] == "atomic.review-approval.v2" {
        let cards = value["criterionReviews"]
            .as_array()
            .filter(|cards| !cards.is_empty())
            .ok_or_else(|| refused("criterion approval has no reviewed cards"))?;
        if !value["coverageComplete"].is_boolean()
            || cards.iter().any(|card| {
                card["approvedBy"] != did
                    || card["outcome"] != "met"
                    || card["resultHash"] != atomic_canonical::review_work::digest(&card["result"])
            })
        {
            return Err(refused("criterion/card approval bindings are inconsistent"));
        }
    }
    Ok(value)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkPin {
    pub key: String,
    pub intent: String,
    pub source_hash: String,
    pub path: String,
}

/// Immutable evidence used to generate the source's criterion judgments.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSubject {
    pub schema: String,
    pub scope: ReviewScope,
    pub members: Vec<String>,
    /// All recorded non-vault bytes, names, kinds and modes. Display paths in
    /// change hunks alone are not authority for what a graph edit actually did.
    pub source_files_hash: String,
    pub target: Option<(String, String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_files_hash: Option<String>,
    pub work: Vec<WorkPin>,
    pub report_hash: String,
    pub report: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criterion_review: Option<ReviewWorklist>,
}

fn default_open_status() -> String {
    "in_progress".into()
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OpenReview {
    pub intent: String,
    pub uid: String,
    pub path: String,
    pub subject: String,
    pub report_hash: String,
    pub linked_intents: Vec<String>,
    #[serde(default = "default_open_status")]
    pub status: String,
    #[serde(default)]
    pub reused: bool,
}

/// A retained v3 source-intent review discovered for a source intent and
/// optional governed change. Historical signed bytes are never rewritten.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetainedSourceReview {
    pub intent: String,
    pub uid: String,
    pub path: String,
    pub status: String,
    pub subject: String,
    pub report_hash: String,
    pub selection_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_value: Option<String>,
    pub view: String,
    pub linked_intents: Vec<String>,
    pub signature_verified: bool,
    pub currently_applicable: bool,
    /// `"exact_change"`, `"signed_view_snapshot"`, or `"exact_view"`.
    pub match_kind: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ApprovalResult {
    pub review: String,
    pub approval: String,
    pub approved_by: String,
    pub completed: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct ReopenResult {
    pub intent: String,
    pub kind: String,
    pub previous_status: String,
    pub status: String,
    pub path: String,
    pub attestation_fresh: bool,
    pub next_steps: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MaterializationLease {
    path: String,
    expected_old: Option<Vec<u8>>,
    expected_new: Vec<u8>,
}

fn materialize_approval(repo: &Repository, approval: &Value) -> Result<(), RepositoryError> {
    use std::io::Write;
    let leases: Vec<MaterializationLease> =
        serde_json::from_value(approval["materializations"].clone()).map_err(refused)?;
    for lease in leases {
        if lease.path.starts_with('/')
            || lease
                .path
                .split('/')
                .any(|p| p == ".." || p == "." || p.is_empty())
        {
            return Err(refused("invalid approval materialization path"));
        }
        let path = repo.vault_dir().join(&lease.path);
        if std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(refused("approval materialization refuses a symlink"));
        }
        let stored = repo
            .vault_retrieve(&lease.path)?
            .ok_or_else(|| refused("approved vault source missing"))?;
        if super::vault::render_entry_to_markdown(&stored).as_bytes() != lease.expected_new {
            return Err(refused(
                "approved vault source changed; retained approval cannot overwrite newer work",
            ));
        }
        let observed = match std::fs::read(&path) {
            Ok(bytes) => Some(bytes),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if observed.as_ref() == Some(&lease.expected_new) {
            continue;
        }
        if observed != lease.expected_old {
            return Err(refused(format!(
                "approval committed; newer disk edits at {} preserved; reconcile before syncing",
                lease.path
            )));
        }
        let parent = path
            .parent()
            .ok_or_else(|| refused("missing materialization parent"))?;
        std::fs::create_dir_all(parent)?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        if let Ok(metadata) = std::fs::metadata(&path) {
            staged.as_file().set_permissions(metadata.permissions())?;
        }
        staged.write_all(&lease.expected_new)?;
        staged.as_file().sync_all()?;
        staged
            .persist(&path)
            .map_err(|e| RepositoryError::Io(e.error))?;
    }
    Ok(())
}

impl ReviewSubject {
    pub fn hash(&self) -> Result<String, RepositoryError> {
        digest(self)
    }

    pub fn urn(&self) -> Result<String, RepositoryError> {
        Ok(format!("urn:atomic:review-subject:{}", self.hash()?))
    }

    /// Report-local numbers are display aliases; acceptance binds to the retained
    /// report and finding ID, never to an unqualified F-number across reports.
    pub fn priority_findings(&self) -> Vec<&Value> {
        self.report["graph"]["findings"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| matches!(f["finding"]["severity"].as_str(), Some("high" | "critical")))
            .filter(|f| f["comparison"]["status"] != "resolved")
            .collect()
    }

    /// No why/scope/constraint boilerplate: linked intents own their rationale.
    pub fn markdown(&self, uid: &str) -> Result<String, RepositoryError> {
        if self.schema == SOURCE_SCHEMA {
            return self.source_markdown(uid);
        }
        if self.criterion_review.is_some() {
            return self.card_markdown(uid);
        }
        let mut reviews = String::new();
        for work in &self.work {
            reviews.push_str(&format!("::ref{{to={} edge=reviews}}\n", work.intent));
        }
        let mut body = String::new();
        let mut item = |suffix: &str, text: &str| {
            body.push_str(&format!(":::acceptance-criterion{{#{uid}-ac-{suffix} status=unmet}}\n{text}\n:::\n\n:::task{{#{uid}-task-{suffix} status=open criteria={uid}-ac-{suffix}}}\n{text}\n:::\n\n"));
        };
        for pass in self.report["graph"]["passes"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let name = pass["pass"].as_str().unwrap_or("unknown");
            item(name, &format!("Assess the {name} pass in report {}. Machine coverage: {}. {} Record the inspection outcome and limitations as evidence; tool execution is not human approval.",
                self.report_hash, pass["status"].as_str().unwrap_or("unknown"), pass["detail"].as_str().unwrap_or("")));
        }
        for (i, criterion) in self.report["graph"]["criteria"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            item(&format!("criterion-{i}"), &format!("Assess {} for {} against the pinned evidence. Declared status: {}; review assessment: {}. Do not rewrite the linked criterion. {}",
                criterion["id"].as_str().unwrap_or("unknown"), criterion["intent"].as_str().unwrap_or("unknown"),
                criterion["declared_status"], criterion["review_assessment"], criterion["text"].as_str().unwrap_or("")));
        }
        item("limitations", &format!("Assess report diagnostics, warnings, pending work outside the selection, and risk coverage/limitations. Evidence remains unknown where checks were not performed. Report {}.", self.report_hash));
        for finding in self.priority_findings() {
            let number = finding["number"]
                .as_u64()
                .ok_or_else(|| refused("finding number missing"))?;
            item(&format!("finding-{number}"), &format!("Additional human acceptance is required for F{number} [{}] {}. Finding: {} in report {}. Approval must retain a finding-specific rationale; acceptance does not erase or downgrade the finding.",
                finding["finding"]["severity"].as_str().unwrap_or("unknown"), finding["finding"]["summary"].as_str().unwrap_or(""),
                finding["id"].as_str().unwrap_or(""), self.report_hash));
        }
        item("approval", "Obtain explicit identity-signed human approval of this exact review and its linked work using atomic review publish <intent:id> --approve.");
        Ok(REVIEW_TEMPLATE
            .replace("{{subject}}", &self.urn()?)
            .replace("{{report_hash}}", &self.report_hash)
            .replace("{{view}}", &self.scope.view)
            .replace("{{state}}", &self.scope.view_state)
            .replace("{{reviews}}", &reviews)
            .replace("{{checklist}}", &body))
    }
}

impl Repository {
    /// Whether this repository has opted into the review workflow (any retained
    /// approval, review subject, or review intent).
    pub(crate) fn has_published_review_workflow(&self) -> Result<bool, RepositoryError> {
        if self.vault_list(PREFIX, None)?.iter().any(|entry| {
            entry.path.ends_with("/subject.md") || entry.path.ends_with("/approval.md")
        }) {
            return Ok(true);
        }
        Ok(self
            .vault_manifest()?
            .intents
            .values()
            .any(|summary| summary.kind == "review"))
    }

    /// Check whether a verified signed review approval covers `intent_key`.
    /// For a `review` intent, matches `approval["review"] == node.id`.
    /// For a source intent, matches `approval["completed"][intent_key]` against
    /// `source_hash` (or any entry if `source_hash` is `None`).
    pub fn has_signed_review_approval(
        &self,
        intent_key: &str,
        node: &CanonicalNode,
        source_hash: Option<&str>,
    ) -> Result<bool, RepositoryError> {
        for approval in self.review_workflow_approvals()? {
            if node.kind == "review" {
                if approval["review"] == node.id {
                    return Ok(true);
                }
            } else if let Some(completed) = approval["completed"].as_object() {
                match (
                    completed.get(intent_key).and_then(Value::as_str),
                    source_hash,
                ) {
                    (Some(recorded), Some(expected)) if recorded == expected => return Ok(true),
                    (Some(_), None) => return Ok(true),
                    _ => {}
                }
            }
        }
        Ok(false)
    }

    /// Refuse unsigned transitions into `done` for any `kind == "review"` intent
    /// or for source intents once a review workflow is active in the repository.
    pub(crate) fn guard_unsigned_done_transition(
        &self,
        intent_key: &str,
        kind: &str,
    ) -> Result<(), RepositoryError> {
        if kind == "review" {
            return Err(refused(format!(
                "review intent '{intent_key}' cannot be marked done directly; \
                 approve it with: atomic review publish {intent_key} --approve \
                 (or abandon it with --status icebox)"
            )));
        }
        if self.has_published_review_workflow()? {
            return Err(refused(format!(
                "intent '{intent_key}' cannot be marked done directly while a review workflow is active; \
                 keep it in needs-review and complete it via: atomic review publish --source {intent_key} \
                 followed by atomic review publish <REVIEW> --approve"
            )));
        }
        Ok(())
    }

    /// Refuse a `done` status that reaches the vault from the working copy
    /// unless a verified signed review approval covers exactly this content.
    /// Shared by every write path that can carry a `done` it did not set
    /// itself: vault sync, and an intent update that names no status.
    pub(crate) fn guard_done_without_signed_review(
        &self,
        intent_key: &str,
        kind: &str,
        frontmatter: &serde_json::Map<String, serde_json::Value>,
        body: &str,
    ) -> Result<(), RepositoryError> {
        if let Ok(node) = atomic_canonical::lift::lift_intent(frontmatter, body) {
            let inputs = crate::intent_bridge::LiftInputs {
                frontmatter: frontmatter.clone(),
                body: body.to_owned(),
            };
            let source_hash = crate::intent_bridge::source_content_hash(&inputs);
            if self.has_signed_review_approval(intent_key, &node, Some(&source_hash))? {
                return Ok(());
            }
        }
        self.guard_unsigned_done_transition(intent_key, kind)
    }

    /// Recover a review or source intent that was marked `done` without a
    /// verified signed review approval (for example via manual frontmatter edit
    /// or a legacy `intent update --status done`). Never reopens an intent that
    /// carries a verified signed approval.
    pub fn reopen_unsigned_done_intent(&self, id: &str) -> Result<ReopenResult, RepositoryError> {
        use atomic_core::pristine::{MutTxnT, VaultMutTxnT, VaultTxnT};

        let _boundary = self.review_evidence_lock()?;
        let key = self.resolve_intent_key(id)?;
        let intent_file = self
            .vault_intent_path(&key)?
            .ok_or_else(|| refused("intent path missing"))?;
        let disk_path = self.vault_dir().join(&intent_file);
        if std::fs::symlink_metadata(&disk_path).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(refused("reopen refuses a symlinked intent"));
        }
        let (body, frontmatter_json) = if disk_path.exists() {
            let file_content = std::fs::read_to_string(&disk_path)?;
            let (fm_json, body) =
                super::vault::parse_vault_frontmatter_at(Some(&intent_file), &file_content);
            (body, fm_json)
        } else {
            let entry = self.vault_intent_show(&key)?;
            (
                String::from_utf8_lossy(&entry.content_bytes).into_owned(),
                entry.frontmatter_json,
            )
        };
        let mut fm: serde_json::Map<String, Value> =
            serde_json::from_str(&frontmatter_json).map_err(refused)?;
        let current_inputs = bridge::LiftInputs {
            frontmatter: fm.clone(),
            body: body.clone(),
        };
        let node = bridge::lift(&current_inputs)?;
        if node.status != "done" {
            return Err(refused(format!(
                "intent '{key}' has status '{}', not done; no reopen needed",
                node.status
            )));
        }
        let current_hash = bridge::source_content_hash(&current_inputs);
        if self.has_signed_review_approval(&key, &node, Some(&current_hash))? {
            return Err(refused(format!(
                "intent '{key}' already has a verified signed review approval and cannot be reopened"
            )));
        }

        let target_status = if node.kind == "review" {
            fm.remove("approvedBy");
            "in_progress"
        } else {
            "needs-review"
        };
        fm.insert("status".to_string(), Value::String(target_status.into()));
        fm.remove("doneSubstanceHash");
        fm.remove("doneLapsedReason");
        let new_fm = serde_json::to_string(&fm).map_err(refused)?;

        self.vault_store(
            &intent_file,
            VaultEntryType::Intent,
            body.as_bytes().to_vec(),
            new_fm,
        )?;
        {
            let mut txn = self
                .pristine
                .write_txn()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            let mut manifest = txn
                .get_vault_manifest()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            if let Some(summary) = manifest.intents.get_mut(&key) {
                summary.status = target_status.to_string();
                summary.done_substance_hash = None;
                summary.done_lapsed_reason = None;
                summary.kind = node.kind.clone();
            }
            txn.put_vault_manifest(&manifest)
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
            txn.commit()
                .map_err(|e| RepositoryError::Database(e.to_string()))?;
        }
        self.vault_materialize(&intent_file)?;
        self.vault_reindex_kg()?;

        let updated_inputs = bridge::read_intent(self, &key)?;
        let attestation_fresh = matches!(
            bridge::load_attestation(self, &key, &updated_inputs)?,
            bridge::Attestation::Fresh(_)
        );

        let mut next_steps = Vec::new();
        if node.kind == "review" {
            match self.review_intent_subject(&key) {
                Ok(subject) => {
                    let mut all_ready = true;
                    for work in &subject.work {
                        let work_inputs = bridge::read_intent(self, &work.key)?;
                        let work_node = bridge::lift(&work_inputs)?;
                        let work_hash = bridge::source_content_hash(&work_inputs);
                        if work_node.status == "done"
                            && !self.has_signed_review_approval(
                                &work.key,
                                &work_node,
                                Some(&work_hash),
                            )?
                        {
                            all_ready = false;
                            next_steps.push(format!("atomic review publish --reopen {}", work.key));
                        } else if work_hash != work.source_hash {
                            all_ready = false;
                            next_steps.push(format!(
                                "atomic intent update {} --status icebox --reason \"Superseded after reopening {}\"",
                                key, work.key
                            ));
                            if !matches!(
                                bridge::load_attestation(self, &work.key, &work_inputs)?,
                                bridge::Attestation::Fresh(_)
                            ) {
                                next_steps.push(format!("atomic intent attest {}", work.key));
                            }
                            next_steps.push(format!("atomic review publish --source {}", work.key));
                        } else if !matches!(
                            bridge::load_attestation(self, &work.key, &work_inputs)?,
                            bridge::Attestation::Fresh(_)
                        ) {
                            all_ready = false;
                            next_steps.push(format!("atomic intent attest {}", work.key));
                        }
                    }
                    if all_ready {
                        next_steps.push(format!("atomic review publish {} --approve", key));
                    }
                }
                Err(_) => {
                    next_steps.push(format!("atomic review publish {} --approve", key));
                }
            }
        } else {
            if !attestation_fresh {
                next_steps.push(format!("atomic intent attest {}", key));
            }
            let updated_hash = bridge::source_content_hash(&updated_inputs);
            let mut found_review = false;
            for (rev_key, summary) in self.vault_manifest()?.intents {
                if summary.kind != "review" || summary.status == "icebox" {
                    continue;
                }
                let Ok(rev_inputs) = bridge::read_intent(self, &rev_key) else {
                    continue;
                };
                let Ok(rev_node) = bridge::lift(&rev_inputs) else {
                    continue;
                };
                if !rev_node
                    .depends_on
                    .iter()
                    .any(|r| r.edge == "reviews" && r.to == node.id)
                {
                    continue;
                }
                if rev_node.status == "done" {
                    if !self.has_signed_review_approval(&rev_key, &rev_node, None)? {
                        found_review = true;
                        next_steps.push(format!("atomic review publish --reopen {}", rev_key));
                    }
                } else if rev_node.status == "in_progress" {
                    found_review = true;
                    let subject_matches = self.review_intent_subject(&rev_key).is_ok_and(|sub| {
                        sub.work
                            .iter()
                            .any(|w| w.key == key && w.source_hash == updated_hash)
                    });
                    if subject_matches && attestation_fresh {
                        next_steps.push(format!("atomic review publish {} --approve", rev_key));
                    } else {
                        next_steps.push(format!(
                            "atomic intent update {} --status icebox --reason \"Superseded after reopening {}\"",
                            rev_key, key
                        ));
                        next_steps.push(format!("atomic review publish --source {}", key));
                    }
                }
            }
            if !found_review {
                next_steps.push(format!("atomic review publish --source {}", key));
            }
        }

        Ok(ReopenResult {
            intent: key,
            kind: node.kind,
            previous_status: node.status,
            status: target_status.to_string(),
            path: intent_file,
            attestation_fresh,
            next_steps,
        })
    }

    /// Retained approvals authenticate declarations, not reviewer independence.
    pub fn review_workflow_approvals(&self) -> Result<Vec<Value>, RepositoryError> {
        let mut approvals = Vec::new();
        for meta in self.vault_list(&format!("{PREFIX}approvals/"), None)? {
            if approvals.len() >= 4096 {
                return Err(refused("approval inventory exceeds 4096 documents"));
            }
            let entry = self
                .vault_retrieve(&meta.path)?
                .ok_or_else(|| refused("approval missing"))?;
            let value = verified_approval(&entry.content_bytes)?;
            if value["project"] != self.project_id()?.to_urn() {
                return Err(refused("foreign review approval project"));
            }
            if meta.path != format!("{PREFIX}approvals/{}/approval.md", digest(&value)?) {
                return Err(refused("approval address mismatch"));
            }
            approvals.push(value);
        }
        Ok(approvals)
    }

    /// Read-only coverage from retained signed judgments, not new view judgments.
    /// Content drift conservatively removes coverage; intent completion alone is
    /// never evidence of approval. Historical signatures are not rewritten.
    pub fn review_coverage(
        &self,
        view: &str,
        intents: &[String],
    ) -> Result<BTreeMap<String, Vec<String>>, RepositoryError> {
        let mut coverage: BTreeMap<_, Vec<String>> =
            intents.iter().map(|id| (id.clone(), Vec::new())).collect();
        let policy = super::ConversionPolicy::new(atomic_core::operation::GitHashAlgorithm::Sha1);
        let tree = self.project_tree(view, &policy).map_err(refused)?;
        let content = application_content_hash(&tree)?;
        for approval in self.review_workflow_approvals()? {
            let subject = self.retained_review_subject(
                approval["subject"]
                    .as_str()
                    .ok_or_else(|| refused("approval subject missing"))?,
            )?;
            subject.validate_card_approval(&approval)?;
            if approval["reportHash"] != subject.report_hash
                || subject.scope.project != self.project_id()?.to_urn()
            {
                return Err(refused(
                    "approval report/project binding differs from retained evidence",
                ));
            }
            let current_content = if subject.source_files_hash == content {
                true
            } else if approval["content_acceptance"].is_null() {
                false
            } else {
                serde_json::from_value::<super::native_review::ContentAcceptance>(
                    approval["content_acceptance"].clone(),
                )
                .map_err(refused)?
                .matches_source(&subject.source_files_hash, &tree)?
            };
            if !current_content || approval["coverageComplete"] == false {
                continue;
            }
            let completed: BTreeMap<String, String> =
                serde_json::from_value(approval["completed"].clone()).map_err(refused)?;
            for work in &subject.work {
                let Some(reviews) = coverage.get_mut(&work.intent) else {
                    continue;
                };
                let inputs = bridge::read_intent(self, &work.key)?;
                if inputs.frontmatter["status"] == "done"
                    && completed.get(&work.key) == Some(&bridge::source_content_hash(&inputs))
                {
                    reviews.push(digest(&approval)?);
                }
            }
        }
        for reviews in coverage.values_mut() {
            reviews.sort();
            reviews.dedup();
        }
        Ok(coverage)
    }

    /// Validate that `change_input` resolves to a recorded change with
    /// unambiguous recorded governance (`plan_id`) for `source`. Never infers
    /// ownership from edited file paths. Returns the canonical 52-char Base32 hash.
    pub fn verify_change_governs_source(
        &self,
        source: &str,
        change_input: &str,
    ) -> Result<String, RepositoryError> {
        let source_key = self.resolve_intent_key(source)?;
        let inputs = bridge::read_intent(self, &source_key)?;
        let source_node = bridge::lift(&inputs)?;
        let aliases = intent_aliases(
            &source_key,
            &source_node,
            inputs.frontmatter.get("uid").and_then(Value::as_str),
        );
        let upper = change_input.to_ascii_uppercase();
        if !(4..=52).contains(&upper.len())
            || !upper
                .bytes()
                .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))
            || (upper.len() == 52 && Hash::from_base32(upper.as_bytes()).is_none())
        {
            return Err(refused(
                "--change requires a 4–52 character Base32 hash, not a sequence or view selector",
            ));
        }
        let hash = self
            .find_change_by_prefix(&upper)?
            .ok_or_else(|| refused(format!("change not found: {change_input}")))?;
        let change = self.load_change(&hash)?;
        let graphs = self.find_provenance_for_change(&hash)?;
        let context = self.change_intent_context(&hash, &change, &graphs);
        if context.status != "recorded"
            || context.plans.is_empty()
            || !context
                .plans
                .iter()
                .all(|plan| plan_matches_aliases(self, plan, &aliases))
        {
            return Err(refused(
                "selected change must have unambiguous recorded governance for the named source; \
                 omit change to inspect its recorded view without claiming change authorship",
            ));
        }
        Ok(hash.to_base32())
    }

    /// Return the single unambiguous recorded governing change for `source` on
    /// `view`, or `None` when zero, multiple, or ambiguous governing changes exist.
    /// Never infers ownership from edited file paths.
    pub fn unambiguous_governed_change_for_source(
        &self,
        source: &str,
        view: &str,
    ) -> Result<Option<String>, RepositoryError> {
        let source_key = self.resolve_intent_key(source)?;
        let inputs = bridge::read_intent(self, &source_key)?;
        let source_node = bridge::lift(&inputs)?;
        let aliases = intent_aliases(
            &source_key,
            &source_node,
            inputs.frontmatter.get("uid").and_then(Value::as_str),
        );
        let mut matched = Vec::new();
        for entry in self.effective_history(Some(view))? {
            let change = self.load_change(&entry.hash)?;
            if change.kind().is_snapshot() {
                continue;
            }
            let graphs = self.find_provenance_for_change(&entry.hash)?;
            let context = self.change_intent_context(&entry.hash, &change, &graphs);
            if !context
                .plans
                .iter()
                .any(|plan| plan_matches_aliases(self, plan, &aliases))
            {
                continue;
            }
            if context.status != "recorded"
                || !context
                    .plans
                    .iter()
                    .all(|plan| plan_matches_aliases(self, plan, &aliases))
            {
                return Ok(None);
            }
            matched.push(entry.hash.to_base32());
            if matched.len() > 1 {
                return Ok(None);
            }
        }
        Ok(matched.into_iter().next())
    }

    /// Find retained v3 reviews matching `source` and optional governed `change`.
    ///
    /// When `change` is supplied, validates unambiguous recorded governance for
    /// `source` and matches both exact change-pinned reviews and verified signed
    /// view-snapshot reviews whose retained `members` include that change.
    /// Unsigned `done` reviews are never returned as completed reviews.
    pub fn find_source_reviews(
        &self,
        source: &str,
        change: Option<&str>,
    ) -> Result<Vec<RetainedSourceReview>, RepositoryError> {
        let source_key = self.resolve_intent_key(source)?;
        let source_inputs = bridge::read_intent(self, &source_key)?;
        let source_node = bridge::lift(&source_inputs)?;
        if source_node.kind == "review" {
            return Err(refused(format!(
                "{} is a review intent, not a source intent",
                source_node.human_key
            )));
        }
        let target_change = change
            .map(|raw| self.verify_change_governs_source(&source_key, raw))
            .transpose()?;
        let approvals = self.review_workflow_approvals()?;
        let mut coverage_by_view: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut found = Vec::new();
        for (rev_key, summary) in self.vault_manifest()?.intents {
            if summary.kind != "review"
                || !matches!(
                    summary.status.as_str(),
                    "in_progress" | "needs-review" | "done"
                )
            {
                continue;
            }
            let Ok(rev_inputs) = bridge::read_intent(self, &rev_key) else {
                continue;
            };
            let Ok(rev_node) = bridge::lift(&rev_inputs) else {
                continue;
            };
            if !rev_node
                .depends_on
                .iter()
                .any(|r| r.edge == "reviews" && r.to == source_node.id)
            {
                continue;
            }
            let Ok(subject) = self.review_intent_subject(&rev_key) else {
                continue;
            };
            if subject.schema != SOURCE_SCHEMA
                || subject.work.len() != 1
                || subject.work[0].intent != source_node.id
            {
                continue;
            }
            let subject_urn = subject.urn()?;
            let mut matching_approvals = BTreeSet::new();
            for approval in &approvals {
                if approval["review"] == rev_node.id
                    && approval["subject"] == subject_urn
                    && approval["reportHash"] == subject.report_hash
                    && approval["coverageComplete"] != false
                    && subject.validate_card_approval(approval).is_ok()
                {
                    matching_approvals.insert(digest(approval)?);
                }
            }
            let signature_verified = !matching_approvals.is_empty();
            // Never surface an unsigned `done` review as a completed review.
            if rev_node.status == "done" && !signature_verified {
                continue;
            }
            let selection_kind = subject.report["selection"]["kind"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let selection_value = subject.report["selection"]["value"]
                .as_str()
                .map(str::to_string);
            let match_kind = if let Some(change_hash) = target_change.as_deref() {
                if selection_kind == "change"
                    && selection_value.as_deref() == Some(change_hash)
                    && subject.scope.selected_roots.len() == 1
                    && subject.scope.selected_roots[0] == change_hash
                {
                    "exact_change"
                } else if selection_kind == "view"
                    && rev_node.status == "done"
                    && signature_verified
                    && subject.members.iter().any(|member| member == change_hash)
                {
                    "signed_view_snapshot"
                } else {
                    continue;
                }
            } else if selection_kind == "change" {
                "exact_change"
            } else if selection_kind == "view" && rev_node.status == "done" && signature_verified {
                "signed_view_snapshot"
            } else {
                "exact_view"
            };
            let currently_applicable = if rev_node.status == "done" && signature_verified {
                let applicable = match coverage_by_view.get(&subject.scope.view) {
                    Some(set) => set,
                    None => {
                        let map = self.review_coverage(
                            &subject.scope.view,
                            std::slice::from_ref(&source_node.id),
                        )?;
                        let set: BTreeSet<String> = map
                            .get(&source_node.id)
                            .into_iter()
                            .flatten()
                            .cloned()
                            .collect();
                        coverage_by_view.insert(subject.scope.view.clone(), set);
                        &coverage_by_view[&subject.scope.view]
                    }
                };
                matching_approvals
                    .iter()
                    .any(|hash| applicable.contains(hash))
            } else {
                false
            };
            found.push(RetainedSourceReview {
                intent: rev_key,
                uid: summary.uid,
                path: summary.vault_path,
                status: rev_node.status,
                subject: subject_urn,
                report_hash: subject.report_hash,
                selection_kind,
                selection_value,
                view: subject.scope.view,
                linked_intents: subject.work.iter().map(|w| w.key.clone()).collect(),
                signature_verified,
                currently_applicable,
                match_kind: match_kind.to_string(),
            });
        }
        found.sort_by(|a, b| {
            retained_review_rank(a)
                .cmp(&retained_review_rank(b))
                .then_with(|| a.intent.cmp(&b.intent))
        });
        Ok(found)
    }

    fn signed_done_needs_fresh_review(
        &self,
        key: &str,
        node: &CanonicalNode,
        inputs: &bridge::LiftInputs,
        view: &str,
    ) -> Result<bool, RepositoryError> {
        if node.status != "done" || node.kind == "review" {
            return Ok(false);
        }
        let current_hash = bridge::source_content_hash(inputs);
        if !self.has_signed_review_approval(key, node, Some(&current_hash))? {
            return Ok(false);
        }
        let coverage = self.review_coverage(view, std::slice::from_ref(&node.id))?;
        Ok(coverage.get(&node.id).is_none_or(Vec::is_empty))
    }

    /// Freeze a report produced by the same review command, without signing or
    /// completing work. Caller holds `lock_review_publication` across generation.
    pub fn prepare_review_subject(&self, report: Value) -> Result<ReviewSubject, RepositoryError> {
        self.prepare_review_subject_for(report, None, false)
    }

    /// Bind recorded evidence to the explicitly selected source intent. Snapshot
    /// evidence supports human-authored work without inventing agent governance.
    pub fn prepare_source_review_subject(
        &self,
        source: &str,
        report: Value,
    ) -> Result<ReviewSubject, RepositoryError> {
        self.prepare_review_subject_for(report, Some(source), false)
    }

    /// Prepare a fresh review subject for a signed-done source whose recorded
    /// content drifted after its prior approval, making old coverage inapplicable.
    /// Refuses unsigned-done sources and sources whose existing signed coverage
    /// still applies to current recorded content.
    pub fn prepare_fresh_source_review_subject(
        &self,
        source: &str,
        report: Value,
    ) -> Result<ReviewSubject, RepositoryError> {
        self.prepare_review_subject_for(report, Some(source), true)
    }

    fn prepare_review_subject_for(
        &self,
        report: Value,
        source: Option<&str>,
        fresh: bool,
    ) -> Result<ReviewSubject, RepositoryError> {
        if source.is_none()
            && (matches!(
                report["selection"]["kind"].as_str(),
                Some("view" | "view_comparison")
            ) || !report["view_snapshot"].is_null()
                || report["view_comparison"]["files"].is_array())
        {
            return Err(refused("view review validates intent state and review coverage; select one source intent to open review work"));
        }
        let scope: ReviewScope =
            serde_json::from_value(report["graph"]["scope"].clone()).map_err(refused)?;
        if scope.project != self.project_id()?.to_urn() {
            return Err(refused("foreign report project"));
        }
        let members: Vec<_> = self
            .effective_history(Some(&scope.view))?
            .iter()
            .map(|e| e.hash.to_base32())
            .collect();
        if digest(&members)? != scope.source_membership_hash {
            return Err(refused("report source membership is stale"));
        }
        if self.get_view_info(&scope.view)?.state.to_base32() != scope.view_state {
            return Err(refused("report scope is stale"));
        }
        let mut ids = BTreeSet::new();
        if let Some(source) = source {
            ids.insert(bridge::lift(&bridge::read_intent(self, source)?)?.id);
        } else {
            for criterion in report["graph"]["criteria"].as_array().into_iter().flatten() {
                if let Some(id) = criterion["intent"].as_str() {
                    ids.insert(id.to_string());
                }
            }
        }
        let mut work = Vec::new();
        let mut criterion_evidence = Vec::new();
        for id in ids {
            let key =
                self.resolve_intent_key(id.strip_prefix("urn:atomic:intent:").unwrap_or(&id))?;
            let entry = self.vault_intent_show(&key)?;
            let inputs = bridge::inputs_from_entry(&entry)?;
            let node = bridge::lift(&inputs)?;
            let mut allow_fresh_signed_done = false;
            if source.is_some() {
                if node.kind == "review" {
                    if node.status == "done"
                        && !self.has_signed_review_approval(&key, &node, None)?
                    {
                        return Err(refused(format!(
                            "{} is a review intent marked done without a signed approval; \
                             recover with: atomic review publish --reopen {}",
                            node.human_key, key
                        )));
                    }
                    return Err(refused(format!(
                        "{} is a review intent, not a source intent; approve it with: \
                         atomic review publish {} --approve",
                        node.human_key, key
                    )));
                }
                if node.status == "done" {
                    let current_hash = bridge::source_content_hash(&inputs);
                    if !self.has_signed_review_approval(&key, &node, Some(&current_hash))? {
                        return Err(refused(format!(
                            "{} is marked done without a signed review approval; \
                             recover with: atomic review publish --reopen {}",
                            node.human_key, key
                        )));
                    }
                    if fresh {
                        let coverage =
                            self.review_coverage(&scope.view, std::slice::from_ref(&node.id))?;
                        if !coverage.get(&node.id).is_none_or(Vec::is_empty) {
                            return Err(refused(format!(
                                "{} already has applicable signed review coverage for the current \
                                 recorded content; inspect its retained review instead of opening a fresh review",
                                node.human_key
                            )));
                        }
                        allow_fresh_signed_done = true;
                    } else {
                        return Err(refused(format!(
                            "{} is already done with a signed review approval",
                            node.human_key
                        )));
                    }
                }
            }
            if node.kind == "review"
                || node.status == "icebox"
                || (node.status == "done" && !allow_fresh_signed_done)
            {
                continue;
            }
            if node.status != "needs-review" && !allow_fresh_signed_done {
                return Err(refused(format!(
                    "{} is {}, not needs-review",
                    node.human_key, node.status
                )));
            }
            for criterion in report["graph"]["criteria"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|c| c["intent"] == id)
            {
                let criterion_id = criterion["id"]
                    .as_str()
                    .ok_or_else(|| refused("criterion identity missing"))?;
                let current = node
                    .has_acceptance_criterion
                    .iter()
                    .find(|ac| ac.id == criterion_id)
                    .ok_or_else(|| {
                        refused("reviewed criterion is not present in the linked intent")
                    })?;
                if criterion["text"] != current.text {
                    return Err(refused(format!(
                        "{} criteria changed from the recorded review evidence",
                        node.human_key
                    )));
                }
            }
            let mut ready = node.clone();
            ready.status = "done".into();
            validate_unsigned(&ready)?;
            criterion_evidence.extend(criterion_sources(&node, &scope.view_state));
            work.push(WorkPin {
                key: key.clone(),
                intent: node.id,
                source_hash: bridge::source_content_hash(&inputs),
                path: self
                    .vault_intent_path(&key)?
                    .ok_or_else(|| refused("linked intent has no vault path"))?,
            });
        }
        if work.is_empty() {
            return Err(refused("report has no linked needs-review work intents; do not infer ownership from shared file paths"));
        }
        if work.len() != 1 {
            return Err(refused("review work requires exactly one source intent; review each source intent against its original acceptance criteria"));
        }
        work.sort_by(|a, b| a.intent.cmp(&b.intent));
        let target = report["view_comparison"]["to"]["view"]
            .as_str()
            .map(|name| {
                let state = self.get_view_info(name)?.state.to_base32();
                let members: Vec<_> = self
                    .effective_history(Some(name))?
                    .iter()
                    .map(|e| e.hash.to_base32())
                    .collect();
                let membership = digest(&members)?;
                if report["view_comparison"]["to"]["state"] != state
                    || report["view_comparison"]["to"]["membership_hash"] != membership
                {
                    return Err(refused("report target context is stale"));
                }
                Ok::<_, RepositoryError>((name.to_string(), state, membership))
            })
            .transpose()?;
        let source_files_hash = self.review_source_files_hash(&scope.view)?;
        let target_files_hash = target
            .as_ref()
            .map(|(view, _, _)| self.review_source_files_hash(view))
            .transpose()?;
        let criterion_review = Some(ReviewWorklist::for_intent(&report, criterion_evidence));
        Ok(ReviewSubject {
            schema: SOURCE_SCHEMA.into(),
            scope,
            members,
            source_files_hash,
            target,
            target_files_hash,
            work,
            report_hash: digest(&report)?,
            report,
            criterion_review,
        })
    }

    /// Publish the evidence as a normal in-progress review work item, or return
    /// an already-retained signed review for the exact pinned subject without
    /// mutating signed history. No approval identity is inferred and no candidate
    /// work is marked complete.
    pub fn open_review_intent(
        &self,
        subject: &ReviewSubject,
    ) -> Result<OpenReview, RepositoryError> {
        let _boundary = self.review_evidence_lock()?;
        if subject.schema != SOURCE_SCHEMA || subject.work.len() != 1 {
            return Err(refused("historical review subjects are retained for verification, not new review generation; select one source intent"));
        }
        if subject.scope.project != self.project_id()?.to_urn() {
            return Err(refused("foreign review project"));
        }
        let hash = subject.hash()?;
        let subject_urn = subject.urn()?;
        // Inspecting/opening an already-retained verified signed review returns it
        // verbatim without rewriting historical signed artifacts or failing with
        // "already done".
        for (key, summary) in self.vault_manifest()?.intents {
            if summary.kind != "review" || summary.status != "done" {
                continue;
            }
            let Ok(inputs) = bridge::read_intent(self, &key) else {
                continue;
            };
            let Ok(existing) = bridge::lift(&inputs) else {
                continue;
            };
            if existing
                .depends_on
                .iter()
                .any(|r| r.edge == "reviewSubject" && r.to == subject_urn)
                && self.has_signed_review_approval(&key, &existing, None)?
            {
                let retained = self.retained_review_subject(&subject_urn)?;
                if serde_json::to_value(&retained).map_err(refused)?
                    == serde_json::to_value(subject).map_err(refused)?
                {
                    return Ok(OpenReview {
                        intent: key,
                        uid: summary.uid,
                        path: summary.vault_path,
                        subject: subject_urn,
                        report_hash: subject.report_hash.clone(),
                        linked_intents: subject.work.iter().map(|w| w.key.clone()).collect(),
                        status: "done".into(),
                        reused: true,
                    });
                }
            }
        }
        self.check_review_subject(subject)?;
        if subject
            .criterion_review
            .as_ref()
            .is_some_and(|plan| plan.cards.is_empty())
        {
            return Err(refused("no constructible evidence-linked cards to review; inspect the separate coverage diagnostics"));
        }
        let source_inputs = bridge::read_intent(self, &subject.work[0].key)?;
        let source_node = bridge::lift(&source_inputs)?;
        let allow_fresh = self.signed_done_needs_fresh_review(
            &subject.work[0].key,
            &source_node,
            &source_inputs,
            &subject.scope.view,
        )?;
        if subject.criterion_review.is_some()
            && serde_json::to_value(self.prepare_review_subject_for(
                subject.report.clone(),
                Some(&subject.work[0].key),
                allow_fresh,
            )?)
            .map_err(refused)?
                != serde_json::to_value(subject).map_err(refused)?
        {
            return Err(refused(
                "review subject differs from its report and current linked work",
            ));
        }
        if subject.criterion_review.is_none() {
            self.retained_review_subject(&subject_urn)?;
        }
        // Repeated publication of the exact snapshot resumes the same open work.
        for (key, summary) in self.vault_manifest()?.intents {
            if summary.kind != "review" || summary.status != "in_progress" {
                continue;
            }
            let inputs = bridge::read_intent(self, &key)?;
            let existing = bridge::lift(&inputs)?;
            if existing
                .depends_on
                .iter()
                .any(|r| r.edge == "reviewSubject" && r.to == subject_urn)
            {
                return Ok(OpenReview {
                    intent: key,
                    uid: summary.uid,
                    path: summary.vault_path,
                    subject: subject_urn,
                    report_hash: subject.report_hash.clone(),
                    linked_intents: subject.work.iter().map(|w| w.key.clone()).collect(),
                    status: "in_progress".into(),
                    reused: true,
                });
            }
            if existing.depends_on.iter().any(|reference| {
                reference.edge == "reviews" && reference.to == subject.work[0].intent
            }) {
                return Err(refused(format!("source intent already has open review {key}; resolve or icebox that stale review before generating another")));
            }
        }
        let path = format!("{PREFIX}{hash}/subject.md");
        let bytes = serde_json::to_vec(subject).map_err(refused)?;
        self.vault_store(&path, VaultEntryType::ToolResult, bytes, "{}".into())?;
        let created = self.vault_intent_create(super::IntentCreateOptions {
            title: format!(
                "Review {} against its original acceptance criteria",
                subject.work[0].key
            ),
            priority: None,
            assignee: None,
            labels: vec![],
            session_id: None,
            turn_id: None,
            kind: Some("review".into()),
        })?;
        self.vault_intent_update(
            &created.id,
            super::IntentUpdateOptions {
                content: Some(subject.markdown(&created.uid)?),
                status: Some("in_progress".into()),
                force: true,
                ..Default::default()
            },
        )?;
        Ok(OpenReview {
            intent: created.id,
            uid: created.uid,
            path: created.intent_file,
            subject: subject_urn,
            report_hash: subject.report_hash.clone(),
            linked_intents: subject.work.iter().map(|w| w.key.clone()).collect(),
            status: "in_progress".into(),
            reused: false,
        })
    }

    pub fn review_intent_subject(&self, id: &str) -> Result<ReviewSubject, RepositoryError> {
        let inputs = bridge::read_intent(self, id)?;
        let node = bridge::lift(&inputs)?;
        if node.kind != "review" {
            return Err(refused(
                "approval requires a review intent, not a feature or bug",
            ));
        }
        let refs: Vec<_> = node
            .depends_on
            .iter()
            .filter(|r| r.edge == "reviewSubject")
            .collect();
        if refs.len() != 1 {
            return Err(refused("review needs exactly one pinned review-subject"));
        }
        self.retained_review_subject(&refs[0].to)
    }

    pub(super) fn retained_review_subject(
        &self,
        reference: &str,
    ) -> Result<ReviewSubject, RepositoryError> {
        let hash = reference
            .strip_prefix("urn:atomic:review-subject:")
            .ok_or_else(|| refused("invalid subject identity"))?;
        let parsed =
            Hash::from_base32(hash.as_bytes()).ok_or_else(|| refused("invalid subject hash"))?;
        if parsed.to_base32() != hash {
            return Err(refused("noncanonical subject hash"));
        }
        let entry = self
            .vault_retrieve(&format!("{PREFIX}{hash}/subject.md"))?
            .ok_or_else(|| refused("retained review report missing"))?;
        let subject: ReviewSubject =
            serde_json::from_slice(&entry.content_bytes).map_err(refused)?;
        if subject.hash()? != hash
            || subject.report_hash != digest(&subject.report)?
            || !matches!(
                (subject.schema.as_str(), subject.criterion_review.is_some()),
                (SCHEMA, false) | (CRITERION_SCHEMA | SOURCE_SCHEMA, true)
            )
        {
            return Err(refused("retained review evidence hash/schema mismatch"));
        }
        Ok(subject)
    }

    fn check_review_subject(&self, subject: &ReviewSubject) -> Result<(), RepositoryError> {
        if subject.scope.project != self.project_id()?.to_urn() {
            return Err(refused("foreign review project"));
        }
        if self.review_source_files_hash(&subject.scope.view)? != subject.source_files_hash {
            return Err(refused(
                "recorded source bytes, names or attributes changed; a new review is required",
            ));
        }
        for work in &subject.work {
            let inputs = bridge::read_intent(self, &work.key)?;
            let source_node = bridge::lift(&inputs)?;
            if source_node.status == "done" {
                let current_hash = bridge::source_content_hash(&inputs);
                if !self.has_signed_review_approval(&work.key, &source_node, Some(&current_hash))? {
                    return Err(refused(format!(
                        "linked source intent '{}' is marked done without a signed approval; \
                         recover with: atomic review publish --reopen {}",
                        work.key, work.key
                    )));
                }
                if !self.signed_done_needs_fresh_review(
                    &work.key,
                    &source_node,
                    &inputs,
                    &subject.scope.view,
                )? {
                    return Err(refused(format!(
                        "linked source intent '{}' is already done with a signed approval",
                        work.key
                    )));
                }
            }
        }
        let mut source_context = BTreeSet::new();
        if subject.schema == SOURCE_SCHEMA {
            for work in &subject.work {
                source_context.insert(work.intent.clone());
                let source = bridge::lift(&bridge::read_intent(self, &work.key)?)?;
                source_context.extend(source.depends_on.into_iter().map(|reference| reference.to));
            }
        }
        for (id, hash) in &subject.scope.intent_sources {
            // Unreferenced intents in a supporting snapshot remain pinned historical
            // context. Their approval/status transitions are not this source's
            // judgments and must not force redundant source reviews.
            if subject.schema == SOURCE_SCHEMA && !source_context.contains(id) {
                continue;
            }
            let inputs =
                bridge::read_intent(self, id.strip_prefix("urn:atomic:intent:").unwrap_or(id))?;
            if bridge::source_content_hash(&inputs) != *hash {
                return Err(refused(format!("review intent context changed: {id}")));
            }
        }
        if let Some((target, state, membership)) = &subject.target {
            if let Some(expected) = &subject.target_files_hash {
                if self.review_source_files_hash(target)? != *expected {
                    return Err(refused(
                        "target content changed; review the updated content before approving",
                    ));
                }
            } else {
                let members: Vec<_> = self
                    .effective_history(Some(target))?
                    .iter()
                    .map(|e| e.hash.to_base32())
                    .collect();
                if self.get_view_info(target)?.state.to_base32() != *state
                    || digest(&members)? != *membership
                {
                    return Err(refused("target view moved; a new review is required"));
                }
            }
        }
        let mut sources = Vec::new();
        for work in &subject.work {
            let inputs = bridge::read_intent(self, &work.key)?;
            if bridge::source_content_hash(&inputs) != work.source_hash {
                return Err(refused(format!(
                    "linked intent {} changed since review",
                    work.key
                )));
            }
            let source_node = bridge::lift(&inputs)?;
            sources.extend(criterion_sources(&source_node, &subject.scope.view_state));
            let fresh_signed_done = self.signed_done_needs_fresh_review(
                &work.key,
                &source_node,
                &inputs,
                &subject.scope.view,
            )?;
            if source_node.status != "needs-review" && !fresh_signed_done {
                return Err(refused("linked work is no longer needs-review"));
            }
        }
        if let Some(plan) = &subject.criterion_review {
            let expected = if subject.schema == SOURCE_SCHEMA {
                if subject.work.len() != 1 {
                    return Err(refused("source review must bind exactly one intent"));
                }
                ReviewWorklist::for_intent(&subject.report, sources)
            } else {
                ReviewWorklist::construct(&subject.report, sources)
            };
            if *plan != expected {
                return Err(refused(
                    "criterion worklist differs from its report and pinned source intent evidence",
                ));
            }
        }
        Ok(())
    }

    fn review_source_files_hash(&self, view: &str) -> Result<String, RepositoryError> {
        let policy = super::ConversionPolicy::new(atomic_core::operation::GitHashAlgorithm::Sha1);
        let tree = self.project_tree(view, &policy).map_err(refused)?;
        application_content_hash(&tree)
    }

    /// Explicit human approval with finding-specific additional acceptance. The
    /// identity/key are selected locally by the CLI, never created by publication.
    pub fn approve_review_intent(
        &self,
        id: &str,
        identity: &Identity,
        keypair: &KeyPair,
        accepted_findings: &BTreeMap<String, String>,
    ) -> Result<ApprovalResult, RepositoryError> {
        let _boundary = self.review_evidence_lock()?;
        let key = self.resolve_intent_key(id)?;
        let subject = self.review_intent_subject(&key)?;
        let path = self
            .vault_intent_path(&key)?
            .ok_or_else(|| refused("review path missing"))?;
        let old = self.vault_intent_show(&key)?;
        let mut inputs = bridge::inputs_from_entry(&old)?;
        let node = bridge::lift(&inputs)?;
        let did = atomic_canonical::did::did_for_public_key(&identity.public_key);
        if node.status == "done" {
            let approvals = self.review_workflow_approvals()?;
            let mut has_any_approval_for_review = false;
            for approval in approvals {
                if approval["review"] == node.id {
                    has_any_approval_for_review = true;
                }
                if approval["review"] != node.id
                    || approval["approvedBy"] != did
                    || approval["subject"] != subject.urn()?
                {
                    continue;
                }
                if !accepted_findings.is_empty()
                    && approval["acceptedFindings"] != json!(accepted_findings)
                {
                    return Err(refused(
                        "review is already approved with different finding acceptances",
                    ));
                }
                let completed: BTreeMap<String, String> =
                    serde_json::from_value(approval["completed"].clone()).map_err(refused)?;
                for (key, hash) in &completed {
                    if bridge::source_content_hash(&bridge::read_intent(self, key)?) != *hash {
                        return Err(refused("completed intent changed after approval"));
                    }
                }
                materialize_approval(self, &approval)?;
                return Ok(ApprovalResult {
                    review: key,
                    approval: digest(&approval)?,
                    approved_by: did,
                    completed: completed.into_keys().collect(),
                });
            }
            if !has_any_approval_for_review {
                return Err(refused(format!(
                    "review '{key}' is marked done without a signed approval; \
                     recover with: atomic review publish --reopen {key}"
                )));
            }
            return Err(refused(
                "completed review has no matching approval for the selected identity",
            ));
        }
        if node.status != "in_progress" {
            return Err(refused("only an in-progress review can be approved"));
        }
        self.check_review_subject(&subject)?;
        if keypair.public != identity.public_key {
            return Err(refused("selected identity and signing key differ"));
        }
        let required: BTreeMap<_, _> = subject
            .priority_findings()
            .iter()
            .map(|f| {
                (
                    format!("F{}", f["number"]),
                    f["id"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        if accepted_findings.keys().collect::<BTreeSet<_>>()
            != required.keys().collect::<BTreeSet<_>>()
            || accepted_findings.values().any(|r| r.trim().is_empty())
        {
            return Err(refused(format!("additional acceptance required for exactly [{}]; supply --accept-finding F<number>=<rationale>", required.keys().cloned().collect::<Vec<_>>().join(", "))));
        }
        let uid = inputs.frontmatter["uid"]
            .as_str()
            .ok_or_else(|| refused("review UID missing"))?
            .to_string();
        let expected =
            atomic_canonical::lift::lift_intent(&inputs.frontmatter, &subject.markdown(&uid)?)
                .map_err(refused)?;
        if definition(&node)? != definition(&expected)? {
            return Err(refused("review subject, links, tasks or criterion definitions changed; regenerate the review rather than remove required checks"));
        }
        let card_approvals = subject.card_approvals(&node, &did)?;
        // The agent completes evidence checks; this action alone supplies the
        // human approval and additional high/critical acceptance checks.
        let human_suffix = |id: &str| {
            id.ends_with("-approval")
                || required
                    .keys()
                    .any(|f| id.ends_with(&format!("-finding-{}", &f[1..])))
        };
        for ac in &node.has_acceptance_criterion {
            if !human_suffix(&ac.id) && ac.ac_status != "met" {
                return Err(refused(format!(
                    "review evidence criterion is incomplete: {}",
                    ac.id
                )));
            }
        }
        for task in &node.has_task {
            if !human_suffix(&task.id) && task.task_status != "done" {
                return Err(refused(format!("review task is incomplete: {}", task.id)));
            }
        }
        let mut reviewed = node.clone();
        for ac in &mut reviewed.has_acceptance_criterion {
            if human_suffix(&ac.id) {
                ac.ac_status = "met".into();
                ac.verified_by = Some(did.clone());
                ac.evidence = Some(format!(
                    "Explicit approval of {} report {}; acceptances: {}",
                    subject.urn()?,
                    subject.report_hash,
                    serde_json::to_string(accepted_findings).map_err(refused)?
                ));
            }
        }
        for task in &mut reviewed.has_task {
            if let Some(card) = &mut task.review_card {
                card.approved_by = Some(did.clone());
            }
            if human_suffix(&task.id) {
                task.task_status = "done".into();
            }
        }
        inputs.body = complete_human_directives(&inputs.body, &reviewed, &human_suffix)?;
        inputs.frontmatter.insert("assignee".into(), json!(did));
        inputs.frontmatter.insert("approvedBy".into(), json!(did));
        let mut candidates = vec![(key.clone(), path.clone(), old, inputs)];
        for work in &subject.work {
            if subject
                .criterion_review
                .as_ref()
                .is_some_and(|plan| !plan.completely_covers(&work.intent))
            {
                continue;
            }
            let old = self.vault_intent_show(&work.key)?;
            let mut inputs = bridge::inputs_from_entry(&old)?;
            // Preserve implementation authorship and its original signed revision.
            let signed = match bridge::load_attestation(self, &work.key, &inputs)? {
                bridge::Attestation::Fresh(node) => node,
                _ => {
                    return Err(refused(format!(
                        "{} requires a fresh implementation attestation",
                        work.key
                    )))
                }
            };
            let signer = signed
                .proof
                .as_ref()
                .map(|p| {
                    atomic_canonical::did::did_from_verification_method(&p.verification_method)
                })
                .ok_or_else(|| refused("linked intent proof missing"))?;
            let resolver = super::provenance_gate::local_did_key_provider(self);
            let bytes = match resolver(signer) {
                Some(bytes) => bytes,
                None => self
                    .review_workflow_approvals()?
                    .into_iter()
                    .find_map(|approval| {
                        if approval["approvedBy"].as_str() != Some(signer) {
                            return None;
                        }
                        let pk = atomic_identity::keypair::PublicKey::from_base32(
                            approval["publicKey"].as_str()?,
                        )
                        .ok()?;
                        atomic_canonical::did::did_matches_public_key(signer, &pk)
                            .then_some(*pk.as_bytes())
                    })
                    .ok_or_else(|| refused("linked intent signer key unavailable"))?,
            };
            let public =
                atomic_identity::keypair::PublicKey::from_bytes(&bytes).map_err(refused)?;
            atomic_canonical::verify(&signed, &public).map_err(refused)?;
            if unsigned_definition_and_state(&signed)
                != unsigned_definition_and_state(&bridge::lift(&inputs)?)
            {
                return Err(refused(
                    "implementation attestation does not describe the linked source revision",
                ));
            }
            if let Some(author) = signed.attributed_to {
                inputs
                    .frontmatter
                    .insert("attributedTo".into(), json!(author));
            }
            candidates.push((work.key.clone(), work.path.clone(), old, inputs));
        }
        let mut writes = Vec::new();
        let mut completed = BTreeMap::new();
        let now = chrono::Utc::now().to_rfc3339();
        let mut disk_leases = Vec::new();
        for (key, path, old, mut inputs) in candidates {
            let disk = self.vault_dir().join(&path);
            if std::fs::symlink_metadata(&disk)?.file_type().is_symlink() {
                return Err(refused("approval refuses a symlinked intent"));
            }
            let observed = std::fs::read(&disk).map_err(RepositoryError::Io)?;
            // Agree with vault sync about authored content. A regenerated
            // export can have different timestamps/header formatting after a
            // successful sync. Keep the actual observed bytes as the later
            // filesystem lease; semantic preflight must not weaken that lease.
            if self
                .vault_file_change(
                    path.clone(),
                    std::str::from_utf8(&observed).map_err(refused)?,
                )?
                .is_some()
            {
                return Err(refused(format!(
                    "unsynced edits in {path}; sync before approval"
                )));
            }
            inputs.frontmatter.insert("status".into(), json!("done"));
            let done = bridge::lift(&inputs)?;
            inputs.frontmatter.insert(
                "doneSubstanceHash".into(),
                json!(atomic_canonical::intent_substance_hash(&done)),
            );
            inputs.frontmatter.remove("doneLapsedReason");
            let signed = atomic_canonical::lift_and_attest(
                &inputs.frontmatter,
                &inputs.body,
                identity,
                keypair,
            )
            .map_err(refused)?;
            let validation = atomic_canonical::validate_intent(&signed);
            if !validation.conforms {
                return Err(refused(validation));
            }
            atomic_canonical::verify(&signed, &identity.public_key).map_err(refused)?;
            let source_hash = bridge::source_content_hash(&inputs);
            let attest_path = bridge::attestation_vault_path(self, &key)?;
            let previous = self.vault_retrieve(&attest_path)?;
            if std::fs::symlink_metadata(self.vault_dir().join(&attest_path))
                .is_ok_and(|m| m.file_type().is_symlink())
            {
                return Err(refused("approval refuses a symlinked attestation"));
            }
            let attestation_disk = match std::fs::read(self.vault_dir().join(&attest_path)) {
                Ok(bytes) => {
                    if self
                        .vault_file_change(
                            attest_path.clone(),
                            std::str::from_utf8(&bytes).map_err(refused)?,
                        )?
                        .is_some()
                    {
                        return Err(refused(format!(
                            "unsynced attestation edits at {attest_path}"
                        )));
                    }
                    Some(bytes)
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            disk_leases.push((attest_path.clone(), attestation_disk));
            // Original attestations stay addressable in the immutable approval
            // history even though the normal freshness slot advances to done.
            if let Some(previous) = &previous {
                let archive = format!(
                    "{PREFIX}history/{}/attested.md",
                    digest(&(&previous.content_bytes, &previous.frontmatter_json))?
                );
                writes.push((
                    archive.clone(),
                    self.vault_retrieve(&archive)?,
                    previous.clone(),
                ));
            }
            let attestation = VaultEntry::new(
                VaultEntryType::Attestation,
                format!(
                    "{}\n",
                    serde_json::to_string_pretty(&signed).map_err(refused)?
                )
                .into_bytes(),
                json!({"intentId":key,"sourceContentHash":source_hash}).to_string(),
                now.clone(),
            );
            writes.push((attest_path, previous, attestation));
            let mut entry = VaultEntry::new(
                VaultEntryType::Intent,
                inputs.body.into_bytes(),
                serde_json::to_string(&inputs.frontmatter).map_err(refused)?,
                now.clone(),
            );
            entry.created_at = old.created_at.clone();
            completed.insert(key, source_hash);
            disk_leases.push((path.clone(), Some(observed)));
            writes.push((path, Some(old), entry));
        }
        let materializations = disk_leases
            .into_iter()
            .map(|(path, expected_old)| {
                let entry = &writes
                    .iter()
                    .find(|(target, _, _)| *target == path)
                    .expect("materialization is a planned write")
                    .2;
                MaterializationLease {
                    path,
                    expected_old,
                    expected_new: super::vault::render_entry_to_markdown(entry).into_bytes(),
                }
            })
            .collect::<Vec<_>>();
        let coverage_complete = subject.criterion_review.as_ref().is_none_or(|plan| {
            subject
                .work
                .iter()
                .all(|work| plan.completely_covers(&work.intent))
        });
        let content_acceptance = if coverage_complete {
            self.review_content_acceptance(&subject)?
        } else {
            None
        };
        let approval = atomic_canonical::proof::attest_value(
            json!({
            "schema":if subject.criterion_review.is_some() {"atomic.review-approval.v2"} else {"atomic.review-approval.v1"}, "project":subject.scope.project, "review":node.id, "reviewSourceHash":bridge::source_content_hash(&bridge::read_intent(self, &key)?),
                "subject":subject.urn()?, "reportHash":subject.report_hash,
                "approvedBy":did, "signedBy":did, "publicKey":identity.public_key.to_base32(),
                "outcome":"approved", "acceptedFindings":accepted_findings, "findingIds":required,
                "completed":completed, "approvedAt":now,
                "materializations":materializations,
                "content_acceptance":content_acceptance,
                "criterionReviews":card_approvals,
                "coverageComplete":coverage_complete,
            }),
            identity,
            keypair,
        );
        atomic_canonical::proof::verify_value(&approval, &identity.public_key).map_err(refused)?;
        let hash = digest(&approval)?;
        let approval_path = format!("{PREFIX}approvals/{hash}/approval.md");
        writes.push((
            approval_path.clone(),
            None,
            VaultEntry::new(
                VaultEntryType::Attestation,
                serde_json::to_vec(&approval).map_err(refused)?,
                "{}".into(),
                now,
            ),
        ));
        self.vault_review_batch(&writes)?;
        // Retained expected-old/new bytes make a crash after the atomic database
        // commit resumable by repeating the same exact approval command.
        materialize_approval(self, &approval)?;
        self.vault_reindex_kg()?;
        Ok(ApprovalResult {
            review: key,
            approval: hash,
            approved_by: did,
            completed: completed.into_keys().collect(),
        })
    }
}

fn intent_aliases(key: &str, node: &CanonicalNode, uid: Option<&str>) -> BTreeSet<String> {
    let mut aliases = BTreeSet::new();
    aliases.insert(key.to_string());
    aliases.insert(node.id.clone());
    aliases.insert(node.human_key.clone());
    if let Some(uid) = uid {
        aliases.insert(uid.to_string());
        aliases.insert(format!("urn:atomic:intent:{uid}"));
    }
    aliases
}

fn plan_matches_aliases(
    repo: &Repository,
    plan: &super::change_intents::ChangePlanBinding,
    aliases: &BTreeSet<String>,
) -> bool {
    if aliases.contains(&plan.plan_id) {
        return true;
    }
    if let Some(intent) = &plan.intent {
        if aliases.contains(&intent.id) || aliases.contains(&intent.uid) {
            return true;
        }
    }
    repo.resolve_intent_key(&plan.plan_id)
        .ok()
        .is_some_and(|resolved| aliases.contains(&resolved))
}

fn retained_review_rank(review: &RetainedSourceReview) -> u8 {
    let exact_change = review.match_kind == "exact_change";
    match (
        review.status.as_str(),
        review.signature_verified,
        review.currently_applicable,
        exact_change,
    ) {
        ("done", true, true, true) => 0,
        ("done", true, true, false) => 1,
        (status, _, _, true) if status != "done" => 2,
        (status, _, _, false) if status != "done" => 3,
        ("done", true, false, true) => 4,
        ("done", true, false, false) => 5,
        _ => 6,
    }
}

fn unsigned_definition_and_state(node: &CanonicalNode) -> Value {
    let mut value = atomic_canonical::proof::hashing_view(&node.to_value());
    if let Some(object) = value.as_object_mut() {
        object.remove("attributedTo");
    }
    value
}

/// Content identity deliberately excludes review/vault lifecycle and graph shape.
pub(super) fn application_content_hash(
    tree: &super::ProjectTree,
) -> Result<String, RepositoryError> {
    let entries: Vec<_> = tree
        .manifest
        .entries
        .iter()
        .filter(|entry| {
            !entry
                .path
                .as_bytes()
                .split(|b| *b == b'/')
                .any(|part| part == b".vault")
        })
        .map(|entry| {
            (
                entry.path.as_bytes(),
                entry.kind.as_byte(),
                entry.mode,
                entry.content_identity.to_string(),
            )
        })
        .collect();
    digest(&entries)
}

fn validate_unsigned(node: &CanonicalNode) -> Result<(), RepositoryError> {
    let report = atomic_canonical::validate_intent(node);
    if report
        .results
        .iter()
        .any(|v| !matches!(v.path.as_deref(), Some("attributedTo" | "proof")))
    {
        return Err(refused(report));
    }
    Ok(())
}

fn definition(node: &CanonicalNode) -> Result<Value, RepositoryError> {
    let mut value = atomic_canonical::proof::substance_view(&node.to_value());
    for task in value["hasTask"].as_array_mut().into_iter().flatten() {
        if let Some(task) = task.as_object_mut() {
            task.remove("taskStatus");
            if let Some(card) = task.get_mut("reviewCard").and_then(Value::as_object_mut) {
                for key in ["reviewOutcome", "rationale", "reviewEvidence", "approvedBy"] {
                    card.remove(key);
                }
            }
        }
    }
    Ok(value)
}

/// Update only command-owned directive attributes, preserving agent evidence and
/// all other Markdown bytes. The parsed checklist above supplies exact IDs.
fn complete_human_directives(
    body: &str,
    node: &CanonicalNode,
    human: &impl Fn(&str) -> bool,
) -> Result<String, RepositoryError> {
    let mut out = String::new();
    for line in body.lines() {
        let mut replacement = None;
        if line.trim_start().starts_with("::review-card{") {
            let parsed = atomic_canonical::directive::parse(line).map_err(refused)?;
            let leaf = parsed
                .first()
                .ok_or_else(|| refused("review card directive missing"))?;
            let card = node
                .has_task
                .iter()
                .filter_map(|task| task.review_card.as_ref())
                .find(|card| {
                    Some(card.criterion.as_str()) == leaf.attr("criterion")
                        && Some(card.card.as_str()) == leaf.attr("card")
                })
                .ok_or_else(|| refused("unknown review card in approval surface"))?;
            replacement = Some(card.directive());
        }
        for ac in node
            .has_acceptance_criterion
            .iter()
            .filter(|ac| human(&ac.id))
        {
            let local = ac.id.strip_prefix("urn:atomic:ac:").unwrap_or(&ac.id);
            if line
                .trim_start()
                .starts_with(&format!(":::acceptance-criterion{{#{local} "))
            {
                replacement = Some(format!(
                    ":::acceptance-criterion{{#{local} status=met verifiedBy={} evidence={}}}",
                    serde_json::to_string(&ac.verified_by).map_err(refused)?,
                    serde_json::to_string(&ac.evidence).map_err(refused)?
                ));
            }
        }
        for task in node.has_task.iter().filter(|t| human(&t.id)) {
            let local = task.id.strip_prefix("urn:atomic:task:").unwrap_or(&task.id);
            if line
                .trim_start()
                .starts_with(&format!(":::task{{#{local} "))
            {
                let criteria = task
                    .satisfies
                    .as_slice()
                    .iter()
                    .map(|s| s.strip_prefix("urn:atomic:ac:").unwrap_or(s))
                    .collect::<Vec<_>>()
                    .join(",");
                replacement = Some(format!(
                    ":::task{{#{local} status=done criteria={criteria}}}"
                ));
            }
        }
        out.push_str(replacement.as_deref().unwrap_or(line));
        out.push('\n');
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
