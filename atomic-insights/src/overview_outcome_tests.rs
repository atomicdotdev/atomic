//! Whose description of an outcome a workspace shows.

use crate::outcomes::{Condition, Outcome};
use crate::overview::tests::{day, outcome, project};
use crate::overview::{overview, RepositoryPart};
use crate::usage::Window;

/// Two repositories that both write the goal's file can describe it
/// differently. The one that says more is shown — more conditions, a budget,
/// a due date — and the answer says whose words these are and which other
/// repositories say something else, instead of passing one off as the goal.
#[test]
fn repositories_that_describe_an_outcome_differently_are_told_apart() {
    let condition = |text: &str, met: bool| Condition {
        text: text.into(),
        met,
        met_at: None,
        met_by: None,
    };
    // `invoices` is first by key; `web` says more.
    let brief = Outcome {
        conditions: vec![condition("Invoices for new sign-ups", false)],
        ..outcome("signup", true, 30)
    };
    let fuller = Outcome {
        conditions: vec![
            condition("Sign-up works on mobile", true),
            condition("Conversion above 5%", false),
        ],
        budget_usd_micros: Some(1_000_000),
        due: Some(day(30)),
        ..outcome("signup", true, 70)
    };
    // `docs` has the goal's file with nothing in it: that differs too.
    let named = outcome("signup", false, 5);
    let report = overview(
        Window::default(),
        vec![
            project("docs", &[], &[], vec![named]),
            project("invoices", &[], &[], vec![brief]),
            project("web", &[], &[], vec![fuller]),
        ],
    )
    .unwrap();

    let signup = &report.outcomes[0];
    assert_eq!(signup.conditions.len(), 2);
    assert_eq!(signup.budget_usd_micros, Some(1_000_000));
    assert_eq!(signup.described_in, "web");
    assert_eq!(signup.described_differently_in, ["docs", "invoices"]);
    // The spend is still everyone's.
    assert_eq!(signup.usage.cost_usd_micros, 105);
}

/// Repositories that say the same thing about a goal do not differ.
#[test]
fn repositories_that_describe_an_outcome_alike_are_not_reported_as_differing() {
    let report = overview(
        Window::default(),
        vec![
            project("api", &[], &[], vec![outcome("adopt", true, 10)]),
            project("web", &[], &[], vec![outcome("adopt", true, 10)]),
        ],
    )
    .unwrap();

    assert_eq!(report.outcomes[0].described_in, "api");
    assert!(report.outcomes[0].described_differently_in.is_empty());
}

/// Which repositories differ does not depend on the order they are read in: two
/// that agreed with each other both differ from the fuller one read last,
/// and the list is by key whatever order the fuller ones came in.
#[test]
fn every_repository_that_says_something_else_is_listed_by_slug() {
    let with = |count: usize, micros: u64| Outcome {
        conditions: (0..count)
            .map(|n| Condition {
                text: format!("Condition {n}"),
                met: false,
                met_at: None,
                met_by: None,
            })
            .collect(),
        ..outcome("adopt", true, micros)
    };
    let differing = |repositories: Vec<RepositoryPart>| {
        let report = overview(Window::default(), repositories).unwrap();
        let adopt = &report.outcomes[0];
        (
            adopt.described_in.clone(),
            adopt.described_differently_in.clone(),
        )
    };

    // `api` and `billing` say the same; `web`, read last, says more.
    assert_eq!(
        differing(vec![
            project("api", &[], &[], vec![with(1, 10)]),
            project("billing", &[], &[], vec![with(1, 10)]),
            project("web", &[], &[], vec![with(2, 10)]),
        ]),
        (
            "web".to_string(),
            vec!["api".to_string(), "billing".to_string()]
        )
    );
    // Middle, least, most.
    assert_eq!(
        differing(vec![
            project("a", &[], &[], vec![with(2, 10)]),
            project("b", &[], &[], vec![with(1, 10)]),
            project("c", &[], &[], vec![with(3, 10)]),
        ]),
        ("c".to_string(), vec!["a".to_string(), "b".to_string()])
    );
}

/// With as many conditions on both sides, a budget and then a due date decide.
#[test]
fn a_budget_and_a_due_date_make_a_description_fuller() {
    let chosen = |first: Outcome, second: Outcome| {
        let report = overview(
            Window::default(),
            vec![
                project("api", &[], &[], vec![first]),
                project("web", &[], &[], vec![second]),
            ],
        )
        .unwrap();
        report.outcomes[0].described_in.clone()
    };
    let plain = || outcome("adopt", true, 10);

    let budgeted = Outcome {
        budget_usd_micros: Some(1),
        ..plain()
    };
    assert_eq!(chosen(plain(), budgeted.clone()), "web");
    let due = Outcome {
        due: Some(day(30)),
        ..plain()
    };
    assert_eq!(chosen(plain(), due.clone()), "web");
    // A budget counts before a due date.
    assert_eq!(chosen(due, budgeted), "web");
}
