//! InsightsService handlers — a view's workflow as numbers.
//!
//! The reports come from `atomic-insights`, the one implementation of them.
//! This file is the service's two halves: the answers, built from a
//! [`InsightsModel`] and a request ([`usage_response`] and its siblings), and
//! the local daemon's way of getting that model (resolve the repository,
//! build the view's model in memory). A hosted server reaches its
//! repositories and authorizes its callers differently, then gives the same
//! answer functions its model — which is what makes the methods BOTH.
//!
//! The report messages mirror `atomic-insights`'s reports field for field
//! and are filled from them through serde; `tests/insights_service_test.rs`
//! checks that nothing a report says is lost on the way.

use std::collections::BTreeSet;
use std::sync::Arc;

use atomic_insights::model::InsightsModel;
use atomic_insights::overview::{overview, RepositoryNumbers, RepositoryPart};
use atomic_insights::read_model::{build_model, build_model_all_views, BuildError};
use atomic_insights::session::{session_graphs, session_provenance, SessionError};
use atomic_insights::usage::Window;
use chrono::NaiveDate;
use tonic::{Request, Response, Status};

use crate::atomic::*;

use super::sandbox_grants::view_ref_id;
use super::state::{domain_status, repository_error, DaemonState};

/// The date format a window's ends are written in.
const DAY_FORMAT: &str = "%Y-%m-%d";
/// The most repositories one overview may name.
pub const MAX_OVERVIEW_REPOSITORIES: usize = 200;

/// The methods of this service, as an endpoint advertises them.
pub const METHODS: &[&str] = &[
    "GetUsageInsights",
    "ListIntentInsights",
    "GetIntentInsights",
    "ListOutcomeInsights",
    "GetOverviewInsights",
    "ListSessionProvenanceInsights",
];

fn day(name: &str, value: Option<&str>) -> Result<Option<NaiveDate>, Status> {
    value
        .map(|raw| {
            NaiveDate::parse_from_str(raw, DAY_FORMAT).map_err(|_| {
                domain_status(
                    ErrorCode::InvalidArgument,
                    format!("invalid `{name}`: expected YYYY-MM-DD, got '{raw}'"),
                )
            })
        })
        .transpose()
}

/// The days a request asks about; an omitted window is unbounded.
pub fn window_of(window: Option<&InsightsWindow>) -> Result<Window, Status> {
    let parsed = Window {
        from: day("from", window.and_then(|w| w.from.as_deref()))?,
        to: day("to", window.and_then(|w| w.to.as_deref()))?,
    };
    match (parsed.from, parsed.to) {
        (Some(from), Some(to)) if from > to => Err(domain_status(
            ErrorCode::InvalidArgument,
            format!("invalid range: `from` ({from}) is after `to` ({to})"),
        )),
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
            .ok_or_else(|| domain_status(ErrorCode::NotFound, "unknown view id"))?,
        None => {
            return Err(domain_status(
                ErrorCode::InvalidArgument,
                "a view must be named or given by id",
            ))
        }
    };
    if !requested.view_id.is_empty() && requested.view_id != view_ref_id(&name) {
        return Err(domain_status(
            ErrorCode::InvalidArgument,
            "view name and id disagree",
        ));
    }
    Ok(Some(name))
}

/// A report as its message. The two have the same fields; anything that
/// does not fit is this code's fault, not the caller's.
fn typed<T: serde::Serialize, M: serde::de::DeserializeOwned>(report: &T) -> Result<M, Status> {
    serde_json::to_value(report)
        .and_then(serde_json::from_value)
        .map_err(|error| {
            domain_status(
                ErrorCode::Internal,
                format!("report does not fit its message: {error}"),
            )
        })
}

fn derive_error(error: impl std::fmt::Display) -> Status {
    domain_status(
        ErrorCode::Internal,
        format!("failed to derive workflow: {error}"),
    )
}

pub fn usage_response(
    model: &InsightsModel,
    request: &GetUsageInsightsRequest,
) -> Result<GetUsageInsightsResponse, Status> {
    let window = window_of(request.window.as_ref())?;
    let usage = model.usage(window).map_err(derive_error)?;
    Ok(GetUsageInsightsResponse {
        report: Some(typed(&usage)?),
    })
}

