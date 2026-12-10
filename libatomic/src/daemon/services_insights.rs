//! WorkflowService handlers — a view's workflow as numbers.
//!
//! The reports come from `atomic-workflow`, the one implementation of them.
//! This file is the service's two halves: the answers, built from a
//! [`WorkflowModel`] and a request ([`usage_response`] and its siblings), and
//! the local daemon's way of getting that model (resolve the repository,
//! build the view's model in memory). A hosted server reaches its
//! repositories and authorizes its callers differently, then gives the same
//! answer functions its model — which is what makes the methods BOTH.
//!
//! The report messages mirror `atomic-workflow`'s reports field for field
//! and are filled from them through serde; `tests/workflow_service_test.rs`
//! checks that nothing a report says is lost on the way.

use std::collections::BTreeSet;
use std::sync::Arc;

use atomic_workflow::model::WorkflowModel;
use atomic_workflow::overview::{overview, ProjectNumbers, ProjectPart};
use atomic_workflow::read_model::{build_model, build_model_all_views, BuildError};
use atomic_workflow::usage::Window;
use chrono::NaiveDate;
use tonic::{Request, Response, Status};

use crate::atomic::*;

use super::sandbox_grants::view_ref_id;
use super::state::{repository_error, DaemonState};

/// The date format a window's ends are written in.
const DAY_FORMAT: &str = "%Y-%m-%d";
/// The most repositories one overview may name.
pub const MAX_OVERVIEW_REPOSITORIES: usize = 200;

/// The methods of this service, as an endpoint advertises them.
pub const METHODS: &[&str] = &[
    "GetWorkflowUsage",
    "ListWorkflowIntents",
    "GetWorkflowIntent",
    "ListWorkflowOutcomes",
    "GetWorkflowOverview",
];

fn day(name: &str, value: Option<&str>) -> Result<Option<NaiveDate>, Status> {
    value
        .map(|raw| {
            NaiveDate::parse_from_str(raw, DAY_FORMAT).map_err(|_| {
                Status::invalid_argument(format!(
                    "invalid `{name}`: expected YYYY-MM-DD, got '{raw}'"
                ))
            })
        })
        .transpose()
}

/// The days a request asks about; an omitted window is unbounded.
pub fn window_of(window: Option<&WorkflowWindow>) -> Result<Window, Status> {
    let parsed = Window {
        from: day("from", window.and_then(|w| w.from.as_deref()))?,
        to: day("to", window.and_then(|w| w.to.as_deref()))?,
    };
    match (parsed.from, parsed.to) {
        (Some(from), Some(to)) if from > to => Err(Status::invalid_argument(format!(
            "invalid range: `from` ({from}) is after `to` ({to})"
        ))),
        _ => Ok(parsed),
    }
}

/// The view a request names, by the contract's rule for a `ViewRef`: a name
/// and an id must agree, an id alone is looked up among the repository's
/// views (`views`), and a view that is named but unknown is an error, never
/// a fallback. `None` when the request names no view at all; the caller then
/// uses its own default.
pub fn requested_view(
    requested: Option<&ViewRef>,
    views: impl FnOnce() -> Result<Vec<String>, Status>,
) -> Result<Option<String>, Status> {
    let Some(requested) = requested else {
        return Ok(None);
    };
    let name = match requested.name.as_deref().filter(|name| !name.is_empty()) {
        Some(name) => name.to_string(),
        None if !requested.view_id.is_empty() => views()?
            .into_iter()
            .find(|name| view_ref_id(name) == requested.view_id)
            .ok_or_else(|| Status::not_found("unknown view id"))?,
        None => {
            return Err(Status::invalid_argument(
                "a view must be named or given by id",
            ))
        }
    };
    if !requested.view_id.is_empty() && requested.view_id != view_ref_id(&name) {
        return Err(Status::invalid_argument("view name and id disagree"));
    }
    Ok(Some(name))
}

/// A report as its message. The two have the same fields; anything that
/// does not fit is this code's fault, not the caller's.
fn typed<T: serde::Serialize, M: serde::de::DeserializeOwned>(report: &T) -> Result<M, Status> {
    serde_json::to_value(report)
        .and_then(serde_json::from_value)
        .map_err(|error| Status::internal(format!("report does not fit its message: {error}")))
}

fn derive_error(error: impl std::fmt::Display) -> Status {
    Status::internal(format!("failed to derive workflow: {error}"))
}

