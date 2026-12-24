//! Turn orchestrator — dispatches events through state machine and recording.
//!
//! The `TurnOrchestrator` is the central coordinator that connects:
//!
//! - **Agent hooks** (via [`TurnEvent`]) — lifecycle events from the agent
//! - **State machine** (via [`crate::turn::phase::transition`]) — determines what actions to take
//! - **File watcher** (via [`FileWatcher`]) — optional real-time file tracking
//! - **Recording** (via [`record_turn`](crate::record::record_turn)) — status → add → record workflow
//! - **Session store** (via [`SessionStore`]) — persists session state
//!
//! # Event Dispatch Flow
//!
//! ```text
//! TurnEvent (from agent hook stdin)
//!     │
//!     ▼
//! TurnOrchestrator::dispatch(event)
//!     │
//!     ├─ SessionStart → create/resume session, create view
//!     ├─ TurnStart    → watcher.begin_turn(), transition to Active
//!     ├─ TurnEnd      → watcher.end_turn(), transition to Idle, record_turn()
//!     ├─ SessionEnd   → transition to Ended, save session
//!     └─ ToolUse      → track tool usage (sub-turn granularity)
//! ```
//!
//! # Error Recovery
//!
//! The orchestrator is designed to be resilient to crashes:
//!
//! - **Ctrl-C recovery**: If `TurnStart` arrives while `Active`, the state
//!   machine treats it as Ctrl-C recovery and continues (previous turn was
//!   interrupted).
//! - **Missing session**: If a hook arrives for an unknown session ID, a new
//!   session is created automatically.
//! - **Watcher failure**: If the watcher fails, the error is logged but the
//!   session state is still updated.
//!
//! # Example
//!
//! ```rust,ignore
//! use atomic_agent::turn::orchestrator::TurnOrchestrator;
//! use atomic_agent::event::{HookType, TurnEvent};
//!
//! let mut orchestrator = TurnOrchestrator::new("/path/to/repo").await?;
//!
//! // Agent session starts
//! let event = TurnEvent::new("sess-123", HookType::SessionStart);
//! orchestrator.dispatch(event).await?;
//!
//! // Agent turn starts (user submitted a prompt)
//! let event = TurnEvent::new("sess-123", HookType::TurnStart)
//!     .with_prompt("Fix the authentication bug");
//! orchestrator.dispatch(event).await?;
//!
//! // Agent turn ends (agent finished responding)
//! let event = TurnEvent::new("sess-123", HookType::TurnEnd);
//! let result = orchestrator.dispatch(event).await?;
//! // result.change_hash is Some if files changed and a change was recorded
//! ```

mod attestation;
mod provenance;
mod session_end;
mod session_start;
mod turn;
pub mod wait_budget;

pub use wait_budget::publication_timeout;

#[cfg(test)]
mod tests;

/// True if a `try_lock*` error means the file lock is currently held by another
/// process, rather than a genuine I/O failure.
///
/// On Unix a contended non-blocking lock surfaces as `WouldBlock`, but on
/// Windows the OS returns `ERROR_LOCK_VIOLATION` (code 33), which maps to
/// `ErrorKind::Uncategorized` rather than `WouldBlock`. Comparing the raw OS
/// error against `fs2::lock_contended_error()` handles both platforms.
pub(crate) fn is_lock_contended(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::WouldBlock
        || (e.raw_os_error().is_some()
            && e.raw_os_error() == fs2::lock_contended_error().raw_os_error())
}

use std::path::{Path, PathBuf};
use std::sync::Arc;

use atomic_core::change::session::{ManagedTurnOutcome, TurnBoundary};

use crate::error::AgentResult;
use crate::event::{HookType, ProvenanceJournalEnvelope, TurnEvent};
use crate::record::{ClassifiedTurn, TurnRecordOutcome};
use crate::turn::phase::Phase;
use crate::turn::session::{
    AgentSession, IncompleteSession, ManagedRunStamp, SessionStatus, SessionStore, TurnOutcomeEntry,
};
use crate::watcher::{self, FileWatcher, WatcherConfig};
use atomic_core::change::session::SessionTurn;
use atomic_core::types::Hash;

