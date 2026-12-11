//! The numbers of an overview: each repository's, and their sums.
//! Pure: what each repository answered goes in, the overview comes out.

use std::collections::BTreeMap;

use chrono::NaiveDate;
use serde::Serialize;

use super::delivery::{DayCount, Delivery};
use super::intents::IntentSummary;
use super::outcomes::OutcomeReport;
use super::overview_outcome::{fold_outcome, Folding};
pub use super::overview_outcome::{OutcomeRepository, OverviewOutcome};
pub use super::usage::DaySpend;
use super::usage::{ModelUsage, Spend, ToolUsage, UsageError, UsageReport, Window};

/// The kind of an intent that reviews another.
const REVIEW_KIND: &str = "review";
/// The status of an intent that waits for a review.
const NEEDS_REVIEW: &str = "needs-review";

/// One repository of the overview.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct RepositoryOverview {
    pub key: String,
    pub name: String,
    /// The repository's default view: where merged work lives.
    pub view: String,
    /// `false` when the repository could not be read; its numbers are then
    /// empty and it is not part of the totals.
    pub available: bool,
    /// AI usage inside the requested days of every change the repository has
    /// pushed, merged or not.
    pub usage: Spend,
    /// Of that, the usage of changes the default view lists.
    pub usage_merged: Spend,
    /// Of `usage`, what no intent explains.
    pub unattributed: Spend,
    /// `usage` day by day (days with no pushed change are left out).
    pub by_day: Vec<DaySpend>,
    /// `usage` by model, largest spend first.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub by_model: Vec<ModelUsage>,
    /// Pushed changes inside the requested days, on any view.
    pub changes: u64,
    /// Of those, changes that carry recorded AI usage.
    pub ai_changes: u64,
    pub intents_by_status: BTreeMap<String, u64>,
    /// Intents waiting for a review.
    pub waiting_review: u64,
    /// Intents finished inside the requested days.
    pub completed: u64,
    /// Intent files the repository has that do not read as an intent (changes
    /// that edited one concurrently can leave it so). They are in none of
    /// the counts above.
    pub unreadable_intents: u64,
}

/// Work across the repositories that names no outcome.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UnlinkedWork {
    pub intents: u64,
    /// Inside the requested days.
    pub usage: Spend,
    pub usage_all_time: Spend,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Overview {
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = Date))]
    pub from: Option<NaiveDate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<String>, format = Date))]
    pub to: Option<NaiveDate>,
    /// AI usage of the available repositories inside the requested days: all
    /// pushed work, merged or not.
    pub total: Spend,
    /// Of that, work already in the repositories' default views.
    pub merged: Spend,
    pub by_day: Vec<DaySpend>,
    /// By spend, largest first.
    pub by_model: Vec<ModelUsage>,
    /// By spend, largest first.
    pub by_tool: Vec<ToolUsage>,
    /// What was finished inside the requested days across the available
    /// repositories, and how many intents were waiting for review when they
    /// began.
    pub delivery: Delivery,
    /// By spend, largest first; unavailable repositories last.
    pub repositories: Vec<RepositoryOverview>,
    /// By spend inside the requested days, largest first.
    pub outcomes: Vec<OverviewOutcome>,
    pub unlinked: UnlinkedWork,
    pub unavailable_repositories: u64,
    /// Repositories named in the request that the caller may not read. They are left out
    /// of every list and total above; only their number is told, so a page
    /// can say why an overview someone was let into looks empty.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub restricted_repositories: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}

/// What one repository contributes: its identity and, when it could be read,
/// its numbers.
pub struct RepositoryPart {
    pub key: String,
    pub name: String,
    pub view: String,
    pub read: Option<RepositoryNumbers>,
}

pub struct RepositoryNumbers {
    pub delivery: Delivery,
    /// Usage of every pushed change, on any view.
    pub usage: UsageReport,
    /// Usage of the default view's changes.
    pub merged: Spend,
    pub intents: Vec<IntentSummary>,
    pub outcomes: OutcomeReport,
    /// Intent files that did not read as an intent.
    pub unreadable: u64,
}