pub fn usage_response(
    model: &WorkflowModel,
    request: &GetWorkflowUsageRequest,
) -> Result<GetWorkflowUsageResponse, Status> {
    let window = window_of(request.window.as_ref())?;
    let usage = model.usage(window).map_err(derive_error)?;
    Ok(GetWorkflowUsageResponse {
        report: Some(typed(&usage)?),
    })
}

pub fn intents_response(
    model: &WorkflowModel,
    request: &ListWorkflowIntentsRequest,
) -> Result<ListWorkflowIntentsResponse, Status> {
    let period = window_of(request.window.as_ref())?;
    let status = request
        .status
        .as_deref()
        .filter(|status| !status.is_empty() && *status != "all");
    let outcome = request.outcome.as_deref().filter(|id| !id.is_empty());
    let intents = model
        .intents_where(status, outcome, period)
        .map_err(derive_error)?;
    Ok(ListWorkflowIntentsResponse {
        view: model.view().to_string(),
        intents: typed(&intents)?,
    })
}

pub fn intent_response(
    model: &WorkflowModel,
    request: &GetWorkflowIntentRequest,
) -> Result<GetWorkflowIntentResponse, Status> {
    let period = window_of(request.window.as_ref())?;
    let intent = model
        .intent_in(&request.intent, period)
        .map_err(derive_error)?
        .ok_or_else(|| Status::not_found(format!("intent not found: {}", request.intent)))?;
    Ok(GetWorkflowIntentResponse {
        view: model.view().to_string(),
        intent: Some(typed(&intent)?),
    })
}

pub fn outcomes_response(
    model: &WorkflowModel,
    request: &ListWorkflowOutcomesRequest,
) -> Result<ListWorkflowOutcomesResponse, Status> {
    let window = window_of(request.window.as_ref())?;
    let outcomes = model.outcomes(window).map_err(derive_error)?;
    Ok(ListWorkflowOutcomesResponse {
        report: Some(typed(&outcomes)?),
    })
}

/// What an overview request names, checked: at most
/// [`MAX_OVERVIEW_REPOSITORIES`], each under a key of its own.
pub fn overview_sources(
    request: &GetWorkflowOverviewRequest,
) -> Result<Vec<(&RepositoryRef, &str, &str)>, Status> {
    if request.repositories.len() > MAX_OVERVIEW_REPOSITORIES {
        return Err(Status::invalid_argument(format!(
            "an overview names at most {MAX_OVERVIEW_REPOSITORIES} repositories"
        )));
    }
    let mut keys = BTreeSet::new();
    let mut sources = Vec::with_capacity(request.repositories.len());
    for source in &request.repositories {
        let repository = source
            .repository
            .as_ref()
            .ok_or_else(|| Status::invalid_argument("repository required"))?;
        if source.key.is_empty() || !keys.insert(source.key.as_str()) {
            return Err(Status::invalid_argument(
                "each repository of an overview needs a key of its own",
            ));
        }
        let name = source
            .name
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(&source.key);
        sources.push((repository, source.key.as_str(), name));
    }
    Ok(sources)
}

/// One repository of an overview, read: its numbers inside `window`.
pub fn overview_part(
    key: &str,
    name: &str,
    model: &WorkflowModel,
    window: Window,
) -> Result<ProjectPart, Status> {
    Ok(ProjectPart {
        slug: key.to_string(),
        name: name.to_string(),
        view: model.view().to_string(),
        read: Some(ProjectNumbers::of(model, window).map_err(derive_error)?),
    })
}

/// One repository of an overview that could not be read.
pub fn unavailable_part(key: &str, name: &str) -> ProjectPart {
    ProjectPart {
        slug: key.to_string(),
        name: name.to_string(),
        view: String::new(),
        read: None,
    }
}

/// The overview of `parts`; `restricted` repositories were named but may
/// not be read by the caller.
pub fn overview_response(
    window: Window,
    parts: Vec<ProjectPart>,
    restricted: u64,
) -> Result<GetWorkflowOverviewResponse, Status> {
    let mut report = overview(window, parts).map_err(derive_error)?;
    report.restricted_projects = restricted;
    Ok(GetWorkflowOverviewResponse {
        overview: Some(typed(&report)?),
    })
}

