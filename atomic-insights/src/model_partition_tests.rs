//! Outcome spend as parts of one total.

use atomic_core::kg::ontology::{Class, Predicate};
use atomic_core::{KgEdge, KgNode};

use super::outcome_tests::{doc, implements, intent, intent_id, model_with};
use super::*;

/// What the outcomes and the work that names none add up to inside `window`.
fn parts_in(model: &InsightsModel, window: Window) -> u64 {
    let report = model.outcomes(window).unwrap();
    report
        .outcomes
        .iter()
        .map(|outcome| outcome.usage.cost_usd_micros)
        .sum::<u64>()
        + report.unlinked.usage.cost_usd_micros
}

fn parts(model: &InsightsModel) -> u64 {
    parts_in(model, Window::default())
}

/// What the project's own total says some intent explains inside `window`.
fn explained(model: &InsightsModel, window: Window) -> u64 {
    let usage = model.usage_all_views(window).unwrap();
    usage.total.cost_usd_micros - usage.unattributed.cost_usd_micros
}

fn november(day: u32) -> Window {
    let date = chrono::NaiveDate::from_ymd_opt(2026, 11, day);
    Window {
        from: date,
        to: date,
    }
}

/// A change carrying the usage record `record`, recorded on `day` of November.
fn turn(hash: &str, record: &str, micros: u64, day: u32) -> KgNode {
    KgNode::new(format!("change:{hash}"), Class::Change, hash, "vcs").with_metadata(
        serde_json::json!({
            "hash": hash, "created_at": format!("2026-11-{day:02}T10:00:00+00:00"),
            "ai_usage_state": "recorded",
            "ai_usage_records": [{
                "id": record, "vendor": "anthropic", "model": "opus",
                "tool": "CLI: opencode", "tokens": null, "cost_usd_micros": micros,
            }],
        }),
    )
}

/// The outcomes and the work that names none are parts of one total: every
/// change that is evidence for an intent is in exactly one of them. A change
/// made for one intent that also edits another intent's file counts with the
/// intent it was made for.
#[test]
fn every_change_with_an_intent_counts_in_exactly_one_part() {
    // A was made for W1 (growth) and, on the way, edited W3's file (no outcome).
    let w3_file = KgNode::new("file:W3", Class::File, "intent.md", "vcs")
        .with_metadata(serde_json::json!({ "path": ".vault/intents/W3/intent.md" }));
    let model = model_with(
        vec![w3_file],
        vec![KgEdge::new("change:A", "file:W3", Predicate::ModifiesFile)],
        Vec::new(),
    );
    let report = model.outcomes(Window::default()).unwrap();

    // A 1,000,000 + B 500,000 + SHARED 250,000 + D 100,000.
    assert_eq!(parts(&model), 1_850_000);
    assert_eq!(report.unlinked.usage.cost_usd_micros, 100_000);
}

/// One agent turn can leave its usage record on two changes. When those
/// were made for intents under different outcomes, the record is still one
/// paid generation: it counts in one part, with the earlier change.
#[test]
fn a_record_carried_by_changes_under_two_outcomes_counts_once() {
    let model = model_with(
        vec![
            turn("X1", "turn-9", 40_000, 11),
            turn("X2", "turn-9", 40_000, 12),
        ],
        // X1 was made for W1 (growth), X2 for W2 (quality).
        vec![implements("X1", "W1"), implements("X2", "W2")],
        Vec::new(),
    );
    let report = model.outcomes(Window::default()).unwrap();
    let spend = |id: &str| {
        let outcome = report.outcomes.iter().find(|o| o.id == id).unwrap();
        outcome.usage.cost_usd_micros
    };

    assert_eq!(spend("growth"), 1_250_000 + 40_000);
    assert_eq!(spend("quality"), 500_000);
    assert_eq!(parts(&model), 1_850_000 + 40_000);
}

/// A record whose copies disagree is counted nowhere, as in every other
/// figure; it must not slip into a part because only one copy is in it.
#[test]
fn a_record_whose_copies_disagree_is_in_no_part() {
    let model = model_with(
        vec![
            turn("X1", "turn-9", 40_000, 11),
            turn("X2", "turn-9", 55_000, 12),
        ],
        vec![implements("X1", "W1"), implements("X2", "W2")],
        Vec::new(),
    );

    assert_eq!(parts(&model), 1_850_000);
}

