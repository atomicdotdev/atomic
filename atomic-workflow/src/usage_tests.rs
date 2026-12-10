use super::*;
use chrono::TimeZone;

fn at(day: u32, hour: u32) -> Option<DateTime<Utc>> {
    Some(Utc.with_ymd_and_hms(2026, 11, day, hour, 0, 0).unwrap())
}

fn date(day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 11, day).unwrap()
}

fn record(id: &str, model: &str, micros: u64, total: u64) -> UsageRecord {
    UsageRecord {
        id: id.into(),
        vendor: "anthropic".into(),
        model: model.into(),
        tool: "CLI: claude-code".into(),
        tokens: Some(Tokens {
            input: total,
            total,
            ..Tokens::default()
        }),
        cost_usd_micros: Some(micros),
    }
}

fn change(
    hash: &str,
    when: Option<DateTime<Utc>>,
    records: Vec<UsageRecord>,
    intents: &[&str],
) -> ChangeUsage {
    ChangeUsage {
        hash: hash.into(),
        at: when,
        state: if records.is_empty() {
            UsageState::NotRecorded
        } else {
            UsageState::Recorded
        },
        records,
        intents: intents.iter().map(|s| s.to_string()).collect(),
    }
}

fn report(changes: &[ChangeUsage], window: Window) -> UsageReport {
    let intents = BTreeMap::from([(
        "uid-1".to_string(),
        IntentLabel {
            key: "ATOM-1".into(),
            title: "Ship export".into(),
        },
    )]);
    usage_report("main", changes, &intents, window).unwrap()
}

#[test]
fn sums_each_record_once_and_groups_it() {
    let changes = [
        change(
            "A",
            at(10, 9),
            vec![record("r1", "opus", 1_250_000, 1_200)],
            &["uid-1"],
        ),
        change(
            "B",
            at(11, 9),
            vec![record("r2", "haiku", 500_000, 500)],
            &[],
        ),
        change("C", at(11, 10), vec![], &[]),
    ];
    let r = report(&changes, Window::default());

    assert_eq!(r.total.records, 2);
    assert_eq!(r.total.cost_usd_micros, 1_750_000);
    assert_eq!(r.total.cost_usd, 1.75);
    assert_eq!(r.total.tokens.total, 1_700);
    assert_eq!(
        (
            r.coverage.changes,
            r.coverage.with_usage,
            r.coverage.without_usage
        ),
        (3, 2, 1)
    );
    let days: Vec<_> = r
        .by_day
        .iter()
        .map(|d| (d.date, d.changes, d.ai_changes, d.usage.cost_usd_micros))
        .collect();
    assert_eq!(
        days,
        [(date(10), 1, 1, 1_250_000), (date(11), 2, 1, 500_000)]
    );
    let models: Vec<_> = r
        .by_model
        .iter()
        .map(|m| (m.model.as_str(), m.usage.cost_usd_micros))
        .collect();
    assert_eq!(models, [("opus", 1_250_000), ("haiku", 500_000)]);
    assert_eq!(r.by_tool.len(), 1);
    assert_eq!(r.by_tool[0].usage.cost_usd_micros, 1_750_000);
    assert_eq!(r.by_intent.len(), 1);
    assert_eq!(
        (r.by_intent[0].key.as_str(), r.by_intent[0].title.as_str()),
        ("ATOM-1", "Ship export")
    );
    assert_eq!(r.by_intent[0].usage.cost_usd_micros, 1_250_000);
    assert_eq!(r.unattributed.cost_usd_micros, 500_000);
}

#[test]
fn a_record_shared_by_two_changes_counts_once_on_the_earlier() {
    let shared = record("turn-1", "opus", 2_000_000, 100);
    let changes = [
        change("LATE", at(12, 9), vec![shared.clone()], &[]),
        change("EARLY", at(10, 9), vec![shared], &["uid-1"]),
    ];
    let r = report(&changes, Window::default());

    assert_eq!(r.total.records, 1);
    assert_eq!(r.total.cost_usd_micros, 2_000_000);
    assert_eq!(r.coverage.duplicate_records, 1);
    let days: Vec<_> = r
        .by_day
        .iter()
        .map(|d| (d.date, d.ai_changes, d.usage.cost_usd_micros))
        .collect();
    assert_eq!(days, [(date(10), 1, 2_000_000), (date(12), 1, 0)]);
    // Evidence for an intent on either carrier attributes the record.
    assert_eq!(r.by_intent[0].usage.cost_usd_micros, 2_000_000);
    assert_eq!(r.unattributed.records, 0);
}