impl RepositoryNumbers {
    /// One repository's numbers inside `window`, from the model of its
    /// default view built across views (each intent as the view holding its
    /// newest version has it).
    pub fn of(model: &super::model::InsightsModel, window: Window) -> Result<Self, UsageError> {
        Ok(Self {
            usage: model.usage_all_views(window)?,
            merged: model.usage(window)?.total,
            delivery: model.delivery(window),
            intents: model.intents(None)?,
            outcomes: model.outcomes(window)?,
            unreadable: model.unreadable_intents().len() as u64,
        })
    }
}

pub(super) fn add_counts(into: &mut BTreeMap<String, u64>, from: &BTreeMap<String, u64>) {
    for (status, count) in from {
        *into.entry(status.clone()).or_insert(0) += count;
    }
}

/// Two splits by model as one: a model both name has their sum, highest cost
/// first and by name where two cost the same.
pub(super) fn add_models(
    known: Vec<ModelUsage>,
    more: &[ModelUsage],
) -> Result<Vec<ModelUsage>, UsageError> {
    let mut models: BTreeMap<(String, String), Spend> = known
        .into_iter()
        .map(|model| ((model.vendor, model.model), model.usage))
        .collect();
    for model in more {
        let key = (model.vendor.clone(), model.model.clone());
        let sum = models.get(&key).copied().unwrap_or_default();
        models.insert(key, sum.plus(model.usage)?);
    }
    let mut merged: Vec<ModelUsage> = models
        .into_iter()
        .map(|((vendor, model), usage)| ModelUsage {
            vendor,
            model,
            usage,
        })
        .collect();
    merged.sort_by_key(|model| std::cmp::Reverse(model.usage.cost_usd_micros));
    Ok(merged)
}

/// Models by what they cost, largest first; equal spend falls back to the name.
fn largest_first(mut models: Vec<ModelUsage>) -> Vec<ModelUsage> {
    models.sort_by(|a, b| {
        b.usage
            .cost_usd_micros
            .cmp(&a.usage.cost_usd_micros)
            .then_with(|| (&a.vendor, &a.model).cmp(&(&b.vendor, &b.model)))
    });
    models
}

/// Two lists of days as one: a day both name has their sum, in date order.
pub(super) fn add_days(
    known: Vec<DaySpend>,
    more: &[DaySpend],
) -> Result<Vec<DaySpend>, UsageError> {
    let mut days: BTreeMap<NaiveDate, Spend> =
        known.into_iter().map(|day| (day.date, day.usage)).collect();
    for day in more {
        let sum = days.get(&day.date).copied().unwrap_or_default();
        days.insert(day.date, sum.plus(day.usage)?);
    }
    Ok(days
        .into_iter()
        .map(|(date, usage)| DaySpend { date, usage })
        .collect())
}

