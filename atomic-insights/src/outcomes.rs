//! Business outcomes: what the work is for, and what it has cost.
//!
//! An outcome is a vault goal (`.vault/goals/<id>/_goal.md`) whose front
//! matter says `kind: outcome`: a named, owned thing with a status and a
//! free-text description. Atomic's own tools start a goal for a work session
//! (an agent turn, a pairing session), so a goal without the mark is not an
//! outcome and is not listed as one.
//!
//! Intents name the goals they serve in their `goals` list. So that no spend
//! is counted twice, an intent counts under the **first** outcome it names;
//! the others only list it as related. An intent that names goals but no
//! outcome is work without an outcome.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;

use super::usage::{DaySpend, ModelUsage, Spend};

/// The heading prefix `atomic vault goal start` writes into a goal file.
const HEADING_PREFIX: &str = "Goal:";

/// The `kind` a goal file states to be a business outcome.
const OUTCOME_KIND: &str = "outcome";

/// One thing that must be true for an outcome to count as reached. Written
/// as a checklist item in the outcome's own file and ticked by its owner;
/// finished intents do not tick it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Condition {
    pub text: String,
    pub met: bool,
    /// Since when it has stayed ticked: the time of the change that ticked
    /// it. Absent when it is not ticked, or the file's past cannot be read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub met_at: Option<DateTime<Utc>>,
    /// Who recorded that change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub met_by: Option<String>,
}

/// What an outcome's checklist read once one change had been applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecklistPoint {
    /// When the change was recorded (its header timestamp).
    pub at: Option<DateTime<Utc>>,
    /// Who recorded it.
    pub by: Option<String>,
    pub conditions: Vec<Condition>,
}

/// The checklist written in an outcome file's body.
pub fn conditions_of(body: &str) -> Vec<Condition> {
    body.lines().filter_map(condition).collect()
}

/// `current` with each ticked condition dated from the change since which
/// it has stayed ticked.
///
/// `points` are in the order the view applied their changes. A condition is
/// the same one as long as its wording is; a tick that was later taken back
/// does not count, only the run of ticks that reaches the present.
pub fn ticked_since(current: &[Condition], points: &[ChecklistPoint]) -> Vec<Condition> {
    current
        .iter()
        .map(|condition| {
            let ticked_at = |point: &&ChecklistPoint| {
                point
                    .conditions
                    .iter()
                    .any(|then| then.met && then.text == condition.text)
            };
            let since = points
                .iter()
                .rev()
                .take_while(ticked_at)
                .last()
                .filter(|_| condition.met);
            Condition {
                met_at: since.and_then(|point| point.at),
                met_by: since.and_then(|point| point.by.clone()),
                ..condition.clone()
            }
        })
        .collect()
}

/// A checklist line (`- [ ] text`, `- [x] text`, `*` works too), if `line`
/// is one.
fn condition(line: &str) -> Option<Condition> {
    let item = line.trim_start();
    let item = item
        .strip_prefix("- ")
        .or_else(|| item.strip_prefix("* "))?;
    let (met, text) = if let Some(text) = item.strip_prefix("[ ]") {
        (false, text)
    } else {
        let text = item
            .strip_prefix("[x]")
            .or_else(|| item.strip_prefix("[X]"))?;
        (true, text)
    };
    let text = text.trim();
    (!text.is_empty()).then(|| Condition {
        text: text.to_string(),
        met,
        met_at: None,
        met_by: None,
    })
}

/// A goal's vault entry, as far as an outcome needs it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GoalDoc {
    /// What the file says the goal is; `outcome` for a business outcome.
    pub kind: Option<String>,
    pub title: Option<String>,
    /// The body without its heading and its checklist.
    pub description: String,
    pub conditions: Vec<Condition>,
    pub owner: Option<String>,
    pub status: Option<String>,
    pub started_at: Option<DateTime<Utc>>,
    /// What the file says may be spent on the goal, in millionths of a dollar.
    pub budget_usd_micros: Option<u64>,
    /// The day the file says the goal is due.
    pub due: Option<NaiveDate>,
}

/// Dollars as a goal's file may state them: a number, or text such as
/// `"$1,250.50"`. Nothing for a negative amount or text that is not one.
fn dollars_as_micros(value: &serde_json::Value) -> Option<u64> {
    let dollars = match value {
        serde_json::Value::Number(number) => number.as_f64(),
        serde_json::Value::String(text) => text
            .trim()
            .trim_start_matches('$')
            .replace(',', "")
            .parse()
            .ok(),
        _ => None,
    }?;
    (dollars.is_finite() && dollars >= 0.0).then(|| (dollars * 1_000_000.0).round() as u64)
}

/// A day as a goal's file may state it: `YYYY-MM-DD`, or a full timestamp.
fn day_of(text: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .or_else(|| {
            DateTime::parse_from_rfc3339(text)
                .ok()
                .map(|at| at.with_timezone(&Utc).date_naive())
        })
}

