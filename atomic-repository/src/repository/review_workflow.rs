//! Directive-based review work, pinned evidence and coordinated human approval.
//!
//! Report generation is not approval. Only an explicit approval action signs the
//! decision and advances the review and all its linked work in one transaction.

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

pub const PREFIX: &str = "review-workflows/";
const SCHEMA: &str = "atomic.review-workflow.v1";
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
    if value["schema"] != "atomic.review-approval.v1" || value["outcome"] != "approved" {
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

/// Immutable evidence used to generate the review's editable Markdown checklist.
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
}

#[derive(Debug, Serialize)]
pub struct OpenReview {
    pub intent: String,
    pub uid: String,
    pub path: String,
    pub subject: String,
    pub report_hash: String,
    pub linked_intents: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct ApprovalResult {
    pub review: String,
    pub approval: String,
    pub approved_by: String,
    pub completed: Vec<String>,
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
    /// Approve human review work and persist its vault-only working-copy updates.
    ///
    /// Refuses unrelated pending paths before approval. If finalization fails after
    /// approval was retained, repeating the same request resumes without signing a
    /// second approval. Insertion and push remain separate operations.
    pub fn publish_review_approval(
        &self,
        id: &str,
        identity: &Identity,
        keypair: &KeyPair,
        accepted_findings: &BTreeMap<String, String>,
    ) -> Result<ApprovalResult, RepositoryError> {
        let _boundary = self.lock_review_publication()?;
        self.review_vault_pending_paths()?;
        let result = self.approve_review_intent(id, identity, keypair, accepted_findings)?;
        let paths = self.review_vault_pending_paths()?;
        let working_copy = self.require_working_copy_id()?;
        for entry in &paths {
            if entry.status().is_untracked() {
                self.add(
                    working_copy,
                    entry.path(),
                    crate::tracking::TrackingOptions::default(),
                )?;
            }
        }
        if !paths.is_empty() {
            let mut header = atomic_core::change::ChangeHeader::new(format!(
                "chore: record vault updates for review {}",
                result.review
            ));
            header
                .authors
                .push(atomic_core::change::Author::with_identity(
                    identity.name.clone(),
                    identity.email.clone(),
                    identity.public_key_base32(),
                ));
            self.record(
                working_copy,
                header,
                crate::record::RecordOptions::new()
                    .paths(paths.iter().map(|entry| entry.path().to_string_lossy().into_owned()).collect())
                    .detect_raw_renames(false)
                    .sync_vault(false),
            ).map_err(|error| refused(format!("approval retained, but recording vault updates failed: {error}; retry the same publish --approve command before insertion")))?;
        }
        // Unlike record's best-effort maintenance, synchronization is required
        // here: never report publication success with a stale vault database.
        self.vault_record_working_copy()?;
        if !self.review_vault_pending_paths()?.is_empty() {
            return Err(refused("approval retained, but vault files remain unrecorded; retry the same publish --approve command before insertion"));
        }
        Ok(result)
    }

    fn review_vault_pending_paths(
        &self,
    ) -> Result<Vec<crate::status::FileStatusEntry>, RepositoryError> {
        let status = self.status(
            self.require_working_copy_id()?,
            crate::status::StatusOptions::default(),
        )?;
        let mut pending = Vec::new();
        for entry in status
            .entries()
            .iter()
            .filter(|entry| !entry.status().is_clean())
        {
            if !entry.path().starts_with(".vault") {
                return Err(refused(format!(
                    "pending changes outside .vault at {}; record or shelve unrelated work before publish --approve; nothing outside .vault is auto-recorded",
                    entry.path().display()
                )));
            }
            if entry.status().is_conflicted() {
                return Err(refused(format!(
                    "resolve vault conflict at {} before publish --approve",
                    entry.path().display()
                )));
            }
            pending.push(entry.clone());
        }
        Ok(pending)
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

    /// Freeze a report produced by the same review command, without signing or
    /// completing work. Caller holds `lock_review_publication` across generation.
    pub fn prepare_review_subject(&self, report: Value) -> Result<ReviewSubject, RepositoryError> {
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
        for criterion in report["graph"]["criteria"].as_array().into_iter().flatten() {
            if let Some(id) = criterion["intent"].as_str() {
                ids.insert(id.to_string());
            }
        }
        // Whole-view conformance includes intents whose criteria have no graph finding.
        for section in [
            &report["view_snapshot"]["conformance"],
            &report["view_comparison"]["conformance"],
        ] {
            for criterion in section["criteria"].as_array().into_iter().flatten() {
                if let Some(id) = criterion["intent"].as_str() {
                    ids.insert(id.to_string());
                }
            }
        }
        let mut work = Vec::new();
        for id in ids {
            let key =
                self.resolve_intent_key(id.strip_prefix("urn:atomic:intent:").unwrap_or(&id))?;
            let entry = self.vault_intent_show(&key)?;
            let inputs = bridge::inputs_from_entry(&entry)?;
            let node = bridge::lift(&inputs)?;
            if node.kind == "review" || node.status == "done" || node.status == "icebox" {
                continue;
            }
            if node.status != "needs-review" {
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
        Ok(ReviewSubject {
            schema: SCHEMA.into(),
            scope,
            members,
            source_files_hash,
            target,
            target_files_hash,
            work,
            report_hash: digest(&report)?,
            report,
        })
    }

    /// Publish the evidence as a normal in-progress review work item. No approval
    /// identity is inferred and no candidate work is marked complete.
    pub fn open_review_intent(
        &self,
        subject: &ReviewSubject,
    ) -> Result<OpenReview, RepositoryError> {
        let _boundary = self.review_evidence_lock()?;
        self.check_review_subject(subject)?;
        if serde_json::to_value(self.prepare_review_subject(subject.report.clone())?)
            .map_err(refused)?
            != serde_json::to_value(subject).map_err(refused)?
        {
            return Err(refused(
                "review subject differs from its report and current linked work",
            ));
        }
        let hash = subject.hash()?;
        // Repeated publication of the exact snapshot resumes the same open work.
        for (key, summary) in self.vault_manifest()?.intents {
            if summary.kind != "review" || summary.status != "in_progress" {
                continue;
            }
            let inputs = bridge::read_intent(self, &key)?;
            if bridge::lift(&inputs)?
                .depends_on
                .iter()
                .any(|r| r.edge == "reviewSubject" && r.to == subject.urn().unwrap_or_default())
            {
                return Ok(OpenReview {
                    intent: key,
                    uid: summary.uid,
                    path: summary.vault_path,
                    subject: subject.urn()?,
                    report_hash: subject.report_hash.clone(),
                    linked_intents: subject.work.iter().map(|w| w.key.clone()).collect(),
                });
            }
        }
        let path = format!("{PREFIX}{hash}/subject.md");
        let bytes = serde_json::to_vec(subject).map_err(refused)?;
        self.vault_store(&path, VaultEntryType::ToolResult, bytes, "{}".into())?;
        let created = self.vault_intent_create(super::IntentCreateOptions {
            title: format!(
                "Review {} linked intent(s) on {}",
                subject.work.len(),
                subject.scope.view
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
            subject: subject.urn()?,
            report_hash: subject.report_hash.clone(),
            linked_intents: subject.work.iter().map(|w| w.key.clone()).collect(),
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
            || subject.schema != SCHEMA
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
        for (id, hash) in &subject.scope.intent_sources {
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
        for work in &subject.work {
            let inputs = bridge::read_intent(self, &work.key)?;
            if bridge::source_content_hash(&inputs) != work.source_hash {
                return Err(refused(format!(
                    "linked intent {} changed since review",
                    work.key
                )));
            }
            if bridge::lift(&inputs)?.status != "needs-review" {
                return Err(refused("linked work is no longer needs-review"));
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
            for approval in self.review_workflow_approvals()? {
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
            if human_suffix(&task.id) {
                task.task_status = "done".into();
            }
        }
        inputs.body = complete_human_directives(&inputs.body, &reviewed, &human_suffix)?;
        inputs.frontmatter.insert("assignee".into(), json!(did));
        inputs.frontmatter.insert("approvedBy".into(), json!(did));
        let mut candidates = vec![(key.clone(), path.clone(), old, inputs)];
        for work in &subject.work {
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
            let bytes =
                resolver(signer).ok_or_else(|| refused("linked intent signer key unavailable"))?;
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
        let content_acceptance = self.review_content_acceptance(&subject)?;
        let approval = atomic_canonical::proof::attest_value(
            json!({
            "schema":"atomic.review-approval.v1", "project":subject.scope.project, "review":node.id, "reviewSourceHash":bridge::source_content_hash(&bridge::read_intent(self, &key)?),
                "subject":subject.urn()?, "reportHash":subject.report_hash,
                "approvedBy":did, "signedBy":did, "publicKey":identity.public_key.to_base32(),
                "outcome":"approved", "acceptedFindings":accepted_findings, "findingIds":required,
                "completed":completed, "approvedAt":now,
                "materializations":materializations,
                "content_acceptance":content_acceptance,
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