/// The most intents one page holds when the caller names no budget.
pub const DEFAULT_PAGE_INTENTS: usize = 500;
/// The most provenance nodes one page holds when the caller names no budget.
pub const DEFAULT_PAGE_NODES: usize = 1000;
/// The most bytes of intents one page holds (unless a single intent is
/// larger): half of what a message may be, so the page fits whatever else
/// the response carries.
pub const MAX_PAGE_BYTES: usize = 2 * 1024 * 1024;

/// One page of a list.
struct Page<T> {
    items: Vec<T>,
    /// Where the next page starts, when there is one.
    next: Option<PageCursor>,
    /// A digest of the whole list the page was cut from.
    list_id: Vec<u8>,
}

/// One page of `all`, starting where `cursor` says: as many as `budget`
/// allows, at most [`MAX_PAGE_BYTES`] unless a single item is larger, always
/// at least one. With it, a digest of the whole list: pages cut from
/// different lists carry different digests.
fn page<T: prost::Message>(
    all: Vec<T>,
    cursor: Option<&PageCursor>,
    budget: Option<&PageBudget>,
    default_items: usize,
) -> Result<Page<T>, Status> {
    // `seq` selects the item, as the contract's cursor says; these items
    // never span pages, so `offset` stays zero.
    let start = cursor.map_or(0, |cursor| cursor.seq);
    let total = all.len() as u64;
    if start > total || cursor.is_some_and(|cursor| cursor.offset != 0) {
        return Err(domain_status(
            ErrorCode::InvalidArgument,
            format!("cursor does not point into this list of {total}"),
        ));
    }
    let max_items = budget
        .and_then(|budget| budget.max_items)
        .map(|items| items as usize)
        .filter(|items| *items > 0)
        .unwrap_or(default_items);
    let max_bytes = budget
        .and_then(|budget| budget.max_bytes)
        .map(|bytes| bytes as usize)
        .filter(|bytes| *bytes > 0)
        .map_or(MAX_PAGE_BYTES, |bytes| bytes.min(MAX_PAGE_BYTES));

    let mut digest = blake3::Hasher::new();
    let mut items = Vec::new();
    let mut bytes = 0;
    let mut open = true;
    for (index, item) in all.into_iter().enumerate() {
        let encoded = item.encode_length_delimited_to_vec();
        digest.update(&encoded);
        if (index as u64) < start || !open {
            continue;
        }
        if !items.is_empty() && (items.len() >= max_items || bytes + encoded.len() > max_bytes) {
            open = false;
            continue;
        }
        bytes += encoded.len();
        items.push(item);
    }
    let end = start + items.len() as u64;
    let next = (end < total).then_some(PageCursor {
        seq: end,
        offset: 0,
    });
    Ok(Page {
        items,
        next,
        list_id: digest.finalize().as_bytes().to_vec(),
    })
}

pub fn intents_response(
    model: &InsightsModel,
    request: &ListIntentInsightsRequest,
) -> Result<ListIntentInsightsResponse, Status> {
    let period = window_of(request.window.as_ref())?;
    let status = request
        .status
        .as_deref()
        .filter(|status| !status.is_empty() && *status != "all");
    let outcome = request.outcome.as_deref().filter(|id| !id.is_empty());
    let intents = model
        .intents_where(status, outcome, period)
        .map_err(derive_error)?;
    let first_page = request.cursor.as_ref().is_none_or(|cursor| cursor.seq == 0);
    let Page {
        items: intents,
        next: next_cursor,
        list_id,
    } = page(
        typed::<_, Vec<InsightsIntentSummary>>(&intents)?,
        request.cursor.as_ref(),
        request.budget.as_ref(),
        DEFAULT_PAGE_INTENTS,
    )?;
    Ok(ListIntentInsightsResponse {
        view: model.view().to_string(),
        intents,
        next_cursor,
        list_id,
        // The files that could not be read belong to the list as a whole.
        unreadable: if first_page {
            typed(&model.unreadable_intents())?
        } else {
            Vec::new()
        },
    })
}

pub fn intent_response(
    model: &InsightsModel,
    request: &GetIntentInsightsRequest,
) -> Result<GetIntentInsightsResponse, Status> {
    let period = window_of(request.window.as_ref())?;
    let intent = model
        .intent_in(&request.intent, period)
        .map_err(derive_error)?
        .ok_or_else(|| {
            domain_status(
                ErrorCode::NotFound,
                format!("intent not found: {}", request.intent),
            )
        })?;
    Ok(GetIntentInsightsResponse {
        view: model.view().to_string(),
        intent: Some(typed(&intent)?),
    })
}