// ═══════════════════════════════════════════════════════════════════════
// ManagedRunContext
// ═══════════════════════════════════════════════════════════════════════

/// Context for a managed lifecycle run (`atomic agent lifecycle begin`),
/// injected by the CLI hook handler.
///
/// Sessions CREATED under the run are stamped with [`ManagedRunStamp`] and
/// adopt the declared view; pre-existing sessions are never re-attributed.
#[derive(Clone, Debug)]
pub struct ManagedRunContext {
    /// The correlation stamp written onto sessions born under this run.
    pub stamp: ManagedRunStamp,

    /// View declared by the run owner; `None` = sessions fork their usual
    /// per-session view. Inside a sandbox the provisioned sandbox view
    /// always wins over a conflicting declared view.
    pub view: Option<String>,
}

// ═══════════════════════════════════════════════════════════════════════
// DispatchResult
// ═══════════════════════════════════════════════════════════════════════

/// The result of dispatching an event through the orchestrator.
///
/// Contains optional data depending on what happened during dispatch:
/// - `change_recorded` is set when a turn was recorded as an Atomic change
/// - `message` contains a user-facing message (for hook stdout responses)
/// - `session_id` is always set to the session that was affected
#[derive(Debug)]
pub struct DispatchResult {
    /// The session ID that was affected.
    pub session_id: String,

    /// The new phase after the transition.
    pub new_phase: Phase,

    /// If a turn was recorded, contains the outcome.
    pub change_recorded: Option<TurnRecordOutcome>,

    /// The Atomic view the session records onto (the per-session agent view).
    ///
    /// Set on turn events so a caller can locate the recorded change, which
    /// lives on this view rather than the default/shared view. `None` when the
    /// session view is not known for this event.
    pub view: Option<String>,

    /// User-facing message to return to the agent (via hook stdout).
    ///
    /// For `SessionStart`, this is the "Atomic is tracking" message.
    /// For other events, this is typically `None`.
    pub message: Option<String>,

    /// Whether any warnings were emitted (e.g., stale session).
    pub warnings: Vec<String>,

    /// Durable refusal outcome. No status, add, record, provenance, or
    /// attestation work is performed when this is present.
    pub incomplete: Option<IncompleteSession>,
}

impl DispatchResult {
    /// Create a new result with just a session ID and phase.
    ///
    /// This is public so that other crates (e.g., `atomic-cli`) can construct
    /// `DispatchResult` values for testing hook response handling.
    pub fn new(session_id: impl Into<String>, phase: Phase) -> Self {
        Self {
            session_id: session_id.into(),
            new_phase: phase,
            change_recorded: None,
            view: None,
            message: None,
            warnings: Vec::new(),
            incomplete: None,
        }
    }

    /// Set the recorded change outcome.
    pub(crate) fn with_change(mut self, outcome: TurnRecordOutcome) -> Self {
        self.change_recorded = Some(outcome);
        self
    }

    /// Set the session's record view.
    pub(crate) fn with_view(mut self, view: impl Into<String>) -> Self {
        self.view = Some(view.into());
        self
    }

    /// Set the user-facing message.
    pub(crate) fn with_message(mut self, message: impl Into<String>) -> Self {
        self.message = Some(message.into());
        self
    }

    /// Add a warning.
    pub(crate) fn with_warning(mut self, warning: impl Into<String>) -> Self {
        self.warnings.push(warning.into());
        self
    }

    /// Attach an incomplete outcome after it has been durably persisted.
    pub fn with_incomplete(mut self, incomplete: IncompleteSession) -> Self {
        self.incomplete = Some(incomplete);
        self
    }

    /// Returns `true` if a change was recorded during this dispatch.
    pub fn was_recorded(&self) -> bool {
        self.change_recorded.is_some()
    }
}

