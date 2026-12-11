//! InsightsService through the local service: the reports a view gives, and
//! that asking for them writes nothing.

// `tonic::Status` is what the service returns; the tests hand it on as is.
#![allow(clippy::result_large_err)]

use std::path::Path;

use atomic_core::change::{
    AITool, AIVendor, Author, ChangeHeader, Provenance, ProvenanceGraph, ProvenanceNode,
    ProvenanceNodeKind,
};
use atomic_core::types::{Base32, Hash};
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

    let usage: proto::GetUsageInsightsResponse = call(
        &service,
        "/atomic.InsightsService/GetUsageInsights",
        &proto::GetUsageInsightsRequest {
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
    let before: proto::GetUsageInsightsResponse = call(
        &service,
        "/atomic.InsightsService/GetUsageInsights",
        &proto::GetUsageInsightsRequest {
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

    let intents: proto::ListIntentInsightsResponse = call(
        &service,
        "/atomic.InsightsService/ListIntentInsights",
        &proto::ListIntentInsightsRequest {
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

    let one: proto::GetIntentInsightsResponse = call(
        &service,
        "/atomic.InsightsService/GetIntentInsights",
        &proto::GetIntentInsightsRequest {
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
    // An instant is a Timestamp, as everywhere in the contract.
    let recorded = Utc.with_ymd_and_hms(2026, 11, 10, 9, 0, 0).unwrap();
    assert_eq!(
        detail.changes[0].recorded_at,
        Some(prost_types::Timestamp {
            seconds: recorded.timestamp(),
            nanos: 0
        })
    );
    assert!(detail.changes[0].usage.is_some());

    let outcomes: proto::ListOutcomeInsightsResponse = call(
        &service,
        "/atomic.InsightsService/ListOutcomeInsights",
        &proto::ListOutcomeInsightsRequest {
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
            call::<_, proto::GetUsageInsightsResponse>(
                service,
                "/atomic.InsightsService/GetUsageInsights",
                &proto::GetUsageInsightsRequest {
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

    let bad_day = call::<_, proto::GetUsageInsightsResponse>(
        &service,
        "/atomic.InsightsService/GetUsageInsights",
        &proto::GetUsageInsightsRequest {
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

    let unknown_intent = call::<_, proto::GetIntentInsightsResponse>(
        &service,
        "/atomic.InsightsService/GetIntentInsights",
        &proto::GetIntentInsightsRequest {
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

    let response: proto::GetOverviewInsightsResponse = call(
        &service,
        "/atomic.InsightsService/GetOverviewInsights",
        &proto::GetOverviewInsightsRequest {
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
        .repositories
        .iter()
        .map(|repository| (repository.key.as_str(), repository.available))
        .collect();
    assert!(listed.contains(&("web", true)) && listed.contains(&("api", true)));
    assert!(listed.contains(&("gone", false)));
    assert_eq!(overview.unavailable_repositories, 1);

    let twice = call::<_, proto::GetOverviewInsightsResponse>(
        &service,
        "/atomic.InsightsService/GetOverviewInsights",
        &proto::GetOverviewInsightsRequest {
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
    let (intent, _, _) = with_sessions(dir.path());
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
        let listed = session_nodes(
            &service,
            proto::ListSessionProvenanceInsightsRequest {
                repository: repository.clone(),
                intent: intent.clone(),
                session: "sess-1".into(),
                all_views,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(listed.nodes.len(), 4);
        call::<_, proto::ListIntentInsightsResponse>(
            &service,
            "/atomic.InsightsService/ListIntentInsights",
            &proto::ListIntentInsightsRequest {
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

/// One node of a turn's provenance graph, with the raw detail a report must
/// never return.
fn did(id: &str, kind: ProvenanceNodeKind, at: i64, summary: &str) -> ProvenanceNode {
    ProvenanceNode {
        id: id.into(),
        kind,
        timestamp: at,
        summary: summary.into(),
        detail: Some("{\"output_summary\":\"RAW-OUTPUT\"}".into()),
        change_hash: None,
        tool_name: (kind != ProvenanceNodeKind::Goal).then(|| "bash".to_string()),
        tool_call_id: None,
        duration_ms: (kind != ProvenanceNodeKind::Goal).then_some(150),
        classified: false,
        confidence: None,
        consolidated_from: Vec::new(),
    }
}

/// A seeded repository whose intent two sessions worked on: `sess-1` in two
/// turns (the second continues the first, though it states an earlier time)
/// plus one turn for no intent, and `sess-2` in one turn. Returns the
/// intent's id and the hashes of `sess-1`'s two graphs on the intent.
fn with_sessions(dir: &Path) -> (String, Hash, Hash) {
    let intent = seeded(dir);
    let repo = Repository::open(dir).unwrap();
    let here = dir.display().to_string();
    let turn = |session: &str, at: i64| {
        ProvenanceGraph::builder(session, "opencode")
            .agent_display_name("OpenCode")
            .timestamp_millis(at)
    };
    let first = turn("sess-1", 5_000)
        .plan_id(intent.clone())
        .nodes(vec![
            did(
                "a-1",
                ProvenanceNodeKind::Goal,
                5_000,
                "\"Ship the export\"",
            ),
            did(
                "a-2",
                ProvenanceNodeKind::Execution,
                5_100,
                &format!("cd {here} && pwd"),
            ),
            did(
                "a-3",
                ProvenanceNodeKind::Commitment,
                5_200,
                &format!("Edit {here}/export.py"),
            ),
        ])
        .build();
    let first_hash = repo.save_provenance_graph(&first).unwrap();
    let second = turn("sess-1", 1_000)
        .plan_id(intent.clone())
        .previous(first_hash)
        .nodes(vec![did(
            "b-1",
            ProvenanceNodeKind::Verification,
            1_000,
            &format!("cd {here} && cargo test (passed)"),
        )])
        .build();
    let second_hash = repo.save_provenance_graph(&second).unwrap();
    let elsewhere = turn("sess-1", 9_000)
        .nodes(vec![did(
            "c-1",
            ProvenanceNodeKind::Goal,
            9_000,
            "Something for no intent",
        )])
        .build();
    repo.save_provenance_graph(&elsewhere).unwrap();
    let other = turn("sess-2", 7_000)
        .plan_id(intent.clone())
        .nodes(vec![did(
            "d-1",
            ProvenanceNodeKind::Goal,
            7_000,
            "Another session",
        )])
        .build();
    repo.save_provenance_graph(&other).unwrap();
    (intent, first_hash, second_hash)
}

async fn session_nodes(
    service: &LocalService,
    request: proto::ListSessionProvenanceInsightsRequest,
) -> Result<proto::ListSessionProvenanceInsightsResponse, tonic::Status> {
    call(
        service,
        "/atomic.InsightsService/ListSessionProvenanceInsights",
        &request,
    )
    .await
}

/// What a session did for an intent comes node by node, in the order the
/// session produced it, from the graphs its turns were recorded as.
#[tokio::test]
async fn a_session_s_provenance_is_listed_node_by_node() {
    let dir = tempfile::tempdir().unwrap();
    let (intent, first_hash, second_hash) = with_sessions(dir.path());
    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);

    // The intent's own session rows name the sessions to ask about.
    let detail = call::<_, proto::GetIntentInsightsResponse>(
        &service,
        "/atomic.InsightsService/GetIntentInsights",
        &proto::GetIntentInsightsRequest {
            repository: repository.clone(),
            intent: intent.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .intent
    .unwrap();
    let rows: Vec<(&str, u64)> = detail
        .sessions
        .iter()
        .map(|session| (session.id.as_str(), session.turns))
        .collect();
    assert_eq!(rows, [("sess-1", 2), ("sess-2", 1)]);

    let listed = session_nodes(
        &service,
        proto::ListSessionProvenanceInsightsRequest {
            repository: repository.clone(),
            intent: intent.clone(),
            session: "sess-1".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(listed.session, "sess-1");
    assert_eq!(listed.agent.as_deref(), Some("OpenCode"));
    assert_eq!((listed.graphs, listed.graphs_unavailable), (2, 0));
    assert!(listed.next_cursor.is_none());
    // The turn that continues another comes after it, whatever time it
    // states; the turn for no intent and the other session are not here.
    let ids: Vec<&str> = listed.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["a-1", "a-2", "a-3", "b-1"]);
    let kinds: Vec<&str> = listed.nodes.iter().map(|node| node.kind.as_str()).collect();
    assert_eq!(kinds, ["goal", "execution", "commitment", "verification"]);
    // A summary is the recorded one; nothing of the raw detail is told.
    let here = dir.path().display().to_string();
    let summaries: Vec<&str> = listed
        .nodes
        .iter()
        .map(|node| node.summary.as_str())
        .collect();
    assert_eq!(
        summaries,
        [
            "\"Ship the export\"".to_string(),
            format!("cd {here} && pwd"),
            format!("Edit {here}/export.py"),
            format!("cd {here} && cargo test (passed)"),
        ]
    );
    for node in &listed.nodes {
        assert!(!format!("{node:?}").contains("RAW-OUTPUT"));
    }
    assert_eq!(listed.nodes[0].graph, first_hash.to_base32());
    assert_eq!(listed.nodes[3].graph, second_hash.to_base32());
    assert_eq!(listed.nodes[0].tool, None);
    assert_eq!(listed.nodes[1].tool.as_deref(), Some("bash"));
    assert_eq!(listed.nodes[1].duration_ms, Some(150));
    assert_eq!(listed.nodes[1].at.as_ref().map(|at| at.seconds), Some(5));

    // The other session has its own list.
    let other = session_nodes(
        &service,
        proto::ListSessionProvenanceInsightsRequest {
            repository: repository.clone(),
            intent: intent.clone(),
            session: "sess-2".into(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let ids: Vec<&str> = other.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["d-1"]);

    // A page at a time: nothing skipped or repeated, one list id throughout.
    let mut cursor = None;
    let mut paged = Vec::new();
    let mut list_ids = Vec::new();
    loop {
        let page = session_nodes(
            &service,
            proto::ListSessionProvenanceInsightsRequest {
                repository: repository.clone(),
                intent: intent.clone(),
                session: "sess-1".into(),
                cursor,
                budget: Some(proto::PageBudget {
                    max_items: Some(3),
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(page.nodes.len() <= 3);
        paged.extend(page.nodes.into_iter().map(|node| node.id));
        list_ids.push(page.list_id);
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(paged, ["a-1", "a-2", "a-3", "b-1"]);
    assert_eq!(list_ids.len(), 2);
    assert_eq!(list_ids[0], list_ids[1]);
    assert_eq!(list_ids[0], listed.list_id);
}

/// A turn whose graph the repository does not hold is counted, and a
/// session or intent that is not there is refused, not answered with an
/// empty list.
#[tokio::test]
async fn a_session_s_provenance_says_what_it_could_not_read() {
    let dir = tempfile::tempdir().unwrap();
    let (intent, _, second_hash) = with_sessions(dir.path());
    // Take the second turn's graph away, as a repository that was never
    // sent it would be.
    let name = format!("{}.provenance", second_hash.to_base32());
    fn find(dir: &Path, name: &str) -> Option<std::path::PathBuf> {
        for entry in std::fs::read_dir(dir).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|file| file == name) {
                return Some(path);
            }
        }
        None
    }
    std::fs::remove_file(find(dir.path(), &name).expect("the graph is stored as a file")).unwrap();

    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);
    let ask = |intent: &str, session: &str| {
        session_nodes(
            &service,
            proto::ListSessionProvenanceInsightsRequest {
                repository: repository.clone(),
                intent: intent.into(),
                session: session.into(),
                ..Default::default()
            },
        )
    };

    let listed = ask(&intent, "sess-1").await.unwrap();
    assert_eq!((listed.graphs, listed.graphs_unavailable), (1, 1));
    let ids: Vec<&str> = listed.nodes.iter().map(|node| node.id.as_str()).collect();
    assert_eq!(ids, ["a-1", "a-2", "a-3"]);

    assert_eq!(
        ask(&intent, "no-such-session").await.unwrap_err().code(),
        tonic::Code::NotFound
    );
    assert_eq!(
        ask("NOPE-1", "sess-1").await.unwrap_err().code(),
        tonic::Code::NotFound
    );
    assert_eq!(
        ask(&intent, "").await.unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
    assert_eq!(
        ask("", "sess-1").await.unwrap_err().code(),
        tonic::Code::InvalidArgument
    );
}

/// A long list comes a page at a time: as many as the caller's budget
/// allows, with a cursor to continue from, and nothing skipped or repeated.
#[tokio::test]
async fn the_intent_list_is_paged() {
    let dir = tempfile::tempdir().unwrap();
    seeded(dir.path());
    {
        let repo = Repository::open(dir.path()).unwrap();
        for title in ["Second", "Third"] {
            repo.vault_intent_create(IntentCreateOptions {
                title: title.into(),
                priority: None,
                assignee: None,
                labels: Vec::new(),
                session_id: None,
                turn_id: None,
                kind: None,
            })
            .unwrap();
        }
        record(&repo, "Two more intents", 11, None);
    }
    let service = LocalService::new();
    let repository = Some(resolve(&service, dir.path()).await);
    let ask_with = |cursor: Option<proto::PageCursor>, budget: Option<proto::PageBudget>| {
        let service = &service;
        let repository = repository.clone();
        async move {
            call::<_, proto::ListIntentInsightsResponse>(
                service,
                "/atomic.InsightsService/ListIntentInsights",
                &proto::ListIntentInsightsRequest {
                    repository,
                    cursor,
                    budget,
                    ..Default::default()
                },
            )
            .await
        }
    };
    let ask = |cursor: Option<proto::PageCursor>, max_items: Option<u32>| {
        let service = &service;
        let repository = repository.clone();
        async move {
            call::<_, proto::ListIntentInsightsResponse>(
                service,
                "/atomic.InsightsService/ListIntentInsights",
                &proto::ListIntentInsightsRequest {
                    repository,
                    cursor,
                    budget: max_items.map(|max_items| proto::PageBudget {
                        max_items: Some(max_items),
                        max_bytes: None,
                    }),
                    ..Default::default()
                },
            )
            .await
        }
    };

    let whole = ask(None, None).await.unwrap();
    assert_eq!(whole.intents.len(), 3);
    assert_eq!(whole.next_cursor, None);

    let first = ask(None, Some(2)).await.unwrap();
    assert_eq!(first.intents.len(), 2);
    let next = first.next_cursor.expect("more follow");
    // `seq` is the position of the next intent; these never span pages.
    assert_eq!((next.seq, next.offset), (2, 0));
    let second = ask(Some(next), Some(2)).await.unwrap();
    assert_eq!(second.intents.len(), 1);
    assert_eq!(second.next_cursor, None);

    let paged: Vec<&str> = first
        .intents
        .iter()
        .chain(&second.intents)
        .map(|intent| intent.key.as_str())
        .collect();
    let all: Vec<&str> = whole
        .intents
        .iter()
        .map(|intent| intent.key.as_str())
        .collect();
    assert_eq!(paged, all);
    // Every page says which list it was cut from; an unchanged view gives
    // one list.
    assert_eq!(first.list_id.len(), 32);
    assert_eq!(first.list_id, second.list_id);
    assert_eq!(first.list_id, whole.list_id);

    // A budget in bytes too small for two intents still returns one.
    let tiny = ask_with(
        None,
        Some(proto::PageBudget {
            max_items: None,
            max_bytes: Some(1),
        }),
    )
    .await
    .unwrap();
    assert_eq!(tiny.intents.len(), 1);
    assert_eq!(tiny.next_cursor.map(|cursor| cursor.seq), Some(1));

    let past = ask(Some(proto::PageCursor { seq: 0, offset: 99 }), None)
        .await
        .unwrap_err();
    assert_eq!(past.code(), tonic::Code::InvalidArgument);
}

/// The reports write an instant as RFC 3339; the messages carry a Timestamp.
/// Nothing is lost between the two, fractions of a second included.
#[test]
fn an_instant_survives_the_way_into_its_message_and_back() {
    #[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
    struct Holder {
        #[serde(with = "libatomic::insights_serde::instant")]
        at: Option<prost_types::Timestamp>,
    }
    for text in [
        "2026-11-10T09:00:00Z",
        "2026-11-10T09:00:00.250Z",
        "2026-11-10T09:00:00.000001Z",
        "2026-11-10T09:00:00.123456789Z",
    ] {
        let holder: Holder = serde_json::from_value(serde_json::json!({ "at": text })).unwrap();
        assert!(holder.at.is_some());
        assert_eq!(
            serde_json::to_value(&holder).unwrap(),
            serde_json::json!({ "at": text })
        );
    }
    // Another zone names the same instant.
    let shifted: Holder =
        serde_json::from_value(serde_json::json!({ "at": "2026-11-10T10:00:00+01:00" })).unwrap();
    assert_eq!(
        serde_json::to_value(&shifted).unwrap(),
        serde_json::json!({ "at": "2026-11-10T09:00:00Z" })
    );
    let absent: Holder = serde_json::from_value(serde_json::json!({ "at": null })).unwrap();
    assert_eq!(absent.at, None);
    assert!(serde_json::from_value::<Holder>(serde_json::json!({ "at": "yesterday" })).is_err());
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
    let session = include_str!("../../atomic-insights/src/session.rs");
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
        (intents, "ViewState", "InsightsViewState"),
        (intents, "UnreadableIntent", "InsightsUnreadableIntent"),
        (intents, "IntentSummary", "InsightsIntentSummary"),
        (intents, "Criterion", "InsightsCriterion"),
        (intents, "Task", "InsightsTask"),
        (intents, "IntentChange", "InsightsIntentChange"),
        (intents, "StatusChange", "InsightsStatusChange"),
        (intents, "IntentSession", "InsightsIntentSession"),
        (intents, "IntentDetail", "InsightsIntentDetail"),
        (session, "SessionNode", "InsightsProvenanceNode"),
        (outcomes, "Condition", "InsightsCondition"),
        (outcomes, "Outcome", "InsightsOutcome"),
        (outcomes, "Unlinked", "InsightsUnlinked"),
        (outcomes, "OutcomeReport", "InsightsOutcomeReport"),
        (delivery, "DayCount", "InsightsDayCount"),
        (delivery, "Delivery", "InsightsDelivery"),
        (overview, "RepositoryOverview", "InsightsRepositoryOverview"),
        (
            overview_outcome,
            "OutcomeRepository",
            "InsightsOutcomeRepository",
        ),
        (
            overview_outcome,
            "OverviewOutcome",
            "InsightsOverviewOutcome",
        ),
        (overview, "UnlinkedWork", "InsightsUnlinkedWork"),
        (overview, "Overview", "InsightsOverview"),
    ];
    for (source, report, message) in pairs {
        let mut of_report = struct_fields(source, report);
        let mut of_message = message_fields(message);
        of_report.sort();
        of_message.sort();
        assert_eq!(of_report, of_message, "{report} and {message}");
    }
}