/// What one session did for an intent, node by node. `repo` is read for the
/// provenance graphs of the changes the session's turns produced; the model
/// says which changes those are, so the list covers the same turns the
/// intent's own session row counts.
pub fn session_provenance_response(
    repo: &atomic_repository::Repository,
    model: &InsightsModel,
    request: &ListSessionProvenanceInsightsRequest,
) -> Result<ListSessionProvenanceInsightsResponse, Status> {
    if request.intent.is_empty() || request.session.is_empty() {
        return Err(domain_status(
            ErrorCode::InvalidArgument,
            "intent and session required",
        ));
    }
    let work = model
        .session_work(&request.intent, &request.session)
        .ok_or_else(|| {
            domain_status(
                ErrorCode::NotFound,
                format!(
                    "session {} not found on intent {}",
                    request.session, request.intent
                ),
            )
        })?;
    let read = session_graphs(repo, &work).map_err(|error| match error {
        SessionError::BadHash(_) => derive_error(error),
    })?;
    let report = session_provenance(&request.session, read);
    let Page {
        items: nodes,
        next: next_cursor,
        list_id,
    } = page(
        typed::<_, Vec<InsightsProvenanceNode>>(&report.nodes)?,
        request.cursor.as_ref(),
        request.budget.as_ref(),
        DEFAULT_PAGE_NODES,
    )?;
    Ok(ListSessionProvenanceInsightsResponse {
        view: model.view().to_string(),
        session: report.session,
        agent: report.agent,
        graphs: report.graphs,
        graphs_unavailable: report.graphs_unavailable,
        nodes,
        next_cursor,
        list_id,
    })
}

pub fn outcomes_response(
    model: &InsightsModel,
    request: &ListOutcomeInsightsRequest,
) -> Result<ListOutcomeInsightsResponse, Status> {
    let window = window_of(request.window.as_ref())?;
    let outcomes = model.outcomes(window).map_err(derive_error)?;
    Ok(ListOutcomeInsightsResponse {
        report: Some(typed(&outcomes)?),
    })
}

/// What an overview request names, checked: at most
/// [`MAX_OVERVIEW_REPOSITORIES`], each under a key of its own.
pub fn overview_sources(
    request: &GetOverviewInsightsRequest,
) -> Result<Vec<(&RepositoryRef, &str, &str)>, Status> {
    if request.repositories.len() > MAX_OVERVIEW_REPOSITORIES {
        return Err(domain_status(
            ErrorCode::InvalidArgument,
            format!("an overview names at most {MAX_OVERVIEW_REPOSITORIES} repositories"),
        ));
    }
    let mut keys = BTreeSet::new();
    let mut sources = Vec::with_capacity(request.repositories.len());
    for source in &request.repositories {
        let repository = source
            .repository
            .as_ref()
            .ok_or_else(|| domain_status(ErrorCode::InvalidArgument, "repository required"))?;
        if source.key.is_empty() || !keys.insert(source.key.as_str()) {
            return Err(domain_status(
                ErrorCode::InvalidArgument,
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
    model: &InsightsModel,
    window: Window,
) -> Result<RepositoryPart, Status> {
    Ok(RepositoryPart {
        key: key.to_string(),
        name: name.to_string(),
        view: model.view().to_string(),
        read: Some(RepositoryNumbers::of(model, window).map_err(derive_error)?),
    })
}

/// One repository of an overview that could not be read.
pub fn unavailable_part(key: &str, name: &str) -> RepositoryPart {
    RepositoryPart {
        key: key.to_string(),
        name: name.to_string(),
        view: String::new(),
        read: None,
    }
}

/// The overview of `parts`; `restricted` repositories were named but may
/// not be read by the caller.
pub fn overview_response(
    window: Window,
    parts: Vec<RepositoryPart>,
    restricted: u64,
) -> Result<GetOverviewInsightsResponse, Status> {
    let mut report = overview(window, parts).map_err(derive_error)?;
    report.restricted_repositories = restricted;
    Ok(GetOverviewInsightsResponse {
        overview: Some(typed(&report)?),
    })
}

/// How a build failure reads to a caller. Library errors can name local
/// paths; a local caller already knows them.
fn build_status(error: BuildError) -> Status {
    match error {
        BuildError::ViewNotFound(view) => {
            domain_status(ErrorCode::NotFound, format!("view not found: {view}"))
        }
        BuildError::Repository(reason) => domain_status(
            ErrorCode::Repository,
            format!("failed to read the view's workflow: {reason}"),
        ),
        BuildError::Model(error) => derive_error(error),
    }
}

/// The local daemon's InsightsService.
pub struct InsightsImpl {
    pub state: Arc<DaemonState>,
}

impl InsightsImpl {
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
    ) -> Result<InsightsModel, Status> {
        self.answer(
            method,
            repository,
            view,
            include_inherited,
            all_views,
            |_, model| Ok(model),
        )
        .await
    }

    /// An answer that needs the repository beside the view's model: both are
    /// read in one place, and `answer` gets them together.
    async fn answer<T: Send + 'static>(
        &self,
        method: &'static str,
        repository: Option<&RepositoryRef>,
        view: Option<ViewRef>,
        include_inherited: bool,
        all_views: bool,
        answer: impl FnOnce(&atomic_repository::Repository, InsightsModel) -> Result<T, Status>
            + Send
            + 'static,
    ) -> Result<T, Status> {
        let reference = repository
            .ok_or_else(|| domain_status(ErrorCode::InvalidArgument, "repository required"))?;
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
            let model = if all_views {
                build_model_all_views(&repo, &view)
            } else {
                build_model(&repo, &view, include_inherited)
            }
            .map_err(build_status)?;
            answer(&repo, model)
        })
        .await
        .map_err(|e| domain_status(ErrorCode::Internal, e.to_string()))?
    }
}

