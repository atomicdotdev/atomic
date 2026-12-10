use super::*;
use crate::delivery::{DayCount, Delivery};
use crate::outcomes::{Condition, Outcome, Unlinked};
use crate::usage::{Coverage, DayUsage, Tokens, ToolUsage};
use chrono::NaiveDate;

pub(crate) fn spend(micros: u64) -> Spend {
    Spend {
        records: 1,
        cost_usd_micros: micros,
        cost_usd: micros as f64 / 1_000_000.0,
        tokens: Tokens::default(),
    }
}

pub(crate) fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
}

fn intent(status: &str) -> IntentSummary {
    IntentSummary {
        uid: status.to_string(),
        key: status.to_string(),
        title: String::new(),
        status: status.to_string(),
        kind: "feature".into(),
        priority: None,
        assignee: None,
        created_by: None,
        owner: None,
        contributors: Vec::new(),
        labels: Vec::new(),
        blocked_by: Vec::new(),
        blocked: false,
        outcome: None,
        signed_by: None,
        review: "none".into(),
        state_from_view: None,
        concurrent_states: Vec::new(),
        conflicted: false,
        reviews: Vec::new(),
        view: None,
        first_recorded_at: None,
        last_recorded_at: None,
        status_since: None,
        criteria: Default::default(),
        tasks: Default::default(),
        changes: 0,
        reviewed_changes: 0,
        sessions: 0,
        usage: Spend::default(),
        usage_in_period: Spend::default(),
    }
}

pub(crate) fn outcome(id: &str, described: bool, micros: u64) -> Outcome {
    Outcome {
        id: id.to_string(),
        title: if described {
            format!("Title of {id}")
        } else {
            id.to_string()
        },
        description: String::new(),
        owner: described.then(|| "lee".to_string()),
        status: described.then(|| "active".to_string()),
        started_at: None,
        conditions: Vec::new(),
        accepted: false,
        intents: vec!["I".into()],
        related_intents: Vec::new(),
        intents_by_status: BTreeMap::from([("done".to_string(), 1)]),
        unreviewed_intents: 1,
        usage: spend(micros),
        usage_all_time: spend(micros * 2),
        by_day: Vec::new(),
        by_model: Vec::new(),
        by_day_all_time: Vec::new(),
        budget_usd_micros: None,
        due: None,
    }
}

fn by(model: &str, micros: u64) -> ModelUsage {
    ModelUsage {
        vendor: "anthropic".to_string(),
        model: model.to_string(),
        usage: spend(micros),
    }
}

/// One repository's share of an outcome's spend on a day.
fn on(d: u32, micros: u64) -> DaySpend {
    DaySpend {
        date: day(d),
        usage: spend(micros),
    }
}

/// A repository with spend on the given days (all views), half of it merged.
pub(crate) fn project(
    key: &str,
    days: &[(u32, u64)],
    statuses: &[&str],
    outcomes: Vec<Outcome>,
) -> RepositoryPart {
    let total: u64 = days.iter().map(|(_, micros)| micros).sum();
    RepositoryPart {
        key: key.to_string(),
        name: key.to_uppercase(),
        view: "dev".into(),
        read: Some(RepositoryNumbers {
            unreadable: 0,
            usage: UsageReport {
                view: "dev".into(),
                from: None,
                to: None,
                total: spend(total),
                coverage: Coverage {
                    changes: days.len() as u64,
                    with_usage: days.len() as u64,
                    ..Coverage::default()
                },
                by_day: days
                    .iter()
                    .map(|(d, micros)| DayUsage {
                        date: day(*d),
                        changes: 1,
                        ai_changes: 1,
                        usage: spend(*micros),
                    })
                    .collect(),
                by_model: vec![ModelUsage {
                    vendor: "anthropic".into(),
                    model: "opus".into(),
                    usage: spend(total),
                }],
                by_tool: vec![ToolUsage {
                    tool: "CLI: opencode".into(),
                    usage: spend(total),
                }],
                by_intent: Vec::new(),
                unattributed: Spend::default(),
            },
            merged: spend(total / 2),
            delivery: {
                let done = statuses.iter().filter(|s| **s == "done").count() as u64;
                Delivery {
                    completed: done,
                    completed_by_day: (done > 0)
                        .then(|| DayCount {
                            date: day(10),
                            count: done,
                        })
                        .into_iter()
                        .collect(),
                    waiting_review_at_start: Some(1),
                }
            },
            intents: statuses.iter().map(|status| intent(status)).collect(),
            outcomes: OutcomeReport {
                view: "dev".into(),
                outcomes,
                unlinked: Unlinked {
                    intents: vec!["U".into()],
                    intents_by_status: BTreeMap::new(),
                    usage: spend(10),
                    usage_all_time: spend(20),
                },
            },
        }),
    }
}

