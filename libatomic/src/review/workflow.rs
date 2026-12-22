//! Shared review operations for CLI, embedded bindings and editor clients.
//! No terminal I/O, browser, subprocess, ambient agent context or recording.
use std::collections::BTreeMap;

use atomic_canonical::{review_decision, CanonicalNode};
use atomic_identity::IdentityStore;
use atomic_repository::{intent_bridge as bridge, PublicationGateConfig, Repository};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{ReviewError, ReviewReport, ReviewRequest, ReviewResult};
pub use atomic_repository::repository::review_workflow::{
    ApprovalResult, OpenReview, ReopenResult, ReviewSubject,
};

pub const SUBJECT_SCHEMA: &str = "atomic.review.subject.v1";
pub const PLAN_SCHEMA: &str = "atomic.review-workflow-plan.v1";
pub const OPEN_SCHEMA: &str = "atomic.review.open.v1";
pub const DETAIL_SCHEMA: &str = "atomic.review.detail.v1";
pub const APPROVAL_SCHEMA: &str = "atomic.review.approval-result.v1";
pub const INVENTORY_SCHEMA: &str = "atomic.review.inventory.v1";
pub const JOB_SCHEMA: &str = "atomic.review.legacy-job.v1";
pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024 * 1024;

pub(super) fn invalid(message: impl std::fmt::Display) -> ReviewError {
    ReviewError::InvalidArgument {
        message: message.to_string(),
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceReviewRequest {
    pub source: String,
    pub change: Option<String>,
    /// Client-owned JSON bytes, never a host filesystem path.
    pub findings: Option<Vec<u8>>,
}

#[derive(Debug, Serialize)]
pub struct ReviewPlan {
    pub schema: &'static str,
    pub subject: ReviewSubject,
    pub template: String,
    pub human_approval: bool,
    pub insertion: bool,
    pub push: bool,
}

#[derive(Debug, Serialize)]
pub struct ReviewDetail {
    pub intent: String,
    pub path: String,
    /// Optimistic lease for explicit approval of the exact reviewed judgments.
    pub source_hash: String,
    pub frontmatter: serde_json::Map<String, Value>,
    pub body: String,
    pub node: CanonicalNode,
    pub subject: ReviewSubject,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewApprovalRequest {
    pub review: String,
    pub identity: String,
    pub expected_subject: String,
    pub expected_review_source_hash: String,
    /// Explicit human action, not inferred from an identity or an analysis result.
    pub confirm: bool,
    pub accepted_findings: BTreeMap<String, String>,
}

/// Read-only preview against the source's recorded view or exact governed change.
/// The returned subject, not a regenerated report, is the input to [`open`].
pub fn prepare(repo: &Repository, request: &SourceReviewRequest) -> ReviewResult<ReviewPlan> {
    if request.source.trim().is_empty() || (request.findings.is_some() && request.change.is_none())
    {
        return Err(invalid(
            "source intent is required; findings require an explicit change",
        ));
    }
    let source = repo.resolve_intent_key(&request.source)?;
    let inputs = bridge::read_intent(repo, &source)?;
    let view = inputs
        .frontmatter
        .get("view")
        .and_then(Value::as_str)
        .unwrap_or(repo.current_view());
    let report = super::incremental::resolve(
        repo,
        &ReviewRequest {
            view: request.change.is_none().then(|| view.to_string()),
            change: request.change.clone(),
            findings: request.findings.clone(),
            ..Default::default()
        },
    )?;
    let subject = repo.prepare_source_review_subject(
        &source,
        review_decision::normalize_report(serde_json::to_value(report).map_err(invalid)?),
    )?;
    if subject.work.len() != 1 || subject.work[0].key != source {
        return Err(invalid(
            "selected evidence must bind exactly the named source intent",
        ));
    }
    if request.change.is_some() {
        let criteria = subject.report["graph"]["criteria"]
            .as_array()
            .ok_or_else(|| invalid("selected change has no governing criterion evidence"))?;
        if criteria.is_empty()
            || criteria
                .iter()
                .any(|criterion| criterion["intent"] != subject.work[0].intent)
        {
            return Err(invalid("selected change must have unambiguous recorded governance for the named source; omit change to inspect its recorded view without claiming change authorship"));
        }
    }
    Ok(ReviewPlan {
        schema: PLAN_SCHEMA,
        template: subject.markdown("REVIEW")?,
        subject,
        human_approval: false,
        insertion: false,
        push: false,
    })
}

/// Revalidate and persist a pinned preview as one source-intent review. Does not
/// sign, approve, record, insert or push. An identical open subject is reused.
pub fn open(repo: &Repository, subject: &ReviewSubject) -> ReviewResult<OpenReview> {
    Ok(repo.open_review_intent(subject)?)
}

/// Read the stored review and its retained evidence, including the source hash
/// an editor must retain when requesting approval after judgment authoring/sync.
pub fn get(repo: &Repository, id: &str) -> ReviewResult<ReviewDetail> {
    let intent = repo.resolve_intent_key(id)?;
    let inputs = bridge::read_intent(repo, &intent)?;
    Ok(ReviewDetail {
        path: repo
            .vault_intent_path(&intent)?
            .ok_or_else(|| invalid("review path is missing"))?,
        source_hash: bridge::source_content_hash(&inputs),
        node: bridge::lift(&inputs)?,
        subject: repo.review_intent_subject(&intent)?,
        frontmatter: inputs.frontmatter,
        body: inputs.body,
        intent,
    })
}

/// Secrets stay in the injected local store and are never part of the response.
pub fn approve(
    repo: &Repository,
    request: &ReviewApprovalRequest,
    store: &IdentityStore,
) -> ReviewResult<ApprovalResult> {
    if !request.confirm
        || request.identity.trim().is_empty()
        || request.expected_subject.is_empty()
        || request.expected_review_source_hash.is_empty()
    {
        return Err(invalid("approval requires explicit human confirmation, local identity and exact subject/review revision pins"));
    }
    let _boundary = repo.lock_review_publication()?;
    let detail = get(repo, &request.review)?;
    let identity = store.load_by_name(&request.identity).map_err(invalid)?;
    let did = atomic_canonical::did::did_for_public_key(&identity.public_key);
    let resumed = detail.node.status == "done"
        && repo.review_workflow_approvals()?.iter().any(|approval| {
            approval["review"] == detail.node.id
                && approval["subject"] == request.expected_subject
                && approval["reviewSourceHash"] == request.expected_review_source_hash
                && approval["approvedBy"] == did
                && approval["acceptedFindings"] == json!(request.accepted_findings)
        });
    if detail.subject.urn()? != request.expected_subject
        || (detail.source_hash != request.expected_review_source_hash && !resumed)
    {
        return Err(invalid(
            "review changed since inspection; read the exact current review before approving",
        ));
    }
    let pair = store.load_keypair(&identity.id, None).map_err(invalid)?;
    Ok(repo.approve_review_intent(
        &request.review,
        &identity,
        &pair,
        &request.accepted_findings,
    )?)
}

/// Recover an unsigned `done` review or source intent back into an active
/// reviewable status (`in_progress` for review intents, `needs-review` for
/// source intents). Refuses to reopen intents that carry a verified signed
/// approval.
pub fn reopen(repo: &Repository, id: &str) -> ReviewResult<ReopenResult> {
    if id.trim().is_empty() {
        return Err(invalid("intent ID is required for reopen"));
    }
    let _boundary = repo.lock_review_publication()?;
    Ok(repo.reopen_unsigned_done_intent(id)?)
}

/// Inspect signed current and historical artifacts without rewriting them.
/// Signature authentication and present-day applicability remain distinct.
pub fn inspect(repo: &Repository) -> ReviewResult<Vec<Value>> {
    let mut results = Vec::new();
    for approval in repo.review_workflow_approvals()? {
        results.push(json!({"kind":"review_intent_approval","document":approval,"signature_verified":true,"independent_approval":false}));
    }
    for decision in repo.native_review_decisions()? {
        let validation = match repo.inspect_review_decision(&decision) {
            Ok(evidence) => json!({"currently_applicable":true,"evidence":evidence}),
            Err(error) => json!({"currently_applicable":false,"error":error.to_string()}),
        };
        results.push(json!({"kind":"native_review_decision","review":decision.artifact_hash(),"document":decision,"validation":validation}));
    }
    let keys = atomic_repository::repository::provenance_gate::local_did_key_provider(repo);
    let config = PublicationGateConfig::from_repo(repo)?;
    for review in repo.publication_reviews()? {
        let validation = match repo.validate_publication_review(&review, &config, &keys) {
            Ok(value) => serde_json::to_value(value).map_err(invalid)?,
            Err(error) => json!({"conforms":false,"error":error.to_string()}),
        };
        results.push(json!({"kind":"retrospective_publication_review","review":review.artifact_hash(),"subject":review.subject,"document":review,"validation":validation}));
    }
    Ok(results)
}

/// Render freshly resolved, verified evidence. Foreign callers supply selectors,
/// not arbitrary ASTs or server-side output paths. Hosts own browser/file output.
pub fn render(
    repo: &Repository,
    request: &ReviewRequest,
    html: bool,
    details: bool,
) -> ReviewResult<(ReviewReport, String)> {
    let report = super::incremental::resolve(repo, request)?;
    let content = if html {
        super::html::render(repo, &report)?
    } else {
        super::incremental::render(&report, details)?
    };
    Ok((report, content))
}