impl std::fmt::Display for DispatchResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] → {}", self.session_id, self.new_phase)?;
        if let Some(ref outcome) = self.change_recorded {
            write!(f, " ({})", outcome)?;
        }
        if let Some(ref incomplete) = self.incomplete {
            write!(f, " (incomplete: {})", incomplete)?;
        }
        for warning in &self.warnings {
            write!(f, " ⚠ {}", warning)?;
        }
        Ok(())
    }
}

// ═══════════════════════════════════════════════════════════════════════
// TurnOrchestrator
// ═══════════════════════════════════════════════════════════════════════

/// Central coordinator for agent turn lifecycle.
///
/// Manages the session store, file watcher, and dispatches events through
/// the state machine to produce Atomic changes.
///
/// # Lifecycle
///
/// Create one orchestrator per hook invocation. Each hook call:
/// 1. Creates a `TurnOrchestrator` (opens session store, creates watcher)
/// 2. Calls `dispatch(event)` with the parsed hook event
/// 3. Reads the `DispatchResult` for any data to send back to the agent
///
/// The orchestrator does NOT persist across hook calls — each invocation is
/// independent. Session state is persisted to disk via `SessionStore`.
/// Owner-assigned identity and fencing generation for a journaled turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JournalTurnReservation {
    pub provenance_id: u64,
    pub generation: u64,
}

/// Durable acknowledgement for one idempotent journal event.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct JournalAppendAck {
    pub event_id: String,
    pub sequence: u64,
}

/// Immutable graph-building inputs persisted with a checkpoint attempt.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalCheckpointSource {
    pub agent_name: String,
    pub agent_display_name: String,
    pub agent_vendor: String,
    pub change_hashes: Vec<Hash>,
    pub previous_provenance: Option<Hash>,
    pub plan_id: Option<String>,
    pub ledger_turn_number: u32,
}

/// Owner-persisted checkpoint frontier used to resume finalization.
#[derive(Clone, Debug, PartialEq)]
pub struct JournalCheckpointAttempt {
    pub provenance_id: u64,
    pub attempt_generation: u64,
    pub frozen_event_count: u64,
    pub source: JournalCheckpointSource,
    pub provenance_hash: Option<Hash>,
    pub session_turn: Option<SessionTurn>,
    pub manifest_hash: Option<Hash>,
}

/// Why an active turn was interrupted before checkpoint publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JournalStopCause {
    UserRequested,
    LeaseExpired,
    ProcessExited,
    HookFailure,
    SystemShutdown,
    Abandoned,
}

/// Persisted lifecycle state returned by the repository owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalTurnLifecycle {
    Running,
    Stopped {
        cause: JournalStopCause,
        observed_at: i64,
        last_event_seq: Option<u64>,
        resumable: bool,
    },
    Checkpointing,
    Completed,
    Abandoned {
        observed_at: i64,
        last_event_seq: Option<u64>,
    },
}

/// Current owner state for one external session turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournalTurnStatus {
    pub provenance_id: u64,
    pub generation: u64,
    pub lifecycle: JournalTurnLifecycle,
    /// The change hashes this turn's checkpoint claim explains — the
    /// durable record of what the turn recorded. A resumed session's
    /// fresh local state adopts these so its attestation knows what the
    /// session's earlier turns already covered (and can chain to them).
    /// Empty for a turn that never reached its checkpoint claim.
    pub checkpoint_change_hashes: Vec<Hash>,
    /// The provenance graph hash this turn published (`final_hash`) — the
    /// chain link a resumed round's checkpoint needs when its local ledger
    /// read (a remote sandbox's cache) holds no previous turn. `None` for
    /// a turn that never bound its graph.
    pub final_provenance_hash: Option<Hash>,
}

/// Committed provenance-journal boundary supplied by the CLI owner client.
pub trait ProvenanceJournalSink: Send + Sync {
    fn reserve_turn(
        &self,
        session_id: &str,
        turn_number: u32,
        now: i64,
    ) -> Result<JournalTurnReservation, String>;

    fn append(
        &self,
        reservation: JournalTurnReservation,
        envelopes: Vec<ProvenanceJournalEnvelope>,
        now: i64,
    ) -> Result<Vec<JournalAppendAck>, String>;

