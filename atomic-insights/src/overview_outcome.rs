//! One business outcome across the repositories: the repositories' shares of it
//! folded into one, and whose description of it is shown.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate, Utc};
use serde::Serialize;

use super::outcomes::{Condition, Outcome};
use super::overview::{add_counts, add_days, add_models};
use super::usage::{DaySpend, ModelUsage, Spend, UsageError};

/// One repository's share of an outcome.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OutcomeRepository {
    pub key: String,
    pub intents_by_status: BTreeMap<String, u64>,
    pub unreviewed_intents: u64,
    /// Inside the requested days.
    pub usage: Spend,
    pub usage_all_time: Spend,
}

/// A business outcome across the repositories. Goals marked as outcomes with
/// the same id in different repositories are one outcome. Its title, owner,
/// description, conditions, budget and due date come from the repository that
/// describes it most fully (the first by key when two do equally), named
/// in `described_in`; repositories that describe it otherwise are listed in
/// `described_differently_in`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct OverviewOutcome {
    pub id: String,
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<DateTime<Utc>>,
    pub conditions: Vec<Condition>,
    pub accepted: bool,
    /// Where the work is, largest spend first.
    pub repositories: Vec<OutcomeRepository>,
    pub intents_by_status: BTreeMap<String, u64>,
    pub unreviewed_intents: u64,
    /// Inside the requested days.
    pub usage: Spend,
    pub usage_all_time: Spend,
    /// `usage` by the UTC day its changes were recorded, across repositories, in
    /// date order; days with none are left out.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_day: Vec<DaySpend>,
    /// `usage` by the model that did the work, across repositories, highest cost first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsage>,
    /// `usage_all_time` by day, across repositories, in date order.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_day_all_time: Vec<DaySpend>,
    /// What the goal's file says may be spent on it, in millionths of a dollar.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget_usd_micros: Option<u64>,
    /// The day the goal's file says it is due.
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = Date))]
    pub due: Option<NaiveDate>,
    /// The repository whose goal file the title, owner, status, description,
    /// conditions, budget and due date above were read from.
    pub described_in: String,
    /// The other repositories whose goal file says something else, by key.
    /// Their words are not shown here; each repository's own `outcomes` has
    /// them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub described_differently_in: Vec<String>,
}

/// How fully a repository describes an outcome. Compared field by field, in
/// this order: more conditions first, then a title of its own, a
/// description, a budget, a due date, a status.
#[derive(Debug, Clone, Copy, Default, PartialEq, PartialOrd)]
struct Detail {
    conditions: usize,
    titled: bool,
    described: bool,
    budget: bool,
    due: bool,
    status: bool,
}

/// What a repository's file says an outcome is, as far as two can differ.
#[derive(Debug, Clone, PartialEq)]
struct Words {
    title: String,
    description: String,
    owner: Option<String>,
    status: Option<String>,
    started_at: Option<DateTime<Utc>>,
    accepted: bool,
    conditions: Vec<Condition>,
    budget_usd_micros: Option<u64>,
    due: Option<NaiveDate>,
}

impl Words {
    fn of(outcome: &Outcome) -> Self {
        Words {
            title: outcome.title.clone(),
            description: outcome.description.clone(),
            owner: outcome.owner.clone(),
            status: outcome.status.clone(),
            started_at: outcome.started_at,
            accepted: outcome.accepted,
            conditions: outcome.conditions.clone(),
            budget_usd_micros: outcome.budget_usd_micros,
            due: outcome.due,
        }
    }

    fn detail(&self, id: &str) -> Detail {
        Detail {
            conditions: self.conditions.len(),
            titled: self.title != id,
            described: !self.description.is_empty(),
            budget: self.budget_usd_micros.is_some(),
            due: self.due.is_some(),
            status: self.status.is_some(),
        }
    }

    /// Whether two files say the same thing. When a condition was ticked,
    /// and by whom, is each repository's own history and is not compared.
    fn says_the_same_as(&self, other: &Words) -> bool {
        let stated = |words: &Words| -> Vec<(String, bool)> {
            words
                .conditions
                .iter()
                .map(|condition| (condition.text.clone(), condition.met))
                .collect()
        };
        (
            &self.title,
            &self.description,
            &self.owner,
            &self.status,
            self.budget_usd_micros,
            self.due,
        ) == (
            &other.title,
            &other.description,
            &other.owner,
            &other.status,
            other.budget_usd_micros,
            other.due,
        ) && stated(self) == stated(other)
    }
}

