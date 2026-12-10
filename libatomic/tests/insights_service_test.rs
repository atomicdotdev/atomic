//! InsightsService through the local service: the reports a view gives, and
//! that asking for them writes nothing.

// `tonic::Status` is what the service returns; the tests hand it on as is.
#![allow(clippy::result_large_err)]

use std::path::Path;

use atomic_core::change::{AITool, AIVendor, Author, ChangeHeader, Provenance};
use atomic_repository::{
    IntentCreateOptions, IntentUpdateOptions, RecordOptions, Repository, TrackingOptions,
};
use chrono::{TimeZone, Utc};
use libatomic::{proto, LocalService};
use prost::Message;

fn track(repo: &Repository, dir: &Path) {
    let working_copy = repo.require_working_copy_id().unwrap();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            track(repo, &path);
        } else if let Ok(rel) = path.strip_prefix(repo.root()) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            let _ = repo.add(working_copy, &rel, TrackingOptions::default());
        }
    }
}

/// Record everything pending as one change dated the given day of November.
fn record(repo: &Repository, message: &str, day: u32, provenance: Option<Provenance>) {
    track(repo, &repo.vault_dir());
    let working_copy = repo.require_working_copy_id().unwrap();
    let header = ChangeHeader::builder()
        .message(message)
        .timestamp(Utc.with_ymd_and_hms(2026, 11, day, 9, 0, 0).unwrap())
        .author(Author::new("Dana", Some("dana@example.test")))
        .build();
    let options = match provenance {
        Some(p) => RecordOptions::new().add_provenance(p),
        None => RecordOptions::new(),
    };
    repo.record(working_copy, header, options).unwrap();
}

/// A repository with one intent in progress and one AI change that edits its
/// file ($1.25 on the 10th). Returns the intent's display key.
fn seeded(dir: &Path) -> String {
    let repo = Repository::init(dir).unwrap();
    repo.init_vault().unwrap();
    record(&repo, "Initialize vault", 9, None);
    let intent = repo
        .vault_intent_create(IntentCreateOptions {
            title: "Ship billing export".into(),
            priority: Some("high".into()),
            assignee: Some("dana".into()),
            labels: vec!["billing".into()],
            session_id: None,
            turn_id: None,
            kind: None,
        })
        .unwrap();
    repo.vault_intent_update(
        &intent.id,
        IntentUpdateOptions {
            status: Some("in_progress".into()),
            ..Default::default()
        },
    )
    .unwrap();
    let usage = Provenance::builder()
        .vendor(AIVendor::Anthropic)
        .model("model-a")
        .tool(AITool::cli("claude-code"))
        .request_id("req-1")
        .tokens(1000, 500)
        .cost_usd(1.25)
        .build();
    record(&repo, "Start the export", 10, Some(usage));
    intent.id
}

async fn call<Req: Message, Res: Message + Default>(
    service: &LocalService,
    method: &str,
    request: &Req,
) -> Result<Res, tonic::Status> {
    let bytes = service.call(method, &request.encode_to_vec()).await?;
    Ok(Res::decode(bytes.as_slice()).unwrap())
}

async fn resolve(service: &LocalService, path: &Path) -> proto::RepositoryRef {
    let request = proto::ResolveRepositoryRequest {
        path: path.display().to_string(),
    };
    call::<_, proto::ResolveRepositoryResponse>(
        service,
        "/atomic.DaemonService/ResolveRepository",
        &request,
    )
    .await
    .unwrap()
    .repository
    .unwrap()
}

fn november(day: u32) -> Option<proto::InsightsWindow> {
    let day = format!("2026-11-{day:02}");
    Some(proto::InsightsWindow {
        from: Some(day.clone()),
        to: Some(day),
    })
}

/// The id the contract gives a view name.
fn view_id(name: &str) -> Vec<u8> {
    blake3::hash(name.as_bytes()).as_bytes().to_vec()
}