    fn prepare_checkpoint(
        &self,
        reservation: JournalTurnReservation,
        source: JournalCheckpointSource,
        now: i64,
    ) -> Result<JournalCheckpointAttempt, String>;

    fn load_frozen_envelopes(
        &self,
        checkpoint: &JournalCheckpointAttempt,
    ) -> Result<Vec<Vec<u8>>, String>;

    fn bind_checkpoint_hash(
        &self,
        checkpoint: &JournalCheckpointAttempt,
        hash: Hash,
        session_turn: SessionTurn,
        now: i64,
    ) -> Result<JournalCheckpointAttempt, String>;

    fn acknowledge_checkpoint(
        &self,
        checkpoint: &JournalCheckpointAttempt,
        manifest_hash: Hash,
        completed_at: i64,
    ) -> Result<(), String>;

    fn stop_turn(
        &self,
        session_id: &str,
        turn_number: u32,
        cause: JournalStopCause,
        resumable: bool,
        observed_at: i64,
    ) -> Result<Option<JournalTurnStatus>, String>;

    fn resume_turn(
        &self,
        session_id: &str,
        turn_number: u32,
        now: i64,
    ) -> Result<Option<JournalTurnStatus>, String>;

    fn abandon_turn(
        &self,
        session_id: &str,
        turn_number: u32,
        observed_at: i64,
    ) -> Result<Option<JournalTurnStatus>, String>;

    fn turn_status(
        &self,
        session_id: &str,
        turn_number: u32,
    ) -> Result<Option<JournalTurnStatus>, String>;
}

pub struct TurnOrchestrator {
    /// Path to the repository root (where `.atomic/` lives).
    pub(crate) repo_root: PathBuf,

    /// Persistent session state storage.
    pub(crate) session_store: SessionStore,

    /// File change detection backend.
    pub(crate) watcher: Box<dyn FileWatcher>,

    /// Agent registry key (e.g., "claude-code", "gemini-cli").
    ///
    /// Set by the CLI hook handler so that sessions created by this
    /// orchestrator get the correct agent name instead of "unknown".
    pub(crate) agent_name: String,

    /// Human-readable agent display name (e.g., "Claude Code").
    pub(crate) agent_display_name: String,

    /// Delegated agent identity to sign recorded turns as, if one is in
    /// force for this hook invocation.
    ///
    /// Resolved by the CLI hook handler from the env var / global setting /
    /// active server profile chain, and passed as plain data — the
    /// orchestrator never reads config itself. `None` keeps the plus-tag
    /// fallback, which is the behavior from before agent identities existed.
    pub(crate) agent_identity: Option<String>,

    /// Managed-run context when a governing lifecycle covers this hook;
    /// `None` for direct agent usage (behavior unchanged).
    pub(crate) managed_run: Option<ManagedRunContext>,

    /// Refusal produced by the CLI's shared working-copy guard for this exact
    /// turn/session boundary. This is independent of managed-run ownership so
    /// unmanaged agent endings fail closed through the same durable path.
    pub(crate) boundary_refusal: Option<IncompleteSession>,

    /// Required committed journal sink for mutable provenance. Legacy JSON is
    /// accepted only as a one-time import before the next hook event.
    pub(crate) journal_sink: Option<Arc<dyn ProvenanceJournalSink>>,

    /// Set when the embedding process already holds the turn publication
    /// lock (CLI hooks acquire it before the boundary guard). The
    /// orchestrator must not re-acquire it — fs2 locks are per file
    /// descriptor, so a second open in the same process deadlocks on
    /// itself.
    pub(crate) publication_lock_held: bool,

    /// Embedding CLI coordinates a newly selected session view with its Git
    /// shim before any turn-start baseline can be observed.
    session_view_coordinator: Option<SessionViewCoordinator>,
}

type SessionViewCoordinator = fn(&Path, &str) -> Result<(), String>;

