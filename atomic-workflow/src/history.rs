//! When an intent's status changed, read off the changes that wrote its file.
//!
//! An intent stores its status, not when it got there. The history does:
//! every pushed change that wrote the intent's file left the file in some
//! status, and the change carries the time it was recorded.

use chrono::{DateTime, Utc};

/// The status an intent's file held after one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusPoint {
    pub change: String,
    /// When the change was recorded (its header timestamp).
    pub at: Option<DateTime<Utc>>,
    pub status: String,
}

/// The points at which the status became something else.
///
/// `points` are in the order the view applies their changes, and stay in it:
/// each status was read with exactly the changes before it applied, so that
/// order, not the changes' clocks, is the one in which the statuses followed
/// each other.
pub fn transitions(points: &[StatusPoint]) -> Vec<StatusPoint> {
    let mut kept: Vec<StatusPoint> = Vec::new();
    for point in points {
        if kept.last().is_none_or(|last| last.status != point.status) {
            kept.push(point.clone());
        }
    }
    kept
}

/// When the intent last entered `status`, if it is the status the history
/// ends in. For a `done` intent this is when it was completed.
pub fn since(history: &[StatusPoint], status: &str) -> Option<DateTime<Utc>> {
    history
        .last()
        .filter(|latest| latest.status == status)
        .and_then(|latest| latest.at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    fn at(day: u32) -> Option<DateTime<Utc>> {
        Some(Utc.with_ymd_and_hms(2026, 11, day, 9, 0, 0).unwrap())
    }

    fn point(change: &str, at: Option<DateTime<Utc>>, status: &str) -> StatusPoint {
        StatusPoint {
            change: change.to_string(),
            at,
            status: status.to_string(),
        }
    }

    #[test]
    fn keeps_only_the_changes_that_moved_the_status() {
        // B is an edit that left the status alone.
        let history = transitions(&[
            point("A", at(10), "backlog"),
            point("C", at(11), "in_progress"),
            point("B", at(12), "in_progress"),
            point("D", at(14), "done"),
        ]);

        let steps: Vec<(&str, &str)> = history
            .iter()
            .map(|p| (p.change.as_str(), p.status.as_str()))
            .collect();
        assert_eq!(
            steps,
            [("A", "backlog"), ("C", "in_progress"), ("D", "done")]
        );
        assert_eq!(since(&history, "done"), at(14));
    }

    /// Two people edit the same intent without seeing each other's change:
    /// the view applies the body edit (recorded later) before the change
    /// that closed the intent. The history follows the view, so it still
    /// ends in `done`.
    #[test]
    fn follows_the_order_the_view_applies_changes_in_not_their_clocks() {
        let history = transitions(&[
            point("A", at(10), "backlog"),
            point("C", at(13), "backlog"),
            point("B", at(12), "done"),
        ]);

        let steps: Vec<&str> = history.iter().map(|p| p.status.as_str()).collect();
        assert_eq!(steps, ["backlog", "done"]);
        assert_eq!(since(&history, "done"), at(12));
    }

    #[test]
    fn a_reopened_intent_counts_from_when_it_was_last_closed() {
        let history = transitions(&[
            point("A", at(10), "done"),
            point("B", at(11), "in_progress"),
            point("C", at(13), "done"),
        ]);

        assert_eq!(history.len(), 3);
        assert_eq!(since(&history, "done"), at(13));
    }

    #[test]
    fn says_nothing_when_the_history_does_not_end_in_the_current_status() {
        let history = transitions(&[point("A", at(10), "in_progress")]);

        assert_eq!(since(&history, "done"), None);
        assert_eq!(since(&[], "done"), None);
        // An undated change cannot say when.
        assert_eq!(
            since(&transitions(&[point("A", None, "done")]), "done"),
            None
        );
    }
}