/// One outcome while the repositories' shares of it are being added up.
#[derive(Debug)]
pub(super) struct Folding {
    id: String,
    /// What each repository's file says, in the order the repositories were read
    /// (by key).
    described: Vec<(String, Words)>,
    repositories: Vec<OutcomeRepository>,
    intents_by_status: BTreeMap<String, u64>,
    unreviewed_intents: u64,
    usage: Spend,
    usage_all_time: Spend,
    by_day: Vec<DaySpend>,
    by_model: Vec<ModelUsage>,
    by_day_all_time: Vec<DaySpend>,
}

/// Fold one repository's share of an outcome into the overview's outcome.
pub(super) fn fold_outcome(
    known: Option<Folding>,
    key: &str,
    outcome: Outcome,
) -> Result<Folding, UsageError> {
    let mut folding = known.unwrap_or_else(|| Folding {
        id: outcome.id.clone(),
        described: Vec::new(),
        repositories: Vec::new(),
        intents_by_status: BTreeMap::new(),
        unreviewed_intents: 0,
        usage: Spend::default(),
        usage_all_time: Spend::default(),
        by_day: Vec::new(),
        by_model: Vec::new(),
        by_day_all_time: Vec::new(),
    });
    folding
        .described
        .push((key.to_string(), Words::of(&outcome)));
    add_counts(&mut folding.intents_by_status, &outcome.intents_by_status);
    folding.unreviewed_intents += outcome.unreviewed_intents;
    folding.usage = folding.usage.plus(outcome.usage)?;
    folding.usage_all_time = folding.usage_all_time.plus(outcome.usage_all_time)?;
    folding.by_day = add_days(folding.by_day, &outcome.by_day)?;
    folding.by_day_all_time = add_days(folding.by_day_all_time, &outcome.by_day_all_time)?;
    folding.by_model = add_models(folding.by_model, &outcome.by_model)?;
    folding.repositories.push(OutcomeRepository {
        key: key.to_string(),
        intents_by_status: outcome.intents_by_status,
        unreviewed_intents: outcome.unreviewed_intents,
        usage: outcome.usage,
        usage_all_time: outcome.usage_all_time,
    });
    Ok(folding)
}

impl Folding {
    /// The outcome once every repository has been read: the fullest
    /// description (the first read, where two are equally full), whose it
    /// is, and which other repositories say something else.
    pub(super) fn finish(self) -> OverviewOutcome {
        let Folding { id, described, .. } = self;
        let mut fullest = 0;
        for (index, (_, words)) in described.iter().enumerate() {
            if words.detail(&id) > described[fullest].1.detail(&id) {
                fullest = index;
            }
        }
        let (described_in, shown) = described[fullest].clone();
        let mut described_differently_in: Vec<String> = described
            .iter()
            .filter(|(_, words)| !words.says_the_same_as(&shown))
            .map(|(key, _)| key.clone())
            .collect();
        described_differently_in.sort();

        let mut repositories = self.repositories;
        repositories.sort_by(|a, b| {
            b.usage
                .cost_usd_micros
                .cmp(&a.usage.cost_usd_micros)
                .then_with(|| a.key.cmp(&b.key))
        });
        OverviewOutcome {
            id,
            title: shown.title,
            description: shown.description,
            owner: shown.owner,
            status: shown.status,
            started_at: shown.started_at,
            accepted: shown.accepted,
            conditions: shown.conditions,
            repositories,
            intents_by_status: self.intents_by_status,
            unreviewed_intents: self.unreviewed_intents,
            usage: self.usage,
            usage_all_time: self.usage_all_time,
            by_day: self.by_day,
            by_model: self.by_model,
            by_day_all_time: self.by_day_all_time,
            budget_usd_micros: shown.budget_usd_micros,
            due: shown.due,
            described_in,
            described_differently_in,
        }
    }
}

#[cfg(test)]
#[path = "overview_outcome_tests.rs"]
mod tests;