#[tokio::test]
async fn a_view_s_usage_intents_and_outcomes_are_read_through_the_service() {
    let dir = tempfile::tempdir().unwrap();
    let key = seeded(dir.path());
    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);

    let usage: proto::GetInsightsUsageResponse = call(
        &service,
        "/atomic.InsightsService/GetInsightsUsage",
        &proto::GetInsightsUsageRequest {
            repository: repository.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let report = usage.report.unwrap();
    assert!(!report.view.is_empty(), "the view answered for is named");
    let total = report.total.unwrap();
    assert_eq!(total.cost_usd_micros, 1_250_000);
    assert_eq!(total.tokens.unwrap().input, 1000);

    // The window is honoured: nothing was spent the day before.
    let before: proto::GetInsightsUsageResponse = call(
        &service,
        "/atomic.InsightsService/GetInsightsUsage",
        &proto::GetInsightsUsageRequest {
            repository: repository.clone(),
            window: november(9),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let report = before.report.unwrap();
    assert_eq!(report.total.unwrap().cost_usd_micros, 0);
    assert_eq!(report.from.as_deref(), Some("2026-11-09"));

    let intents: proto::ListInsightsIntentsResponse = call(
        &service,
        "/atomic.InsightsService/ListInsightsIntents",
        &proto::ListInsightsIntentsRequest {
            repository: repository.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(intents.intents.len(), 1);
    let intent = &intents.intents[0];
    assert_eq!(intent.key, key);
    assert_eq!(intent.status, "in_progress");
    assert_eq!(intent.priority.as_deref(), Some("high"));
    // What was not recorded is absent, not an empty string.
    assert_eq!(intent.outcome, None);
    assert_eq!(intent.usage.as_ref().unwrap().cost_usd_micros, 1_250_000);

    let one: proto::GetInsightsIntentResponse = call(
        &service,
        "/atomic.InsightsService/GetInsightsIntent",
        &proto::GetInsightsIntentRequest {
            repository: repository.clone(),
            intent: key.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let detail = one.intent.unwrap();
    assert_eq!(detail.intent.as_ref().unwrap().title, "Ship billing export");
    assert_eq!(detail.changes.len(), 1, "the change that recorded it");
    assert!(detail.changes[0].usage.is_some());

    let outcomes: proto::ListInsightsOutcomesResponse = call(
        &service,
        "/atomic.InsightsService/ListInsightsOutcomes",
        &proto::ListInsightsOutcomesRequest {
            repository,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let report = outcomes.report.unwrap();
    // The intent names no outcome: its spend is the work that names none.
    assert!(report.outcomes.is_empty());
    let unlinked = report.unlinked.unwrap();
    assert_eq!(unlinked.usage.unwrap().cost_usd_micros, 1_250_000);
}

/// A view is named the contract's way: by name, by id, or both when they
/// agree. A view that is named but does not exist is an error, never a quiet
/// fall back to the default.
#[tokio::test]
async fn a_view_is_named_by_name_or_id_and_never_guessed() {
    let dir = tempfile::tempdir().unwrap();
    seeded(dir.path());
    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);
    let ask = |view: Option<proto::ViewRef>| {
        let service = &service;
        let repository = repository.clone();
        async move {
            call::<_, proto::GetInsightsUsageResponse>(
                service,
                "/atomic.InsightsService/GetInsightsUsage",
                &proto::GetInsightsUsageRequest {
                    repository,
                    view,
                    ..Default::default()
                },
            )
            .await
            .map(|response| response.report.unwrap().view)
        }
    };
    let view = ask(None).await.unwrap();

    let by_name = proto::ViewRef {
        view_id: Vec::new(),
        name: Some(view.clone()),
    };
    assert_eq!(ask(Some(by_name)).await.unwrap(), view);
    let by_id = proto::ViewRef {
        view_id: view_id(&view),
        name: None,
    };
    assert_eq!(ask(Some(by_id)).await.unwrap(), view);
    let both = proto::ViewRef {
        view_id: view_id(&view),
        name: Some(view.clone()),
    };
    assert_eq!(ask(Some(both)).await.unwrap(), view);

    let disagree = proto::ViewRef {
        view_id: view_id("another"),
        name: Some(view.clone()),
    };
    assert_eq!(
        ask(Some(disagree)).await.unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
    let unknown_id = proto::ViewRef {
        view_id: view_id("no-such-view"),
        name: None,
    };
    assert_eq!(
        ask(Some(unknown_id)).await.unwrap_err().code(),
        tonic::Code::NotFound
    );
    let unknown_name = proto::ViewRef {
        view_id: Vec::new(),
        name: Some("no-such-view".into()),
    };
    assert_eq!(
        ask(Some(unknown_name)).await.unwrap_err().code(),
        tonic::Code::NotFound
    );
    let empty = proto::ViewRef {
        view_id: Vec::new(),
        name: None,
    };
    assert_eq!(
        ask(Some(empty)).await.unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
}

#[tokio::test]
async fn what_cannot_be_answered_says_why() {
    let dir = tempfile::tempdir().unwrap();
    seeded(dir.path());
    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);

    let bad_day = call::<_, proto::GetInsightsUsageResponse>(
        &service,
        "/atomic.InsightsService/GetInsightsUsage",
        &proto::GetInsightsUsageRequest {
            repository: repository.clone(),
            window: Some(proto::InsightsWindow {
                from: Some("yesterday".into()),
                to: None,
            }),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(bad_day.code(), tonic::Code::InvalidArgument);

    let unknown_intent = call::<_, proto::GetInsightsIntentResponse>(
        &service,
        "/atomic.InsightsService/GetInsightsIntent",
        &proto::GetInsightsIntentRequest {
            repository,
            intent: "NOPE-1".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(unknown_intent.code(), tonic::Code::NotFound);
}

/// Several repositories side by side: each under the key the caller gave it,
/// their spend added up, and one that cannot be read listed as unavailable
/// without taking the others down.
#[tokio::test]
async fn an_overview_puts_repositories_side_by_side() {
    let first = tempfile::tempdir().unwrap();
    let second = tempfile::tempdir().unwrap();
    seeded(first.path());
    seeded(second.path());
    let service = LocalService::new();
    let source = |repository: proto::RepositoryRef, key: &str| proto::InsightsOverviewRepository {
        repository: Some(repository),
        key: key.into(),
        name: None,
    };
    let one = resolve(&service, first.path()).await;
    let two = resolve(&service, second.path()).await;
    let gone = proto::RepositoryRef {
        authority: "local".into(),
        repository_id: vec![7; 32],
        workspace_id: None,
    };

    let response: proto::GetInsightsOverviewResponse = call(
        &service,
        "/atomic.InsightsService/GetInsightsOverview",
        &proto::GetInsightsOverviewRequest {
            repositories: vec![
                source(one.clone(), "web"),
                source(two, "api"),
                source(gone, "gone"),
            ],
            window: None,
        },
    )
    .await
    .unwrap();
    let overview = response.overview.unwrap();

    assert_eq!(overview.total.unwrap().cost_usd_micros, 2_500_000);
    let listed: Vec<(&str, bool)> = overview
        .projects
        .iter()
        .map(|project| (project.slug.as_str(), project.available))
        .collect();
    assert!(listed.contains(&("web", true)) && listed.contains(&("api", true)));
    assert!(listed.contains(&("gone", false)));
    assert_eq!(overview.unavailable_projects, 1);

    let twice = call::<_, proto::GetInsightsOverviewResponse>(
        &service,
        "/atomic.InsightsService/GetInsightsOverview",
        &proto::GetInsightsOverviewRequest {
            repositories: vec![source(one.clone(), "web"), source(one, "web")],
            window: None,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(twice.code(), tonic::Code::InvalidArgument);
}

/// A read is a read: the repository's stored graph is the same before and
/// after its workflow was asked for.
#[tokio::test]
async fn reading_a_view_s_workflow_leaves_the_repository_as_it_was() {
    let dir = tempfile::tempdir().unwrap();
    seeded(dir.path());
    let stored = |path: &Path| {
        let repo = Repository::open_readonly(path).unwrap();
        (
            repo.vault_kg_node_count().unwrap(),
            repo.vault_kg_edge_count().unwrap(),
            repo.workflow_snapshot()
                .map(|snapshot| snapshot.identity)
                .ok(),
        )
    };
    let before = stored(dir.path());

    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);
    for all_views in [false, true] {
        call::<_, proto::ListInsightsIntentsResponse>(
            &service,
            "/atomic.InsightsService/ListInsightsIntents",
            &proto::ListInsightsIntentsRequest {
                repository: repository.clone(),
                all_views,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }

    assert_eq!(stored(dir.path()), before);
}

// ---------------------------------------------------------------------------
// The messages carry everything the reports say
// ---------------------------------------------------------------------------

/// The fields a report struct declares, read from its source.
fn struct_fields(source: &str, name: &str) -> Vec<String> {
    let start = source
        .find(&format!("pub struct {name} {{"))
        .unwrap_or_else(|| panic!("struct {name} not found"));
    let body = &source[start..];
    let body = &body[..body.find("\n}").unwrap()];
    body.lines()
        .skip(1)
        .filter_map(|line| line.trim().strip_prefix("pub "))
        .filter_map(|field| field.split(':').next())
        .map(|field| field.trim().to_string())
        .collect()
}

/// The fields a contract message declares.
fn message_fields(name: &str) -> Vec<String> {
    let descriptor =
        prost_types::FileDescriptorSet::decode(libatomic::FILE_DESCRIPTOR_SET).unwrap();
    descriptor
        .file
        .iter()
        .flat_map(|file| &file.message_type)
        .find(|message| message.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("message {name} not found"))
        .field
        .iter()
        .map(|field| field.name.clone().unwrap())
        .collect()
}

/// Every field of every report has a field of the same name in its message,
/// and the other way round. A report is turned into its message by name, so
/// a field one side lacks would be dropped or left empty without a word.
#[test]
fn every_report_field_has_its_message_field() {
    let usage = include_str!("../../atomic-insights/src/usage.rs");
    let intents = include_str!("../../atomic-insights/src/intents.rs");
    let outcomes = include_str!("../../atomic-insights/src/outcomes.rs");
    let delivery = include_str!("../../atomic-insights/src/delivery.rs");
    let overview = include_str!("../../atomic-insights/src/overview.rs");
    let overview_outcome = include_str!("../../atomic-insights/src/overview_outcome.rs");
    let pairs = [
        (usage, "Tokens", "InsightsTokens"),
        (usage, "Spend", "InsightsSpend"),
        (usage, "Coverage", "InsightsCoverage"),
        (usage, "DayUsage", "InsightsDayUsage"),
        (usage, "DaySpend", "InsightsDaySpend"),
        (usage, "ModelUsage", "InsightsModelUsage"),
        (usage, "ToolUsage", "InsightsToolUsage"),
        (usage, "IntentUsage", "InsightsIntentUsage"),
        (usage, "UsageReport", "InsightsUsageReport"),
        (intents, "Progress", "InsightsProgress"),
        (intents, "Contributor", "InsightsContributor"),
        (intents, "IntentReview", "InsightsIntentReview"),
        (intents, "IntentSummary", "InsightsIntentSummary"),
        (intents, "Criterion", "InsightsCriterion"),
        (intents, "Task", "InsightsTask"),
        (intents, "IntentChange", "InsightsIntentChange"),
        (intents, "StatusChange", "InsightsStatusChange"),
        (intents, "IntentSession", "InsightsIntentSession"),
        (intents, "IntentDetail", "InsightsIntentDetail"),
        (outcomes, "Condition", "InsightsCondition"),
        (outcomes, "Outcome", "InsightsOutcome"),
        (outcomes, "Unlinked", "InsightsUnlinked"),
        (outcomes, "OutcomeReport", "InsightsOutcomeReport"),
        (delivery, "DayCount", "InsightsDayCount"),
        (delivery, "Delivery", "InsightsDelivery"),
        (overview, "ProjectOverview", "InsightsProjectOverview"),
        (overview_outcome, "OutcomeProject", "InsightsOutcomeProject"),
        (
            overview_outcome,
            "WorkspaceOutcome",
            "InsightsWorkspaceOutcome",
        ),
        (overview, "UnlinkedWork", "InsightsUnlinkedWork"),
        (overview, "WorkspaceOverview", "InsightsOverview"),
    ];
    for (source, report, message) in pairs {
        let mut of_report = struct_fields(source, report);
        let mut of_message = message_fields(message);
        of_report.sort();
        of_message.sort();
        assert_eq!(of_report, of_message, "{report} and {message}");
    }
}
