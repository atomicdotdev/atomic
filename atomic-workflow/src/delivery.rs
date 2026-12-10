//! What got finished in a period, read off the intents' status histories.
//!
//! Nothing stores "how many intents were done last week". The histories do:
//! each says when an intent entered each status, so the count of intents
//! finished in any period, and how many were waiting for review when it
//! began, can be worked out for the past as well as for now.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde::Serialize;

use super::history::StatusPoint;
use super::usage::Window;

const DONE: &str = "done";
const NEEDS_REVIEW: &str = "needs-review";

/// Intents finished on one UTC day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DayCount {
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = Date))]
    pub date: NaiveDate,
    pub count: u64,
}

/// What was finished inside a period.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Delivery {
    /// Intents that are done now and were finished inside the period (an
    /// intent reopened and finished again counts once, on its last finish).
    pub completed: u64,
    /// The same, per day; days with none are left out.
    pub completed_by_day: Vec<DayCount>,
    /// Intents that were waiting for review when the period began. Absent
    /// when the period has no first day.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_review_at_start: Option<u64>,
}

/// The status a history shows at `instant`: the last one entered before it.
fn status_at(history: &[StatusPoint], instant: DateTime<Utc>) -> Option<&str> {
    history
        .iter()
        .take_while(|point| point.at.is_some_and(|at| at < instant))
        .last()
        .map(|point| point.status.as_str())
}

/// Read the delivery of `period` off `intents`: each one's current status
/// and its history (oldest first).
pub fn delivery<'a>(
    intents: impl IntoIterator<Item = (&'a str, &'a [StatusPoint])>,
    period: Window,
) -> Delivery {
    let start = period
        .from
        .map(|day| day.and_time(NaiveTime::MIN).and_utc());
    let mut by_day: BTreeMap<NaiveDate, u64> = BTreeMap::new();
    let mut waiting = 0;
    for (status, history) in intents {
        let finished = history
            .last()
            .filter(|latest| status == DONE && latest.status == DONE)
            .and_then(|latest| latest.at)
            .map(|at| at.date_naive())
            .filter(|day| {
                period.from.is_none_or(|from| *day >= from) && period.to.is_none_or(|to| *day <= to)
            });
        if let Some(day) = finished {
            *by_day.entry(day).or_insert(0) += 1;
        }
        if start.is_some_and(|start| status_at(history, start) == Some(NEEDS_REVIEW)) {
            waiting += 1;
        }
    }
    Delivery {
        completed: by_day.values().sum(),
        completed_by_day: by_day
            .into_iter()
            .map(|(date, count)| DayCount { date, count })
            .collect(),
        waiting_review_at_start: start.map(|_| waiting),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn point(day: u32, status: &str) -> StatusPoint {
        StatusPoint {
            change: format!("C{day}"),
            at: Some(Utc.with_ymd_and_hms(2026, 11, day, 12, 0, 0).unwrap()),
            status: status.to_string(),
        }
    }

    fn day(d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 11, d).unwrap()
    }

    fn week(from: u32, to: u32) -> Window {
        Window {
            from: Some(day(from)),
            to: Some(day(to)),
        }
    }

    #[test]
    fn counts_what_was_finished_inside_the_period() {
        let early = [point(3, "in_progress"), point(5, "done")];
        let late = [point(9, "in_progress"), point(12, "done")];
        // Finished, reopened, finished again: counts once, on the last day.
        let twice = [
            point(4, "done"),
            point(10, "in_progress"),
            point(12, "done"),
        ];
        let open = [point(11, "in_progress")];
        let intents = [
            ("done", &early[..]),
            ("done", &late[..]),
            ("done", &twice[..]),
            ("in_progress", &open[..]),
        ];

        let this_week = delivery(intents, week(8, 14));
        assert_eq!(this_week.completed, 2);
        assert_eq!(
            this_week.completed_by_day,
            [DayCount {
                date: day(12),
                count: 2
            }]
        );
        // The week before is answered from the same histories.
        assert_eq!(delivery(intents, week(1, 7)).completed, 1);
        assert_eq!(delivery(intents, Window::default()).completed, 3);
    }

    #[test]
    fn says_how_many_were_waiting_for_review_when_the_period_began() {
        let waiting = [point(3, "needs-review"), point(9, "done")];
        let later = [point(8, "needs-review")];
        let intents = [("done", &waiting[..]), ("needs-review", &later[..])];

        // On the 8th at midnight only the first was waiting.
        assert_eq!(
            delivery(intents, week(8, 14)).waiting_review_at_start,
            Some(1)
        );
        assert_eq!(
            delivery(intents, week(10, 14)).waiting_review_at_start,
            Some(1)
        );
        assert_eq!(
            delivery(intents, week(1, 7)).waiting_review_at_start,
            Some(0)
        );
        // No first day, no "at the start".
        assert_eq!(
            delivery(intents, Window::default()).waiting_review_at_start,
            None
        );
    }

    #[test]
    fn an_intent_whose_history_does_not_show_its_finish_is_not_dated() {
        // Done now, but the history ends elsewhere (it was read without it).
        let unknown = [point(3, "in_progress")];
        assert_eq!(
            delivery([("done", &unknown[..])], Window::default()).completed,
            0
        );
    }
}
