//! A view's workflow as numbers: its intents and where each stands, the
//! business outcomes they count under, reviews, and what the AI work cost.
//!
//! Everything is derived from a repository's graph: a view's vault files
//! (`.vault/**/*.md`: intents, goals, reviews) are tracked content, and
//! session turns are provenance graphs. [`read_model`] renders one view's
//! vault from the graph, rebuilds the derived knowledge graph from it and
//! reads one [`WorkflowSnapshot`](atomic_repository::WorkflowSnapshot);
//! [`model`] turns that snapshot into the reports in [`usage`], [`intents`],
//! [`outcomes`] and [`delivery`]; [`overview`] puts several repositories'
//! reports side by side and adds them up.
//! [`session`] lists what one agent session did for an intent, read from the
//! provenance graphs its turns were recorded as.
//!
//! This is the one implementation of those numbers. The local service and
//! the hosted server both call it, so the same repository gives the same
//! answers wherever it is asked.

pub mod delivery;
mod facts;
pub mod graph;
pub mod history;
pub mod intents;
pub mod latest;
pub mod model;
pub mod outcomes;
pub mod overview;
pub mod overview_outcome;
pub mod read_model;
pub mod reviews;
pub mod session;
pub mod usage;
pub mod vault_file;