/// Put the repositories' numbers side by side and add them up.
pub fn overview(window: Window, mut parts: Vec<RepositoryPart>) -> Result<Overview, UsageError> {
    // Key order makes the choice between equally detailed descriptions stable.
    parts.sort_by(|a, b| a.key.cmp(&b.key));

    let mut total = Spend::default();
    let mut merged = Spend::default();
    let mut days: BTreeMap<NaiveDate, Spend> = BTreeMap::new();
    let mut models: BTreeMap<(String, String), Spend> = BTreeMap::new();
    let mut tools: BTreeMap<String, Spend> = BTreeMap::new();
    let mut finished: BTreeMap<NaiveDate, u64> = BTreeMap::new();
    let mut waiting_at_start: Option<u64> = None;
    let mut outcomes: BTreeMap<String, Folding> = BTreeMap::new();
    let mut unlinked = UnlinkedWork::default();
    let mut repositories = Vec::with_capacity(parts.len());

    for part in parts {
        let Some(numbers) = part.read else {
            repositories.push(RepositoryOverview {
                key: part.key,
                name: part.name,
                view: part.view,
                available: false,
                usage: Spend::default(),
                usage_merged: Spend::default(),
                unattributed: Spend::default(),
                by_day: Vec::new(),
                by_model: Vec::new(),
                changes: 0,
                ai_changes: 0,
                intents_by_status: BTreeMap::new(),
                waiting_review: 0,
                completed: 0,
                unreadable_intents: 0,
            });
            continue;
        };
        total = total.plus(numbers.usage.total)?;
        merged = merged.plus(numbers.merged)?;
        for day in &numbers.usage.by_day {
            let sum = days.get(&day.date).copied().unwrap_or_default();
            days.insert(day.date, sum.plus(day.usage)?);
        }
        for model in &numbers.usage.by_model {
            let key = (model.vendor.clone(), model.model.clone());
            let sum = models.get(&key).copied().unwrap_or_default();
            models.insert(key, sum.plus(model.usage)?);
        }
        for tool in &numbers.usage.by_tool {
            let sum = tools.get(&tool.tool).copied().unwrap_or_default();
            tools.insert(tool.tool.clone(), sum.plus(tool.usage)?);
        }
        for day in &numbers.delivery.completed_by_day {
            *finished.entry(day.date).or_insert(0) += day.count;
        }
        if let Some(waiting) = numbers.delivery.waiting_review_at_start {
            waiting_at_start = Some(waiting_at_start.unwrap_or(0) + waiting);
        }
        for outcome in numbers.outcomes.outcomes {
            let id = outcome.id.clone();
            let folded = fold_outcome(outcomes.remove(&id), &part.key, outcome)?;
            outcomes.insert(id, folded);
        }
        unlinked = UnlinkedWork {
            intents: unlinked.intents + numbers.outcomes.unlinked.intents.len() as u64,
            usage: unlinked.usage.plus(numbers.outcomes.unlinked.usage)?,
            usage_all_time: unlinked
                .usage_all_time
                .plus(numbers.outcomes.unlinked.usage_all_time)?,
        };
        let mut intents_by_status = BTreeMap::new();
        // A review is about other work; it is not counted as work itself.
        for intent in numbers.intents.iter().filter(|i| i.kind != REVIEW_KIND) {
            *intents_by_status.entry(intent.status.clone()).or_insert(0) += 1;
        }
        repositories.push(RepositoryOverview {
            key: part.key,
            name: part.name,
            view: part.view,
            available: true,
            usage: numbers.usage.total,
            usage_merged: numbers.merged,
            unattributed: numbers.usage.unattributed,
            by_day: numbers
                .usage
                .by_day
                .iter()
                .map(|day| DaySpend {
                    date: day.date,
                    usage: day.usage,
                })
                .collect(),
            by_model: largest_first(numbers.usage.by_model.clone()),
            changes: numbers.usage.coverage.changes,
            ai_changes: numbers.usage.coverage.with_usage,
            waiting_review: intents_by_status.get(NEEDS_REVIEW).copied().unwrap_or(0),
            completed: numbers.delivery.completed,
            unreadable_intents: numbers.unreadable,
            intents_by_status,
        });
    }

    repositories.sort_by(|a, b| {
        b.available
            .cmp(&a.available)
            .then_with(|| b.usage.cost_usd_micros.cmp(&a.usage.cost_usd_micros))
            .then_with(|| a.key.cmp(&b.key))
    });
    let by_model = largest_first(
        models
            .into_iter()
            .map(|((vendor, model), usage)| ModelUsage {
                vendor,
                model,
                usage,
            })
            .collect(),
    );
    let mut by_tool: Vec<ToolUsage> = tools
        .into_iter()
        .map(|(tool, usage)| ToolUsage { tool, usage })
        .collect();
    by_tool.sort_by(|a, b| {
        b.usage
            .cost_usd_micros
            .cmp(&a.usage.cost_usd_micros)
            .then_with(|| a.tool.cmp(&b.tool))
    });
    let mut outcomes: Vec<OverviewOutcome> = outcomes.into_values().map(Folding::finish).collect();
    outcomes.sort_by(|a, b| {
        b.usage
            .cost_usd_micros
            .cmp(&a.usage.cost_usd_micros)
            .then_with(|| a.id.cmp(&b.id))
    });

    Ok(Overview {
        from: window.from,
        to: window.to,
        total,
        merged,
        by_day: days
            .into_iter()
            .map(|(date, usage)| DaySpend { date, usage })
            .collect(),
        by_model,
        by_tool,
        delivery: Delivery {
            completed: finished.values().sum(),
            completed_by_day: finished
                .into_iter()
                .map(|(date, count)| DayCount { date, count })
                .collect(),
            waiting_review_at_start: waiting_at_start,
        },
        unavailable_repositories: repositories.iter().filter(|p| !p.available).count() as u64,
        // The caller's access is the handler's to know; it fills this in.
        restricted_repositories: 0,
        repositories,
        outcomes,
        unlinked,
    })
}

#[cfg(test)]
#[path = "overview_tests.rs"]
pub(crate) mod tests;