#[test]
fn adjacent_windows_never_count_a_shared_record_twice() {
    let shared = record("turn-1", "opus", 2_000_000, 100);
    let changes = [
        change("EARLY", at(10, 9), vec![shared.clone()], &[]),
        change("LATE", at(12, 9), vec![shared], &[]),
    ];
    let first = report(
        &changes,
        Window {
            from: Some(date(10)),
            to: Some(date(11)),
        },
    );
    let second = report(
        &changes,
        Window {
            from: Some(date(12)),
            to: None,
        },
    );

    assert_eq!(first.total.cost_usd_micros, 2_000_000);
    assert_eq!(second.total.cost_usd_micros, 0);
    assert_eq!(
        (second.coverage.changes, second.coverage.duplicate_records),
        (1, 1)
    );
    assert_eq!(second.from, Some(date(12)));
}

#[test]
fn copies_that_disagree_are_left_out_and_reported() {
    let changes = [
        change(
            "A",
            at(10, 9),
            vec![record("r1", "opus", 1_000_000, 10)],
            &[],
        ),
        change(
            "B",
            at(10, 10),
            vec![record("r1", "opus", 3_000_000, 10)],
            &[],
        ),
        change(
            "C",
            at(10, 11),
            vec![record("r1", "opus", 1_000_000, 10)],
            &[],
        ),
        change(
            "D",
            at(10, 12),
            vec![record("r2", "opus", 250_000, 10)],
            &[],
        ),
    ];
    let r = report(&changes, Window::default());

    assert_eq!(r.total.cost_usd_micros, 250_000);
    assert_eq!(r.coverage.conflicting_records, 1);
    assert_eq!(r.coverage.duplicate_records, 0);
}

#[test]
fn unreported_cost_and_tokens_are_counted_as_gaps_not_zero() {
    let silent = UsageRecord {
        tokens: None,
        cost_usd_micros: None,
        ..record("r1", "opus", 0, 0)
    };
    let r = report(
        &[change("A", at(10, 9), vec![silent], &[])],
        Window::default(),
    );

    assert_eq!(r.total.records, 1);
    assert_eq!(r.total.cost_usd_micros, 0);
    assert_eq!(
        (
            r.coverage.records_without_cost,
            r.coverage.records_without_tokens
        ),
        (1, 1)
    );
}

#[test]
fn an_undated_change_counts_only_when_no_window_is_asked() {
    let changes = [change(
        "A",
        None,
        vec![record("r1", "opus", 1_000_000, 10)],
        &[],
    )];
    let all = report(&changes, Window::default());
    let windowed = report(
        &changes,
        Window {
            from: Some(date(1)),
            to: None,
        },
    );

    assert_eq!(all.total.cost_usd_micros, 1_000_000);
    assert_eq!(all.coverage.undated_changes, 1);
    assert!(all.by_day.is_empty());
    assert_eq!(windowed.total.cost_usd_micros, 0);
    assert_eq!(windowed.coverage.changes, 0);
}

#[test]
fn a_change_that_serves_two_intents_counts_for_both() {
    let changes = [change(
        "A",
        at(10, 9),
        vec![record("r1", "opus", 1_000_000, 10)],
        &["uid-1", "uid-2"],
    )];
    let r = report(&changes, Window::default());

    assert_eq!(r.total.cost_usd_micros, 1_000_000);
    let rows: Vec<_> = r
        .by_intent
        .iter()
        .map(|i| (i.key.as_str(), i.usage.cost_usd_micros))
        .collect();
    // An intent the caller could not label keeps its uid as the key.
    assert_eq!(rows, [("ATOM-1", 1_000_000), ("uid-2", 1_000_000)]);
}

#[test]
fn refuses_to_wrap_a_total() {
    let changes = [
        change("A", at(10, 9), vec![record("r1", "opus", u64::MAX, 1)], &[]),
        change("B", at(10, 10), vec![record("r2", "opus", 1, 1)], &[]),
    ];
    let result = usage_report("main", &changes, &BTreeMap::new(), Window::default());

    assert_eq!(result, Err(UsageError::Overflow));
}

#[test]
fn the_result_does_not_depend_on_the_order_changes_are_given_in() {
    let shared = record("turn-1", "opus", 2_000_000, 100);
    let mut changes = vec![
        change("B", at(10, 9), vec![shared.clone()], &[]),
        change("A", at(10, 9), vec![shared], &["uid-1"]),
        change("C", at(9, 9), vec![record("r2", "haiku", 1, 1)], &[]),
    ];
    let forward = report(&changes, Window::default());
    changes.reverse();
    let backward = report(&changes, Window::default());

    assert_eq!(forward, backward);
}
