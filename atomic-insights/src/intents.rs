//! Response types for the intent endpoints.

use chrono::{DateTime, Utc};
use serde::Serialize;

use super::usage::Spend;

/// How many of a list are finished.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Progress {
    pub total: u64,
    pub done: u64,
}

fn is_false(flag: &bool) -> bool {
    !flag
}

/// What one view says an intent's status is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ViewState {
    pub view: String,
    /// Absent when that view deleted the intent's file or the file states
    /// no status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Whether that view has every change the shown state was written with:
    /// its state continues the one shown (a proposal on top of it). `false`
    /// when it diverged: it lacks a change behind the state shown.
    pub ahead: bool,
}

/// An intent file the view has that does not read as an intent, so it is in
/// no list and no count. Changes that edited the file concurrently can leave
/// it so once they are in one view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UnreadableIntent {
    /// The intent's uid, from the file's path.
    pub uid: String,
    /// Vault-relative path of the file.
    pub path: String,
    /// `conflict` when the view's changes disagree about the file and
    /// nobody has resolved it, else `unreadable`.
    pub reason: String,
}

/// One intent of a view, as its vault file states it, with what the pushed
/// history shows about it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct IntentSummary {
    /// Stable identity (a ULID).
    pub uid: String,
    /// Display key, for example `ATOM-12`.
    pub key: String,
    pub title: String,
    /// `backlog`, `todo`, `in_progress`, `needs-review`, `done` or `icebox`.
    pub status: String,
    /// `feature`, `bug`, `chore`, `review` or `remediation`.
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_by: Option<String>,
    /// Who answers for the intent: its assignee, or whoever created it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Who recorded the changes linked to the intent, most changes first.
    pub contributors: Vec<Contributor>,
    pub labels: Vec<String>,
    /// Display keys of the intents this one waits for.
    pub blocked_by: Vec<String>,
    /// Whether one of those is not finished (or is not in this view at all).
    pub blocked: bool,
    /// The business outcome this intent counts under: the first goal it
    /// names that is marked as an outcome.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    /// The identity (a DID) that signed the intent, as its attestation
    /// states. The server reads the attestation; it does not verify it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
    /// `reviewed` (a review intent that reviews this one is done),
    /// `in_review` (one exists and is not done) or `none`.
    pub review: String,
    /// The review intents that review this one.
    pub reviews: Vec<IntentReview>,
    /// When the request asked for the newest state across views: the view
    /// this intent's state was read from, if it is not the requested one
    /// (work an agent or a person has not merged yet).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_from_view: Option<String>,
    /// When the request asked for the newest state across views: the states
    /// other views hold that nobody has decided on. Each either continues
    /// the state shown (`ahead`) while a rival continuation exists, or
    /// diverged from it. No state is preferred for being recorded later.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub concurrent_states: Vec<ViewState>,
    /// The view's changes disagree about the intent's file and nobody has
    /// resolved it. The fields shown were read from the file as it renders.
    #[serde(default, skip_serializing_if = "is_false")]
    pub conflicted: bool,
    /// The view the intent was created on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view: Option<String>,
    /// When the first pushed change wrote the intent's file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_recorded_at: Option<DateTime<Utc>>,
    /// When the latest pushed change wrote the intent's file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_recorded_at: Option<DateTime<Utc>>,
    /// When the change that put the intent into its current status was
    /// recorded; for a `done` intent, when it was completed. Absent when the
    /// view's history does not show that change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_since: Option<DateTime<Utc>>,
    /// Acceptance criteria, and how many are met.
    pub criteria: Progress,
    /// Tasks, and how many are done.
    pub tasks: Progress,
    /// Pushed changes that are evidence for this intent, on any view.
    pub changes: u64,
    /// Of those, changes a publication review retained in this view was
    /// prepared for (its dependencies do not count).
    pub reviewed_changes: u64,
    /// Agent sessions with a turn planned against this intent.
    pub sessions: u64,
    /// AI usage of those changes (each usage record counted once).
    pub usage: Spend,
    /// The part of `usage` inside the requested days (all of it when the
    /// request names none).
    pub usage_in_period: Spend,
}

/// Someone, or an agent working for someone, who recorded changes for an
/// intent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Contributor {
    /// The author as the changes name it.
    pub name: String,
    /// The tool the changes were made with, when they carry recorded AI
    /// usage (for example `CLI: opencode`); absent for work by hand.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    pub changes: u64,
}

/// A review of an intent: itself an intent of kind `review`, written by a
/// person. The server reports what the files say; it does not check the
/// review's signature.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct IntentReview {
    pub uid: String,
    pub key: String,
    pub title: String,
    /// The review intent's own status; `done` when the review is finished.
    pub status: String,
    /// Who created the review intent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    /// The identity (a DID) that signed the review, as its attestation
    /// states.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_by: Option<String>,
    /// Whether the review and the reviewed intent are signed by different
    /// identities. Absent unless both are signed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub independent: Option<bool>,
    /// Acceptance criteria of the review, and how many are met.
    pub criteria: Progress,
    /// When the review entered its current status.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_since: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Criterion {
    pub id: String,
    pub text: String,
    /// `met` when satisfied.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_by: Option<String>,
    /// What whoever verified it recorded as the evidence, in their words.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Task {
    pub id: String,
    pub text: String,
    /// `done` when finished.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
}

/// A pushed change that is evidence for an intent.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct IntentChange {
    pub hash: String,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recorded_at: Option<DateTime<Utc>>,
    pub authors: Vec<String>,
    /// Why it counts: `session` (a turn planned against the intent produced
    /// it), `declared` (the intent names it), `recorded` (it edits the
    /// intent's file).
    pub links: Vec<String>,
    /// Whether the requested view lists this change.
    pub in_view: bool,
    /// Whether a publication review retained in this view was prepared for it. The
    /// server reads the review document; it does not re-validate it.
    pub reviewed: bool,
    pub usage: Spend,
}

/// The intent's status became `status` with this change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct StatusChange {
    pub status: String,
    /// When the change was recorded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub at: Option<DateTime<Utc>>,
    /// Hash of the change that wrote the new status.
    pub change: String,
}

/// An agent session that worked on an intent.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct IntentSession {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Turns planned against the intent, or that produced a change linked
    /// to it.
    pub turns: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_turn_at: Option<DateTime<Utc>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_turn_at: Option<DateTime<Utc>>,
    /// Changes those turns produced.
    pub changes: u64,
    /// The tools those changes were made with, as their usage records name
    /// them: each once, in name order. Empty when no usage was recorded.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
    /// The models those changes were made with, likewise.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<String>,
    /// Who those changes were recorded as: each name once, in name order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    pub usage: Spend,
}

/// One intent in full.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct IntentDetail {
    pub intent: IntentSummary,
    /// The intent's markdown body (without front matter).
    pub body: String,
    /// Names of the work goals linked to it.
    pub goals: Vec<String>,
    pub criteria: Vec<Criterion>,
    pub tasks: Vec<Task>,
    /// Each time the status became something else, oldest first, as far as
    /// this view's changes show.
    pub status_history: Vec<StatusChange>,
    /// Newest first.
    pub changes: Vec<IntentChange>,
    pub sessions: Vec<IntentSession>,
}