impl TurnOrchestrator {
    /// Create a new orchestrator for the given repository.
    ///
    /// Opens the session store at `.atomic/sessions/` and creates a file
    /// watcher (Watchman if available, fallback otherwise).
    ///
    /// # Arguments
    ///
    /// * `repo_root` — Path to the repository root (where `.atomic/` lives)
    ///
    /// # Errors
    ///
    /// Returns an error if the session store directory cannot be created
    /// or if the file watcher fails to initialize.
    pub async fn new(repo_root: impl Into<PathBuf>) -> AgentResult<Self> {
        let repo_root = repo_root.into();

        // Sessions must live in the canonical `.atomic`, not a sandbox's
        // throwaway one — `lifecycle end` harvests run stamps from the
        // canonical session store. Same directory for a normal repository.
        let session_store = match atomic_repository::Repository::canonical_dot_dir(&repo_root) {
            Ok(dot_dir) => SessionStore::new(dot_dir.join("sessions"))?,
            Err(_) => SessionStore::for_repo(&repo_root)?,
        };

        let watcher_config = WatcherConfig::new(&repo_root);
        let watcher = watcher::create_watcher(watcher_config).await?;

        Ok(Self {
            repo_root,
            session_store,
            watcher,
            agent_name: "unknown".to_string(),
            agent_display_name: "Unknown Agent".to_string(),
            agent_identity: None,
            managed_run: None,
            boundary_refusal: None,
            journal_sink: None,
            publication_lock_held: false,
            session_view_coordinator: None,
        })
    }

    /// Create an orchestrator with an explicit watcher (for testing).
    ///
    /// This allows injecting a mock or custom watcher instead of using
    /// the auto-detected one.
    pub fn with_watcher(
        repo_root: impl Into<PathBuf>,
        session_store: SessionStore,
        watcher: Box<dyn FileWatcher>,
    ) -> Self {
        Self {
            repo_root: repo_root.into(),
            session_store,
            watcher,
            agent_name: "unknown".to_string(),
            agent_display_name: "Unknown Agent".to_string(),
            agent_identity: None,
            managed_run: None,
            boundary_refusal: None,
            journal_sink: None,
            publication_lock_held: false,
            session_view_coordinator: None,
        }
    }

    /// Set the agent identity for sessions created by this orchestrator.
    ///
    /// Called by the CLI hook handler after construction, before dispatching
    /// events. This ensures new sessions get the correct agent name
    /// (e.g., "claude-code" / "Claude Code") instead of "unknown".
    pub fn set_agent(&mut self, name: impl Into<String>, display_name: impl Into<String>) {
        self.agent_name = name.into();
        self.agent_display_name = display_name.into();
    }

    /// Set the delegated agent identity that recorded turns sign as.
    ///
    /// Called by the CLI hook handler after construction with the name
    /// resolved from the selection chain (`ATOMIC_AGENT_IDENTITY` env var,
    /// else the global `agent_identity` setting, else the active server
    /// profile's binding). `None` — the default — keeps the plus-tag
    /// fallback. The name crosses as plain data; resolution errors were
    /// already handled upstream and degrade to `None`.
    pub fn set_agent_identity(&mut self, identity: Option<String>) {
        self.agent_identity = identity;
    }

    /// Attach the managed-run context for this hook invocation
    /// (see [`ManagedRunContext`]).
    pub fn set_managed_run(&mut self, context: ManagedRunContext) {
        self.managed_run = Some(context);
    }

    /// Supply a WIP-backed refusal from the CLI's shared boundary guard.
    ///
    /// Turn/session handlers consume this before watcher, status, alignment,
    /// recording, provenance, or attestation work.
    pub fn set_boundary_refusal(&mut self, refusal: IncompleteSession) {
        self.boundary_refusal = Some(refusal);
    }

    /// Route provenance mutations through a committed repository owner.
    pub fn set_journal_sink(&mut self, sink: Arc<dyn ProvenanceJournalSink>) {
        self.journal_sink = Some(sink);
    }