#[test]
fn adds_the_repositories_up_per_day_and_per_model() {
    let report = overview(
        Window::default(),
        vec![
            project("api", &[(10, 1_000_000), (11, 500_000)], &["done"], vec![]),
            project(
                "web",
                &[(11, 2_000_000)],
                &["needs-review", "needs-review", "in_progress"],
                vec![],
            ),
        ],
    )
    .unwrap();

    // All pushed work, and how much of it is merged.
    assert_eq!(report.total.cost_usd_micros, 3_500_000);
    assert_eq!(report.merged.cost_usd_micros, 1_750_000);
    let days: Vec<(NaiveDate, u64)> = report
        .by_day
        .iter()
        .map(|d| (d.date, d.usage.cost_usd_micros))
        .collect();
    assert_eq!(days, [(day(10), 1_000_000), (day(11), 2_500_000)]);
    assert_eq!(report.by_model.len(), 1);
    assert_eq!(report.by_model[0].usage.cost_usd_micros, 3_500_000);
    assert_eq!(report.by_tool.len(), 1);
    assert_eq!(report.by_tool[0].usage.cost_usd_micros, 3_500_000);
    // Each repository keeps its own split by model beside the overview's.
    let per_project: Vec<(&str, &str, u64)> = report
        .repositories
        .iter()
        .flat_map(|p| {
            p.by_model
                .iter()
                .map(|m| (p.key.as_str(), m.model.as_str(), m.usage.cost_usd_micros))
        })
        .collect();
    assert_eq!(
        per_project,
        [("web", "opus", 2_000_000), ("api", "opus", 1_500_000)]
    );
    // Largest spend first.
    let slugs: Vec<&str> = report.repositories.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(slugs, ["web", "api"]);
    assert_eq!(report.repositories[0].waiting_review, 2);
    assert_eq!(report.repositories[0].intents_by_status["in_progress"], 1);
    assert_eq!(report.repositories[1].changes, 2);
    assert_eq!(report.repositories[1].ai_changes, 2);
    // `api` finished one intent; each repository had one waiting at the start.
    assert_eq!(report.repositories[1].completed, 1);
    assert_eq!(report.delivery.completed, 1);
    assert_eq!(report.delivery.waiting_review_at_start, Some(2));
    // Each repository keeps its own days, for a per-repository chart.
    let api_days: Vec<(NaiveDate, u64)> = report.repositories[1]
        .by_day
        .iter()
        .map(|d| (d.date, d.usage.cost_usd_micros))
        .collect();
    assert_eq!(api_days, [(day(10), 1_000_000), (day(11), 500_000)]);
    assert_eq!(report.repositories[1].usage_merged.cost_usd_micros, 750_000);
    assert_eq!(report.unlinked.intents, 2);
    assert_eq!(report.unlinked.usage_all_time.cost_usd_micros, 40);
}

#[test]
fn an_outcome_named_in_two_repositories_is_one_outcome() {
    let report = overview(
        Window::default(),
        vec![
            // `web` only names the goal; `api` has its file.
            project("web", &[], &[], vec![outcome("adopt", false, 300)]),
            project(
                "api",
                &[],
                &[],
                vec![outcome("adopt", true, 100), outcome("other", true, 50)],
            ),
        ],
    )
    .unwrap();

    let ids: Vec<&str> = report.outcomes.iter().map(|o| o.id.as_str()).collect();
    assert_eq!(ids, ["adopt", "other"]);
    let adopt = &report.outcomes[0];
    assert_eq!(adopt.title, "Title of adopt");
    assert_eq!(adopt.owner.as_deref(), Some("lee"));
    assert_eq!(adopt.usage.cost_usd_micros, 400);
    assert_eq!(adopt.usage_all_time.cost_usd_micros, 800);
    assert_eq!(adopt.unreviewed_intents, 2);
    assert_eq!(adopt.intents_by_status["done"], 2);
    // Where the work is, largest first.
    let shares: Vec<(&str, u64)> = adopt
        .repositories
        .iter()
        .map(|p| (p.key.as_str(), p.usage.cost_usd_micros))
        .collect();
    assert_eq!(shares, [("web", 300), ("api", 100)]);
}