#[tonic::async_trait]
impl insights_service_server::InsightsService for InsightsImpl {
    async fn get_usage_insights(
        &self,
        request: Request<GetUsageInsightsRequest>,
    ) -> Result<Response<GetUsageInsightsResponse>, Status> {
        let request = request.into_inner();
        // A bad window is the caller's to fix before any repository is opened.
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "GetUsageInsights",
                request.repository.as_ref(),
                request.view.clone(),
                request.include_inherited,
                false,
            )
            .await?;
        Ok(Response::new(usage_response(&model, &request)?))
    }

    async fn list_intent_insights(
        &self,
        request: Request<ListIntentInsightsRequest>,
    ) -> Result<Response<ListIntentInsightsResponse>, Status> {
        let request = request.into_inner();
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "ListIntentInsights",
                request.repository.as_ref(),
                request.view.clone(),
                false,
                request.all_views,
            )
            .await?;
        Ok(Response::new(intents_response(&model, &request)?))
    }

    async fn get_intent_insights(
        &self,
        request: Request<GetIntentInsightsRequest>,
    ) -> Result<Response<GetIntentInsightsResponse>, Status> {
        let request = request.into_inner();
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "GetIntentInsights",
                request.repository.as_ref(),
                request.view.clone(),
                false,
                request.all_views,
            )
            .await?;
        Ok(Response::new(intent_response(&model, &request)?))
    }

    async fn list_session_provenance_insights(
        &self,
        request: Request<ListSessionProvenanceInsightsRequest>,
    ) -> Result<Response<ListSessionProvenanceInsightsResponse>, Status> {
        let request = request.into_inner();
        let (repository, view, all_views) = (
            request.repository.clone(),
            request.view.clone(),
            request.all_views,
        );
        let response = self
            .answer(
                "ListSessionProvenanceInsights",
                repository.as_ref(),
                view,
                false,
                all_views,
                move |repo, model| session_provenance_response(repo, &model, &request),
            )
            .await?;
        Ok(Response::new(response))
    }

    async fn list_outcome_insights(
        &self,
        request: Request<ListOutcomeInsightsRequest>,
    ) -> Result<Response<ListOutcomeInsightsResponse>, Status> {
        let request = request.into_inner();
        window_of(request.window.as_ref())?;
        let model = self
            .model(
                "ListOutcomeInsights",
                request.repository.as_ref(),
                request.view.clone(),
                false,
                request.all_views,
            )
            .await?;
        Ok(Response::new(outcomes_response(&model, &request)?))
    }

    async fn get_overview_insights(
        &self,
        request: Request<GetOverviewInsightsRequest>,
    ) -> Result<Response<GetOverviewInsightsResponse>, Status> {
        let request = request.into_inner();
        let window = window_of(request.window.as_ref())?;
        let mut parts = Vec::new();
        for (repository, key, name) in overview_sources(&request)? {
            // Across views, as an overview reads: work not
            // yet in the default view shows its real state.
            let part = match self
                .model("GetOverviewInsights", Some(repository), None, false, true)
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