    /// Coordinate shim state after selecting a session view, before tools
    /// or turn-start observation. Native library callers need no coordinator.
    pub fn set_session_view_coordinator(&mut self, coordinate: SessionViewCoordinator) {
        self.session_view_coordinator = Some(coordinate);
    }

    fn coordinate_session_view(&self, view: &str) -> AgentResult<()> {
        if let Some(coordinate) = self.session_view_coordinator {
            coordinate(&self.repo_root, view).map_err(crate::error::AgentError::Internal)?;
        }
        Ok(())
    }

    /// Record that the embedding process already holds the turn
    /// publication lock (see [`Self::set_journal_sink`] callers in the CLI).
    pub fn set_publication_lock_held(&mut self) {
        self.publication_lock_held = true;
    }

    /// The view declared by the governing managed run, if any.
    pub(crate) fn managed_view(&self) -> Option<&str> {
        self.managed_run.as_ref().and_then(|m| m.view.as_deref())
    }

    /// The stamp to write onto sessions born under the managed run.
    pub(crate) fn managed_stamp(&self) -> Option<ManagedRunStamp> {
        self.managed_run.as_ref().map(|m| m.stamp.clone())
    }

    /// Persist and surface a CLI boundary refusal before any working-copy
    /// interpretation or mutation runs. Existing incomplete state is the first
    /// writer and remains authoritative across duplicate hooks and crash retry.
    pub(crate) fn persist_boundary_incomplete(
        &self,
        session_id: &str,
    ) -> AgentResult<Option<DispatchResult>> {
        let existing = self.session_store.load(session_id)?;
        let stored = existing
            .as_ref()
            .and_then(|session| session.incomplete())
            .cloned();
        let Some(candidate) = stored.or_else(|| self.boundary_refusal.clone()) else {
            return Ok(None);
        };

        let mut session = existing.unwrap_or_else(|| {
            let mut session =
                AgentSession::new(session_id, &self.agent_name, &self.agent_display_name);
            if let Some(managed) = &self.managed_run {
                session.managed_run = Some(managed.stamp.clone());
                if let Some(view) = &managed.view {
                    session.view_name = view.clone();
                }
            }
            session
        });

        let persisted = session.mark_incomplete(candidate).clone();
        // The mutable JSON runtime state is the crash-safe minimum. Save it
        // before attempting the repository index so a storage-open failure can
        // never let the boundary continue or erase the refusal.
        self.session_store.save(&session)?;

        let indexed =
            match atomic_repository::Repository::open_existing(&self.repo_root).and_then(|repo| {
                repo.mark_session_incomplete(
                    session_id,
                    Some(session.view_name.clone()),
                    session.parent_view.clone(),
                    &persisted,
                )
            }) {
                Ok(indexed) => indexed,
                Err(error) => {
                    log::warn!(
                    "Could not index incomplete agent session {}: {}; JSON refusal remains durable",
                    session_id,
                    error,
                );
                    persisted
                }
            };

        if session.incomplete() != Some(&indexed) {
            session.status = SessionStatus::Incomplete(indexed.clone());
            self.session_store.save(&session)?;
        }

        Ok(Some(
            DispatchResult::new(session_id, session.phase)
                .with_view(&session.view_name)
                .with_incomplete(indexed),
        ))
    }

    /// Returns the repository root path.
    pub fn repo_root(&self) -> &Path {
        &self.repo_root
    }

    /// Returns a reference to the session store.
    pub fn session_store(&self) -> &SessionStore {
        &self.session_store
    }

    // ── CB-12A turn-boundary persistence ──────────────────────────

    /// Persist a recorded (ContentChanges) turn outcome in the session
    /// ledger, with the durable boundary pair when both sides were captured.
    pub(crate) fn persist_content_turn_outcome(
        &self,
        session: &mut AgentSession,
        outcome: &TurnRecordOutcome,
        boundary_end: Option<TurnBoundary>,
    ) {
        let entry = TurnOutcomeEntry {
            turn: outcome.turn_number,
            outcome: ManagedTurnOutcome::ContentChanges {
                durable: vec![outcome.hash],
                snapshot: None,
            },
            boundary_start: session.boundary_start.clone(),
            boundary_end,
        };
        session.record_turn_outcome(entry);
        session.clear_boundary_start();
    }

