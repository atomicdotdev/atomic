//! Shared recorded-source review AST, generation and pure report projections.
//! CLI and service callers use this implementation; generation never approves work.

mod analysis;
mod collision;
mod error;
pub mod graph;
pub mod html;
mod impact;
pub mod incremental;
pub mod legacy_job;
mod metric_output;
mod presentation;
mod risk;
mod risk_facts;
mod terminal;
mod view_comparison;
mod view_snapshot;
mod visuals;
pub mod workflow;

pub use atomic_canonical::{review_finding::AnalysisReport, review_graph::ReviewGraph};
pub use error::{ReviewError, ReviewResult};
pub use incremental::{
    ChangeInspection, DependencyReference, Selection, TurnInspection, ViewInspection,
};
pub use incremental::{IncrementalArgs as ReviewRequest, IncrementalReport as ReviewReport};
pub use view_comparison::{
    ComparedCriterion, ComparedFile, Conformance, Declaration, GovernanceChange, IntentScope,
    ScopedIntent, TaskEvidence, ViewComparison, ViewPin,
};

pub const REPORT_SCHEMA: &str = "atomic.review.report.v1";