/// A record is explained when any change carrying it was made for an
/// intent, even if an earlier carrier was not: it counts with that intent
/// rather than being lost between the parts and "no intent".
#[test]
fn a_record_first_carried_by_a_change_with_no_intent_counts_with_the_later_one() {
    let model = model_with(
        vec![
            turn("X1", "turn-9", 40_000, 11),
            turn("X2", "turn-9", 40_000, 12),
        ],
        // X1 was made for no intent; X2, a day later, for W2 (quality).
        vec![implements("X2", "W2")],
        Vec::new(),
    );
    let report = model.outcomes(Window::default()).unwrap();
    let quality = report.outcomes.iter().find(|o| o.id == "quality").unwrap();

    assert_eq!(quality.usage.cost_usd_micros, 500_000 + 40_000);
    assert_eq!(parts(&model), 1_850_000 + 40_000);
}

/// The parts are parts of the same total the project reports, on every
/// day: a record is dated by the first change that carried it, whichever of
/// its changes decides the part it is in.
#[test]
fn the_parts_add_up_to_what_the_total_explains_in_every_window() {
    let model = model_with(
        vec![
            turn("X1", "turn-9", 40_000, 11),
            turn("X2", "turn-9", 40_000, 12),
        ],
        // X1 (the 11th) was made for no intent; X2 (the 12th) for W2 (quality).
        vec![implements("X2", "W2")],
        Vec::new(),
    );

    for window in [Window::default(), november(10), november(11), november(12)] {
        assert_eq!(
            parts_in(&model, window),
            explained(&model, window),
            "{window:?}"
        );
    }
    // The record is the 11th's, in the part X2 puts it in.
    let on = |day| {
        let report = model.outcomes(november(day)).unwrap();
        let quality = report.outcomes.iter().find(|o| o.id == "quality").unwrap();
        quality.usage.cost_usd_micros
    };
    assert_eq!((on(11), on(12)), (40_000, 0));
}

/// "Earliest" is by when the changes were recorded, not by their hashes.
#[test]
fn a_shared_record_counts_with_the_change_recorded_first() {
    let model = model_with(
        vec![
            turn("Z1", "turn-9", 40_000, 11),
            turn("A2", "turn-9", 40_000, 12),
        ],
        vec![implements("Z1", "W2"), implements("A2", "W1")],
        Vec::new(),
    );
    let report = model.outcomes(Window::default()).unwrap();
    let quality = report.outcomes.iter().find(|o| o.id == "quality").unwrap();

    assert_eq!(quality.usage.cost_usd_micros, 500_000 + 40_000);
}

/// A change counts with the intent it was made for even when the intent
/// whose file it merely edits comes first by uid.
#[test]
fn a_change_counts_with_the_intent_it_was_made_for_not_the_first_it_touches() {
    let w1_file = KgNode::new("file:W1", Class::File, "intent.md", "vcs")
        .with_metadata(serde_json::json!({ "path": ".vault/intents/W1/intent.md" }));
    let model = model_with(
        vec![w1_file, turn("E", "turn-e", 60_000, 11)],
        // E was made for W2 (quality) and edited the file of W1 (growth).
        vec![
            implements("E", "W2"),
            KgEdge::new("change:E", "file:W1", Predicate::ModifiesFile),
        ],
        Vec::new(),
    );
    let report = model.outcomes(Window::default()).unwrap();
    let spend = |id: &str| {
        let outcome = report.outcomes.iter().find(|o| o.id == id).unwrap();
        outcome.usage.cost_usd_micros
    };

    assert_eq!((spend("growth"), spend("quality")), (1_250_000, 560_000));
}

/// A review of a review is still part of what the reviewed work cost.
#[test]
fn a_review_of_a_review_counts_where_the_work_at_the_end_counts() {
    let model = model_with(
        vec![intent("R9"), turn("RV9", "turn-r9", 7_000, 11)],
        vec![
            implements("RV9", "R9"),
            // R9 reviews R1, which reviews W1 (growth).
            KgEdge::new(intent_id("R9"), intent_id("R1"), Predicate::Reviews),
        ],
        vec![doc(
            "R9",
            serde_json::json!({"kind": "review", "status": "done"}),
        )],
    );
    let report = model.outcomes(Window::default()).unwrap();
    let growth = report.outcomes.iter().find(|o| o.id == "growth").unwrap();

    assert_eq!(growth.usage.cost_usd_micros, 1_250_000 + 7_000);
    assert_eq!(report.unlinked.usage.cost_usd_micros, 100_000);
}