    /// Persist a classified (git-only or observation-only) turn outcome and
    /// surface its durable incomplete refusal, if any.
    ///
    /// The first durable incomplete outcome remains authoritative: an
    /// existing refusal is never overwritten by a later classification.
    pub(crate) fn persist_classified_turn(
        &self,
        session: &mut AgentSession,
        classified: &ClassifiedTurn,
    ) {
        let entry = TurnOutcomeEntry {
            turn: classified.turn(),
            outcome: classified.outcome.clone(),
            boundary_start: classified.boundary_start.clone(),
            boundary_end: classified.boundary_end.clone(),
        };
        session.record_turn_outcome(entry);
        session.clear_boundary_start();

        let Some(incomplete) = classified.incomplete.as_ref() else {
            return;
        };
        self.persist_incomplete_refusal(session, incomplete);
    }

    /// Durably persist one incomplete refusal on the session (first writer
    /// wins) and index it in the repository session ledger (review R3: the
    /// JSON refusal is the crash-safe minimum; the index is best-effort).
    /// Returns the authoritative persisted refusal.
    pub(crate) fn persist_incomplete_refusal(
        &self,
        session: &mut AgentSession,
        incomplete: &IncompleteSession,
    ) -> IncompleteSession {
        let persisted = session.mark_incomplete(incomplete.clone()).clone();
        match atomic_repository::Repository::open_existing(&self.repo_root).and_then(|repo| {
            repo.mark_session_incomplete(
                &session.session_id,
                Some(session.view_name.clone()),
                session.parent_view.clone(),
                &persisted,
            )
        }) {
            Ok(indexed) => {
                if session.incomplete() != Some(&indexed) {
                    session.status = SessionStatus::Incomplete(indexed);
                }
            }
            Err(error) => {
                log::warn!(
                    "Could not index incomplete agent session {}: {}; \
                     JSON refusal remains durable",
                    session.session_id,
                    error
                );
            }
        }
        session.incomplete().cloned().unwrap_or(persisted)
    }

    // ── Main dispatch ──────────────────────────────────────────────