/// How a build failure reads to a caller. Library errors can name local
/// paths; a local caller already knows them.
fn build_status(error: BuildError) -> Status {
    match error {
        BuildError::ViewNotFound(view) => Status::not_found(format!("view not found: {view}")),
        BuildError::Repository(reason) => {
            Status::internal(format!("failed to read the view's workflow: {reason}"))
        }
        BuildError::Model(error) => derive_error(error),
    }
}

/// The local daemon's WorkflowService.
pub struct WorkflowImpl {
    pub state: Arc<DaemonState>,
}

impl WorkflowImpl {
    /// The model of one view of a local repository, built in memory: nothing
    /// is written. A request that names no view gets the view the working
    /// copy is meant to be on.
    async fn model(
        &self,
        method: &'static str,
        repository: Option<&RepositoryRef>,
        view: Option<ViewRef>,
        include_inherited: bool,
        all_views: bool,
    ) -> Result<WorkflowModel, Status> {
        let reference =
            repository.ok_or_else(|| Status::invalid_argument("repository required"))?;
        let handle = self.state.resolve(reference)?;
        self.state.log_rpc(method, Some(&handle));
        tokio::task::spawn_blocking(move || {
            let repo = handle.repository_readonly()?;
            let named = requested_view(view.as_ref(), || {
                repo.list_views().map_err(repository_error)
            })?;
            let view = match named {
                Some(view) => view,
                None => {
                    let working_copy = repo.require_working_copy_id().map_err(repository_error)?;
                    repo.desired_view_name(working_copy)
                        .map_err(repository_error)?
                }
            };
            if all_views {
                build_model_all_views(&repo, &view)
            } else {
                build_model(&repo, &view, include_inherited)
            }
            .map_err(build_status)
        })
        .await
        .map_err(|e| Status::internal(e.to_string()))?
    }
}

#[tonic::async_trait]
impl workflow_service_server::WorkflowService for WorkflowImpl {
    async fn get_workflow_usage(
        &self,
        request: Request<GetWorkflowUsageRequest>,
    ) -> Result<Response<GetWorkflowUsageResponse>, Status> {
        let request = request.into_inner();
        // A bad window is the caller's to fix before any repository is opened.
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "GetWorkflowUsage",
                request.repository.as_ref(),
                request.view.clone(),
                request.include_inherited,
                false,
            )
            .await?;
        Ok(Response::new(usage_response(&model, &request)?))
    }

    async fn list_workflow_intents(
        &self,
        request: Request<ListWorkflowIntentsRequest>,
    ) -> Result<Response<ListWorkflowIntentsResponse>, Status> {
        let request = request.into_inner();
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "ListWorkflowIntents",
                request.repository.as_ref(),
                request.view.clone(),
                false,
                request.all_views,
            )
            .await?;
        Ok(Response::new(intents_response(&model, &request)?))
    }

    async fn get_workflow_intent(
        &self,
        request: Request<GetWorkflowIntentRequest>,
    ) -> Result<Response<GetWorkflowIntentResponse>, Status> {
        let request = request.into_inner();
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "GetWorkflowIntent",
                request.repository.as_ref(),
                request.view.clone(),
                false,
                request.all_views,
            )
            .await?;
        Ok(Response::new(intent_response(&model, &request)?))
    }

    async fn list_workflow_outcomes(
        &self,
        request: Request<ListWorkflowOutcomesRequest>,
    ) -> Result<Response<ListWorkflowOutcomesResponse>, Status> {
        let request = request.into_inner();
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "ListWorkflowOutcomes",
                request.repository.as_ref(),
                request.view.clone(),
                false,
                request.all_views,
            )
            .await?;
        Ok(Response::new(outcomes_response(&model, &request)?))
    }

    async fn get_workflow_overview(
        &self,
        request: Request<GetWorkflowOverviewRequest>,
    ) -> Result<Response<GetWorkflowOverviewResponse>, Status> {
        let request = request.into_inner();
        let window = window_of(request.window.as_ref())?;
        let mut parts = Vec::new();
        for (repository, key, name) in overview_sources(&request)? {
            // Across views, as the overview of a workspace reads: work not
            // yet in the default view shows its real state.
            let part = match self
                .model("GetWorkflowOverview", Some(repository), None, false, true)
                .await
            {
                Ok(model) => overview_part(key, name, &model, window)?,
                // A repository that cannot be read is listed as unavailable
                // and left out of the totals; the others still answer.
                Err(_) => unavailable_part(key, name),
            };
            parts.push(part);
        }
        Ok(Response::new(overview_response(window, parts, 0)?))
    }
}