impl GoalDoc {
    /// Read a goal entry: its front matter (as JSON) and its markdown body.
    /// The first heading is the title, the rest of the body the description.
    pub fn read(frontmatter: &serde_json::Value, body: &str) -> Self {
        let field = |key: &str| {
            frontmatter
                .get(key)
                .and_then(|value| value.as_str())
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        let mut lines = body.lines().skip_while(|line| line.trim().is_empty());
        let heading = lines
            .clone()
            .next()
            .and_then(|line| line.strip_prefix('#'))
            .map(|line| line.trim_start_matches('#').trim())
            .map(|line| line.strip_prefix(HEADING_PREFIX).unwrap_or(line).trim());
        let rest: Vec<&str> = match heading {
            Some(_) => lines.by_ref().skip(1).collect(),
            None => lines.collect(),
        };
        let description: Vec<&str> = rest
            .iter()
            .copied()
            .filter(|line| condition(line).is_none())
            .collect();
        Self {
            kind: field("kind"),
            title: field("title")
                .or_else(|| heading.filter(|text| !text.is_empty()).map(str::to_string)),
            description: description.join("\n").trim().to_string(),
            conditions: conditions_of(&rest.join("\n")),
            owner: field("developer").or_else(|| field("owner")),
            status: field("status"),
            started_at: field("started_at")
                .and_then(|at| DateTime::parse_from_rfc3339(&at).ok())
                .map(|at| at.with_timezone(&Utc)),
            budget_usd_micros: frontmatter.get("budget").and_then(dollars_as_micros),
            due: field("due").as_deref().and_then(day_of),
        }
    }

    /// Whether the file marks the goal as a business outcome.
    pub fn is_outcome(&self) -> bool {
        self.kind.as_deref() == Some(OUTCOME_KIND)
    }
}

/// One business outcome of a view, with the intents that count under it.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Outcome {
    /// Stable name of the goal the outcome is recorded as.
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// As the goal file states it, for example `active`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    /// What must be true for the outcome to count as reached, as its owner
    /// wrote and ticked it. Empty when the owner wrote none.
    pub conditions: Vec<Condition>,
    /// Whether every condition is met (never true without conditions).
    pub accepted: bool,
    /// Uids of the intents that count under this outcome (they name it first).
    pub intents: Vec<String>,
    /// Uids of intents that name this outcome after another one: related
    /// work, whose spend is counted under their first outcome.
    pub related_intents: Vec<String>,
    /// How many of `intents` are in each status. Finished intents are work
    /// done, not proof that the outcome was reached.
    pub intents_by_status: BTreeMap<String, u64>,
    /// How many of `intents` are finished or waiting for review and have no
    /// finished review.
    pub unreviewed_intents: u64,
    /// AI usage inside the requested days of the changes made for `intents`
    /// and for the reviews of them, on any view, each record once. The
    /// outcomes and `unlinked` are parts of one total: a change that is
    /// evidence for intents under several outcomes counts with the intent it
    /// was made for.
    pub usage: Spend,
    /// The same with no limit on the days.
    pub usage_all_time: Spend,
    /// `usage` by the UTC day its changes were recorded, in date order; days
    /// with none are left out. What a trend over the period is drawn from.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_day: Vec<DaySpend>,
    /// `usage` by the model that did the work, highest cost first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsage>,
    /// `usage_all_time` by the UTC day its changes were recorded, in date
    /// order; days with none are left out. What a cumulative curve is drawn from.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_day_all_time: Vec<DaySpend>,
    /// What the goal's file says may be spent on it, in millionths of a dollar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_usd_micros: Option<u64>,
    /// The day the goal's file says it is due.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = Date))]
    pub due: Option<NaiveDate>,
}

/// Work that names no outcome.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Unlinked {
    pub intents: Vec<String>,
    pub intents_by_status: BTreeMap<String, u64>,
    /// Inside the requested days. Includes what reviews of this work cost,
    /// and reviews that review no work that counts under an outcome.
    pub usage: Spend,
    pub usage_all_time: Spend,
}