    /// Dispatch a turn event through the orchestrator.
    ///
    /// This is the main entry point called by the CLI hook handler. It:
    /// 1. Routes the event to the appropriate handler based on `event_type`
    /// 2. Loads or creates the session state
    /// 3. Runs the state machine transition
    /// 4. Executes any actions (begin/end turn, record change)
    /// 5. Saves the updated session state
    /// 6. Returns a `DispatchResult` with any data to send back to the agent
    ///
    /// # Arguments
    ///
    /// * `event` — The normalized event from the agent hook
    ///
    /// # Errors
    ///
    /// Most errors are non-fatal — the orchestrator logs warnings and
    /// continues. Fatal errors (session store IO failure, etc.) are propagated.
    pub async fn dispatch(&mut self, event: TurnEvent) -> AgentResult<DispatchResult> {
        match event.event_type {
            HookType::SessionStart => self.handle_session_start(event).await,
            HookType::TurnStart => self.handle_turn_start(event).await,
            HookType::TurnEnd => self.handle_turn_end(event).await,
            HookType::SessionEnd => self.handle_session_end(event).await,
            HookType::PreToolUse | HookType::PostToolUse => self.handle_tool_use(event).await,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Free functions
// ═══════════════════════════════════════════════════════════════════════

/// Infer vendor from the agent registry name.
///
/// The model comes from the agent's hook payload (e.g., SessionStart sends
/// `"model": "claude-sonnet-4-5-20250929"`). We don't guess the model —
/// only the vendor, which is deterministic from the agent name.
pub(crate) fn vendor_from_agent_name(agent_name: &str) -> &'static str {
    match agent_name {
        "claude-code" => "anthropic",
        "cline" => "unknown", // Cline supports multiple providers; real vendor comes from hook payload
        "copilot" => "github",
        "cursor" => "unknown", // Cursor supports multiple providers; real vendor is inferred from model
        "gemini-cli" => "google",
        "agy" => "google",
        "codex" => "openai",
        "kiro" => "amazon-bedrock",
        "opencode" => "openai",
        "grok" => "xai",
        _ => "unknown",
    }
}

/// Truncate a string to `max_len` bytes, breaking at a word boundary where
/// possible and appending `"..."`.  Mirrors the same helper in sibling modules.
pub(crate) fn truncate_prompt(prompt: &str, max_len: usize) -> String {
    let trimmed = prompt.trim();
    if trimmed.len() <= max_len {
        return trimmed.to_string();
    }

    // Try to break at a word boundary in the first `max_len - 3` bytes.
    let truncated = &trimmed[..max_len.saturating_sub(3)];
    if let Some(last_space) = truncated.rfind(' ') {
        if last_space > max_len / 2 {
            return format!("{}...", &truncated[..last_space]);
        }
    }

    format!("{}...", truncated)
}

impl TurnOrchestrator {
    /// Fast check for working copy changes.
    ///
    /// Uses `StatusOptions::fast()` so turn-end recording sees both tracked
    /// changes and untracked files created by the agent. This intentionally
    /// includes the untracked filesystem walk: if we ignore untracked files
    /// here, a turn that only creates new files exits before `record_turn()`
    /// can auto-add and record them with provenance.
    pub(crate) fn has_working_copy_changes(&self) -> bool {
        let repo = match atomic_repository::Repository::open_readonly(&self.repo_root) {
            Ok(r) => r,
            Err(_) => return true, // can't check — assume changes
        };

        let working_copy = match repo.require_working_copy_id() {
            Ok(working_copy) => working_copy,
            Err(_) => return true, // can't validate identity — assume changes
        };
        let opts = atomic_repository::status::StatusOptions::fast().with_untracked(true);
        match repo.status(working_copy, opts) {
            Ok(status) => !status.is_clean() || status.has_untracked(),
            Err(_) => true, // can't check — assume changes
        }
    }

    /// Fast gate that also admits Git-only turns (CB-12A, RFC §10.2).
    ///
    /// A clean worktree is NOT an empty turn: if the Git checkpoint moved
    /// since the turn-start baseline, the turn must reach `record_turn()` so
    /// it is classified as `RepositoryOperations` instead of being silently
    /// skipped. Pure observation-only turns (checkpoint equal) stay skipped.
    pub(crate) fn has_working_copy_or_git_changes(&self, session_id: &str) -> bool {
        self.has_working_copy_changes() || self.has_git_checkpoint_moved(session_id)
    }

    /// Whether the Git checkpoint moved since the turn-start baseline
    /// (observation only — never reconciles). Unknown states report as
    /// moved so the record path classifies the gap explicitly.
    pub(crate) fn has_git_checkpoint_moved(&self, session_id: &str) -> bool {
        // A repository without Git has no checkpoint to move; clean turns
        // there keep the plain read-only/retry semantics.
        if !self.repo_root.join(".git").exists() {
            return false;
        }
        // Working copy is clean. Compare the Git checkpoint against the
        // turn-start baseline (observation only — never reconciles).
        let Some(session) = self.session_store.load(session_id).ok().flatten() else {
            return true;
        };
        let Some(baseline) = session.boundary_start.as_ref().and_then(|b| b.git.as_ref()) else {
            // No baseline to compare (observation gap): let the record path
            // classify and record the gap explicitly rather than claim
            // observation-only without evidence.
            return true;
        };
        let git = match atomic_repository::observe_git_metadata(&self.repo_root) {
            Ok(observation) => crate::record::git_checkpoint(&observation.token()),
            Err(_) => return true, // can't check — assume the turn needs classification
        };
        &git != baseline
    }
}

impl std::fmt::Debug for TurnOrchestrator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnOrchestrator")
            .field("repo_root", &self.repo_root)
            .field("session_store", &self.session_store)
            .field("watcher_active", &self.watcher.is_active())
            .finish()
    }
}