/// An outcome's spend per day is the repositories' spend on it that day, added
/// up, in date order whichever repository is read first.
#[test]
fn an_outcome_s_days_are_added_up_across_repositories() {
    let report = overview(
        Window::default(),
        vec![
            project(
                "web",
                &[],
                &[],
                vec![Outcome {
                    by_day: vec![on(19, 200), on(20, 100)],
                    ..outcome("adopt", false, 300)
                }],
            ),
            project(
                "api",
                &[],
                &[],
                vec![Outcome {
                    by_day: vec![on(18, 60), on(19, 40)],
                    ..outcome("adopt", true, 100)
                }],
            ),
        ],
    )
    .unwrap();

    let days: Vec<(NaiveDate, u64)> = report.outcomes[0]
        .by_day
        .iter()
        .map(|day| (day.date, day.usage.cost_usd_micros))
        .collect();
    assert_eq!(days, [(day(18), 60), (day(19), 240), (day(20), 100)]);
}

/// A goal named in two repositories has one split by model and one history: each
/// model's spend added up, highest first, and every day it ever cost. Its
/// budget and due date come from the repository that has its file.
#[test]
fn an_outcome_s_models_history_budget_and_due_date_come_through() {
    let report = overview(
        Window::default(),
        vec![
            project(
                "web",
                &[],
                &[],
                vec![Outcome {
                    by_model: vec![by("haiku", 200), by("opus", 100)],
                    by_day_all_time: vec![on(2, 500), on(19, 300)],
                    ..outcome("adopt", false, 300)
                }],
            ),
            project(
                "api",
                &[],
                &[],
                vec![Outcome {
                    by_model: vec![by("opus", 150)],
                    by_day_all_time: vec![on(2, 100)],
                    budget_usd_micros: Some(5_000_000),
                    due: Some(day(30)),
                    ..outcome("adopt", true, 150)
                }],
            ),
        ],
    )
    .unwrap();

    let adopt = &report.outcomes[0];
    let models: Vec<(&str, u64)> = adopt
        .by_model
        .iter()
        .map(|m| (m.model.as_str(), m.usage.cost_usd_micros))
        .collect();
    assert_eq!(models, [("opus", 250), ("haiku", 200)]);
    let history: Vec<(NaiveDate, u64)> = adopt
        .by_day_all_time
        .iter()
        .map(|day| (day.date, day.usage.cost_usd_micros))
        .collect();
    assert_eq!(history, [(day(2), 600), (day(19), 300)]);
    assert_eq!(adopt.budget_usd_micros, Some(5_000_000));
    assert_eq!(adopt.due, Some(day(30)));
}

#[test]
fn the_fullest_description_of_an_outcome_is_the_one_shown() {
    // `api` (first by key) has a bare goal file; `web` wrote the conditions.
    let bare = Outcome {
        title: "adopt".into(),
        ..outcome("adopt", true, 10)
    };
    let full = Outcome {
        conditions: vec![Condition {
            text: "Two teams run a week of real work".into(),
            met: false,
            met_at: None,
            met_by: None,
        }],
        ..outcome("adopt", true, 10)
    };
    let report = overview(
        Window::default(),
        vec![
            project("api", &[], &[], vec![bare]),
            project("web", &[], &[], vec![full]),
        ],
    )
    .unwrap();

    assert_eq!(report.outcomes.len(), 1);
    assert_eq!(report.outcomes[0].title, "Title of adopt");
    assert_eq!(report.outcomes[0].conditions.len(), 1);
    assert_eq!(report.outcomes[0].repositories.len(), 2);
}

#[test]
fn an_unreadable_repository_is_listed_and_left_out_of_the_totals() {
    let broken = RepositoryPart {
        key: "legacy".into(),
        name: "Legacy".into(),
        view: "dev".into(),
        read: None,
    };
    let report = overview(
        Window::default(),
        vec![broken, project("api", &[(10, 1_000_000)], &[], vec![])],
    )
    .unwrap();

    assert_eq!(report.total.cost_usd_micros, 1_000_000);
    assert_eq!(report.unavailable_repositories, 1);
    // Access is the handler's to count; adding repositories up never claims any were withheld,
    // and a workspace that withholds none does not mention the field at all.
    assert_eq!(report.restricted_repositories, 0);
    let json = serde_json::to_value(&report).unwrap();
    assert!(json.get("restricted_repositories").is_none());
    let rows: Vec<(&str, bool)> = report
        .repositories
        .iter()
        .map(|p| (p.key.as_str(), p.available))
        .collect();
    assert_eq!(rows, [("api", true), ("legacy", false)]);
}

#[test]
fn refuses_to_wrap_a_total_that_does_not_fit() {
    let result = overview(
        Window::default(),
        vec![
            project("a", &[(10, u64::MAX)], &[], vec![]),
            project("b", &[(10, 1)], &[], vec![]),
        ],
    );

    assert!(matches!(result, Err(UsageError::Overflow)));
}