/// A view's outcomes. Spend that no intent explains is not here: it is the
/// usage report's `unattributed`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OutcomeReport {
    pub view: String,
    /// By spend, largest first.
    pub outcomes: Vec<Outcome>,
    pub unlinked: Unlinked,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32) -> Option<DateTime<Utc>> {
        DateTime::parse_from_rfc3339(&format!("2026-11-{day:02}T09:00:00+00:00"))
            .ok()
            .map(|at| at.with_timezone(&Utc))
    }

    fn point(day: u32, by: &str, body: &str) -> ChecklistPoint {
        ChecklistPoint {
            at: at(day),
            by: Some(by.to_string()),
            conditions: conditions_of(body),
        }
    }

    /// A ticked condition is dated from the change since which it has stayed
    /// ticked: an earlier tick that was taken back does not count, and a
    /// condition that is not ticked now has no date at all.
    #[test]
    fn a_condition_is_dated_from_the_change_that_last_ticked_it() {
        let points = [
            point(
                10,
                "dana",
                "- [ ] Guest checkout is live\n- [ ] Errors under 1%\n",
            ),
            point(
                11,
                "dana",
                "- [x] Guest checkout is live\n- [ ] Errors under 1%\n",
            ),
            point(
                12,
                "lee",
                "- [ ] Guest checkout is live\n- [x] Errors under 1%\n",
            ),
            point(
                14,
                "lee",
                "- [x] Guest checkout is live\n- [ ] Errors under 1%\n",
            ),
            point(
                15,
                "dana",
                "- [x] Guest checkout is live\n- [ ] Errors under 1%\n- [x] New\n",
            ),
        ];
        let now = conditions_of("- [x] Guest checkout is live\n- [ ] Errors under 1%\n- [x] New\n");

        let dated = ticked_since(&now, &points);

        let seen: Vec<_> = dated
            .iter()
            .map(|c| (c.text.as_str(), c.met, c.met_at, c.met_by.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("Guest checkout is live", true, at(14), Some("lee")),
                ("Errors under 1%", false, None, None),
                ("New", true, at(15), Some("dana")),
            ]
        );
        // With no history to read, the conditions come back as they are.
        assert_eq!(ticked_since(&now, &[]), now);
    }

    #[test]
    fn reads_a_goal_as_the_cli_writes_it() {
        let front = serde_json::json!({
            "developer": "dana", "goal_id": "service-health", "status": "active",
            "started_at": "2026-11-19T06:44:58.843457+00:00", "turns": 0,
        });
        let goal = GoalDoc::read(
            &front,
            "# Goal: Customers can see service health\n\nOne page, always current.\n",
        );

        assert_eq!(
            goal.title.as_deref(),
            Some("Customers can see service health")
        );
        assert_eq!(goal.description, "One page, always current.");
        assert_eq!(goal.owner.as_deref(), Some("dana"));
        assert_eq!(goal.status.as_deref(), Some("active"));
        assert!(goal.started_at.is_some());
    }

    #[test]
    fn a_checklist_in_the_goal_file_is_what_counts_as_done() {
        let goal = GoalDoc::read(
            &serde_json::Value::Null,
            "# Goal: Teams adopt Atomic\n\nDesign partners keep their Git hosting.\n\n\
             - [x] Push and pull match on the parity suite\n\
             - [ ] Two teams run a week of real work\n\
             * [X] Install takes under 30 minutes\n\
             - not a checkbox\n- [ ]\n",
        );

        let conditions: Vec<(&str, bool)> = goal
            .conditions
            .iter()
            .map(|c| (c.text.as_str(), c.met))
            .collect();
        assert_eq!(
            conditions,
            [
                ("Push and pull match on the parity suite", true),
                ("Two teams run a week of real work", false),
                ("Install takes under 30 minutes", true),
            ]
        );
        // The checklist is not repeated in the description; other text stays.
        assert_eq!(
            goal.description,
            "Design partners keep their Git hosting.\n\n- not a checkbox\n- [ ]"
        );
    }

    #[test]
    fn a_goal_is_an_outcome_when_its_front_matter_marks_it() {
        let marked = GoalDoc::read(&serde_json::json!({"kind": "outcome"}), "# Goal: x\n");
        assert!(marked.is_outcome());

        // What `atomic vault goal start` writes: a work session.
        let session = GoalDoc::read(
            &serde_json::json!({"developer": "dana", "status": "active", "turns": 0}),
            "# Goal: swift-meadow-a3f2\n",
        );
        assert!(!session.is_outcome());
        assert!(!GoalDoc::read(&serde_json::json!({"kind": "session"}), "").is_outcome());
    }

    #[test]
    fn a_goal_with_no_heading_keeps_its_text_as_the_description() {
        let goal = GoalDoc::read(&serde_json::Value::Null, "Just some notes.\n");

        assert_eq!(goal.title, None);
        assert_eq!(goal.description, "Just some notes.");
        assert_eq!(goal.owner, None);
    }

    /// A goal's file may say what can be spent on it and when it is due. The
    /// budget is dollars, as a number or as text; anything else is no budget.
    #[test]
    fn a_goal_file_can_state_a_budget_and_a_due_date() {
        let read = |frontmatter: serde_json::Value| GoalDoc::read(&frontmatter, "# Goal\n");
        let stated =
            read(serde_json::json!({ "kind": "outcome", "budget": 250, "due": "2026-12-15" }));
        assert_eq!(stated.budget_usd_micros, Some(250_000_000));
        assert_eq!(stated.due, NaiveDate::from_ymd_opt(2026, 12, 15));

        let as_text =
            read(serde_json::json!({ "budget": "$1,250.50", "due": "2026-12-15T00:00:00Z" }));
        assert_eq!(as_text.budget_usd_micros, Some(1_250_500_000));
        assert_eq!(as_text.due, NaiveDate::from_ymd_opt(2026, 12, 15));

        let unstated = read(serde_json::json!({ "budget": "a lot", "due": "soon" }));
        assert_eq!((unstated.budget_usd_micros, unstated.due), (None, None));
        assert_eq!(
            read(serde_json::json!({ "budget": -5 })).budget_usd_micros,
            None
        );
    }
}
