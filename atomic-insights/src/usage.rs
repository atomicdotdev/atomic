//! AI usage rollup over a view's changes: totals, per day, per model, per
//! tool and per intent.
//!
//! The unit of account is the **usage record** the library derives from a
//! change's provenance header (`ai_usage_records` on a change node): one paid
//! generation, identified by its provider request or its session turn. The
//! same record can sit on several changes (one agent turn that produced two
//! changes), so sums are taken over distinct records, never over changes:
//!
//! - a record is counted once, on the earliest change that carries it;
//! - copies that agree are duplicates and add nothing;
//! - copies that disagree are excluded rather than guessed (the library's
//!   rule), and reported in [`Coverage::conflicting_records`].
//!
//! Deduplication runs over the whole view before the date window is applied,
//! so adjacent windows never count the same record twice.

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

const MICROS_PER_USD: f64 = 1_000_000.0;

/// Token counts as recorded. Cache and reasoning categories can overlap a
/// provider's `total`; do not add the fields to rebuild it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub reasoning: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub total: u64,
}

/// One paid generation, as the library identified it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct UsageRecord {
    pub id: String,
    pub vendor: String,
    pub model: String,
    pub tool: String,
    /// `None` when the capture reported no token counts at all.
    pub tokens: Option<Tokens>,
    /// `None` when the capture reported no cost.
    pub cost_usd_micros: Option<u64>,
}

/// Whether a change says anything about AI usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageState {
    /// The change header carries AI provenance.
    Recorded,
    /// The change header carries none (a person's change, or an untracked
    /// tool). This is "not recorded", not "free".
    NotRecorded,
    /// The change object could not be read on this node.
    Unavailable,
}

/// What the rollup needs to know about one change of the view.
#[derive(Debug, Clone)]
pub struct ChangeUsage {
    pub hash: String,
    /// When the change was recorded (its header timestamp).
    pub at: Option<DateTime<Utc>>,
    pub state: UsageState,
    pub records: Vec<UsageRecord>,
    /// Uids of the intents this change is evidence for.
    pub intents: BTreeSet<String>,
}

/// How to name an intent in the rollup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IntentLabel {
    pub key: String,
    pub title: String,
}

/// An inclusive range of UTC days; an open end is unbounded.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Window {
    pub from: Option<NaiveDate>,
    pub to: Option<NaiveDate>,
}

impl Window {
    fn is_unbounded(self) -> bool {
        self.from.is_none() && self.to.is_none()
    }

    /// Whether a change recorded at `at` falls inside. A change with no
    /// timestamp belongs to no day, so it only counts when nothing is asked.
    fn holds(self, at: Option<DateTime<Utc>>) -> bool {
        match at {
            None => self.is_unbounded(),
            Some(at) => {
                let day = at.date_naive();
                self.from.is_none_or(|from| day >= from) && self.to.is_none_or(|to| day <= to)
            }
        }
    }
}

/// The rollup could not be computed without misstating usage.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UsageError {
    #[error("AI usage total exceeds u64; refusing to wrap or understate usage")]
    Overflow,
}

/// Summed usage of a set of distinct records.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Spend {
    /// Distinct usage records summed.
    pub records: u64,
    /// Recorded cost in millionths of a US dollar (exact).
    pub cost_usd_micros: u64,
    /// The same cost in US dollars, for display.
    pub cost_usd: f64,
    pub tokens: Tokens,
}

impl Spend {
    /// This spend and `other` together. For sets of records known to be
    /// disjoint (two projects, say); within one project use [`spend_of`],
    /// which counts a shared record once.
    pub fn plus(self, other: Spend) -> Result<Spend, UsageError> {
        let add = |a: u64, b: u64| a.checked_add(b).ok_or(UsageError::Overflow);
        let micros = add(self.cost_usd_micros, other.cost_usd_micros)?;
        Ok(Spend {
            records: add(self.records, other.records)?,
            cost_usd_micros: micros,
            cost_usd: micros as f64 / MICROS_PER_USD,
            tokens: Tokens {
                input: add(self.tokens.input, other.tokens.input)?,
                output: add(self.tokens.output, other.tokens.output)?,
                reasoning: add(self.tokens.reasoning, other.tokens.reasoning)?,
                cache_read: add(self.tokens.cache_read, other.tokens.cache_read)?,
                cache_write: add(self.tokens.cache_write, other.tokens.cache_write)?,
                total: add(self.tokens.total, other.tokens.total)?,
            },
        })
    }
}

#[derive(Debug, Clone, Copy, Default)]
struct Sum {
    records: u64,
    micros: u64,
    tokens: Tokens,
}

impl Sum {
    fn plus(self, record: &UsageRecord) -> Result<Self, UsageError> {
        let add = |a: u64, b: u64| a.checked_add(b).ok_or(UsageError::Overflow);
        let t = record.tokens.unwrap_or_default();
        Ok(Self {
            records: add(self.records, 1)?,
            micros: add(self.micros, record.cost_usd_micros.unwrap_or(0))?,
            tokens: Tokens {
                input: add(self.tokens.input, t.input)?,
                output: add(self.tokens.output, t.output)?,
                reasoning: add(self.tokens.reasoning, t.reasoning)?,
                cache_read: add(self.tokens.cache_read, t.cache_read)?,
                cache_write: add(self.tokens.cache_write, t.cache_write)?,
                total: add(self.tokens.total, t.total)?,
            },
        })
    }

    fn spend(self) -> Spend {
        Spend {
            records: self.records,
            cost_usd_micros: self.micros,
            cost_usd: self.micros as f64 / MICROS_PER_USD,
            tokens: self.tokens,
        }
    }
}

/// How complete the numbers are. Missing provenance is not zero usage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct Coverage {
    /// Changes of the view inside the window.
    pub changes: u64,
    /// Of those, changes whose header carries AI provenance.
    pub with_usage: u64,
    /// Of those, changes whose header carries none.
    pub without_usage: u64,
    /// Of those, changes whose object could not be read.
    pub unavailable: u64,
    /// Of those, changes with no timestamp (in no day of `by_day`).
    pub undated_changes: u64,
    /// Copies of a record already counted on an earlier change.
    pub duplicate_records: u64,
    /// Records left out because their copies disagree.
    pub conflicting_records: u64,
    /// Counted records that reported no cost.
    pub records_without_cost: u64,
    /// Counted records that reported no token counts.
    pub records_without_tokens: u64,
}

/// One UTC day that has at least one change.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DayUsage {
    /// `YYYY-MM-DD`, UTC.
    pub date: NaiveDate,
    pub changes: u64,
    /// Changes whose header carries AI provenance.
    pub ai_changes: u64,
    pub usage: Spend,
}

/// AI usage recorded on one UTC day.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DaySpend {
    #[cfg_attr(feature = "openapi", schema(value_type = String, format = Date))]
    pub date: NaiveDate,
    pub usage: Spend,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ModelUsage {
    pub vendor: String,
    pub model: String,
    pub usage: Spend,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ToolUsage {
    pub tool: String,
    pub usage: Spend,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct IntentUsage {
    pub uid: String,
    /// Display key, for example `ATOM-12`.
    pub key: String,
    pub title: String,
    pub usage: Spend,
}

/// AI usage of one view.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct UsageReport {
    pub view: String,
    /// First day counted (`YYYY-MM-DD`, UTC), when one was asked for.
    pub from: Option<NaiveDate>,
    /// Last day counted, when one was asked for.
    pub to: Option<NaiveDate>,
    pub total: Spend,
    pub coverage: Coverage,
    /// Oldest day first. Days with no change are left out.
    pub by_day: Vec<DayUsage>,
    /// Highest cost first.
    pub by_model: Vec<ModelUsage>,
    /// Highest cost first.
    pub by_tool: Vec<ToolUsage>,
    /// Highest cost first. A record whose changes serve two intents counts
    /// for both, so these rows can add up to more than `total`.
    pub by_intent: Vec<IntentUsage>,
    /// Usage on changes that are evidence for no intent.
    pub unattributed: Spend,
}

/// A record together with the changes that carry it.
struct Counted<'a> {
    record: &'a UsageRecord,
    /// Index (in day order) of the earliest carrier: where it is counted.
    owner: usize,
    carriers: Vec<usize>,
}

/// Distinct records of `ordered`, keyed by id, plus the ids left out because
/// their copies disagree.
fn distinct<'a>(
    ordered: &[&'a ChangeUsage],
) -> (
    BTreeMap<&'a str, Counted<'a>>,
    BTreeMap<&'a str, Vec<usize>>,
) {
    let mut counted: BTreeMap<&str, Counted> = BTreeMap::new();
    let mut conflicts: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (index, change) in ordered.iter().enumerate() {
        for record in &change.records {
            let id = record.id.as_str();
            if let Some(carriers) = conflicts.get_mut(id) {
                carriers.push(index);
                continue;
            }
            let agrees = counted.get(id).map(|seen| seen.record == record);
            match agrees {
                None => {
                    counted.insert(
                        id,
                        Counted {
                            record,
                            owner: index,
                            carriers: vec![index],
                        },
                    );
                }
                Some(true) => {
                    if let Some(seen) = counted.get_mut(id) {
                        seen.carriers.push(index);
                    }
                }
                Some(false) => {
                    let mut carriers = counted
                        .remove(id)
                        .map(|seen| seen.carriers)
                        .unwrap_or_default();
                    carriers.push(index);
                    conflicts.insert(id, carriers);
                }
            }
        }
    }
    (counted, conflicts)
}

fn by_cost<K: Ord + Clone>(groups: BTreeMap<K, Sum>) -> Vec<(K, Spend)> {
    let mut rows: Vec<(K, Spend)> = groups
        .into_iter()
        .map(|(key, sum)| (key, sum.spend()))
        .collect();
    rows.sort_by(|a, b| {
        b.1.cost_usd_micros
            .cmp(&a.1.cost_usd_micros)
            .then_with(|| a.0.cmp(&b.0))
    });
    rows
}

fn add_to<K: Ord>(
    groups: &mut BTreeMap<K, Sum>,
    key: K,
    record: &UsageRecord,
) -> Result<(), UsageError> {
    let next = groups.get(&key).copied().unwrap_or_default().plus(record)?;
    groups.insert(key, next);
    Ok(())
}

/// Summed usage of `changes`, each distinct record counted once and
/// disagreeing copies left out.
pub fn spend_of<'a>(
    changes: impl IntoIterator<Item = &'a ChangeUsage>,
) -> Result<Spend, UsageError> {
    let ordered: Vec<&ChangeUsage> = changes.into_iter().collect();
    let (counted, _conflicts) = distinct(&ordered);
    let mut sum = Sum::default();
    for seen in counted.values() {
        sum = sum.plus(seen.record)?;
    }
    Ok(sum.spend())
}

/// Roll up the AI usage of `changes` (every change of one view) inside
/// `window`.
pub fn usage_report(
    view: &str,
    changes: &[ChangeUsage],
    intents: &BTreeMap<String, IntentLabel>,
    window: Window,
) -> Result<UsageReport, UsageError> {
    // Earliest first; undated changes last; hash breaks ties so the choice of
    // the change a shared record is counted on never depends on input order.
    let mut ordered: Vec<&ChangeUsage> = changes.iter().collect();
    ordered.sort_by(|a, b| (a.at.is_none(), a.at, &a.hash).cmp(&(b.at.is_none(), b.at, &b.hash)));
    let inside: Vec<bool> = ordered.iter().map(|c| window.holds(c.at)).collect();
    let (counted, conflicts) = distinct(&ordered);

    let mut coverage = Coverage::default();
    let mut days: BTreeMap<NaiveDate, (u64, u64, Sum)> = BTreeMap::new();
    for (change, _) in ordered.iter().zip(&inside).filter(|(_, inside)| **inside) {
        coverage.changes += 1;
        match change.state {
            UsageState::Recorded => coverage.with_usage += 1,
            UsageState::NotRecorded => coverage.without_usage += 1,
            UsageState::Unavailable => coverage.unavailable += 1,
        }
        match change.at {
            None => coverage.undated_changes += 1,
            Some(at) => {
                let day = days.entry(at.date_naive()).or_default();
                day.0 += 1;
                day.1 += u64::from(change.state == UsageState::Recorded);
            }
        }
    }
    coverage.conflicting_records = conflicts
        .values()
        .filter(|carriers| carriers.iter().any(|index| inside[*index]))
        .count() as u64;

    let mut total = Sum::default();
    let mut unattributed = Sum::default();
    let mut models: BTreeMap<(String, String), Sum> = BTreeMap::new();
    let mut tools: BTreeMap<String, Sum> = BTreeMap::new();
    let mut by_intent: BTreeMap<String, Sum> = BTreeMap::new();
    for seen in counted.values() {
        coverage.duplicate_records += seen
            .carriers
            .iter()
            .filter(|index| **index != seen.owner && inside[**index])
            .count() as u64;
        if !inside[seen.owner] {
            continue;
        }
        let record = seen.record;
        total = total.plus(record)?;
        coverage.records_without_cost += u64::from(record.cost_usd_micros.is_none());
        coverage.records_without_tokens += u64::from(record.tokens.is_none());
        if let Some(at) = ordered[seen.owner].at {
            let day = days.entry(at.date_naive()).or_default();
            day.2 = day.2.plus(record)?;
        }
        add_to(
            &mut models,
            (record.vendor.clone(), record.model.clone()),
            record,
        )?;
        add_to(&mut tools, record.tool.clone(), record)?;
        let served: BTreeSet<&String> = seen
            .carriers
            .iter()
            .flat_map(|index| ordered[*index].intents.iter())
            .collect();
        if served.is_empty() {
            unattributed = unattributed.plus(record)?;
        }
        for uid in served {
            add_to(&mut by_intent, uid.clone(), record)?;
        }
    }

    Ok(UsageReport {
        view: view.to_string(),
        from: window.from,
        to: window.to,
        total: total.spend(),
        coverage,
        by_day: days
            .into_iter()
            .map(|(date, (changes, ai_changes, sum))| DayUsage {
                date,
                changes,
                ai_changes,
                usage: sum.spend(),
            })
            .collect(),
        by_model: by_cost(models)
            .into_iter()
            .map(|((vendor, model), usage)| ModelUsage {
                vendor,
                model,
                usage,
            })
            .collect(),
        by_tool: by_cost(tools)
            .into_iter()
            .map(|(tool, usage)| ToolUsage { tool, usage })
            .collect(),
        by_intent: by_cost(by_intent)
            .into_iter()
            .map(|(uid, usage)| {
                let label = intents.get(&uid);
                IntentUsage {
                    key: label.map(|l| l.key.clone()).unwrap_or_else(|| uid.clone()),
                    title: label.map(|l| l.title.clone()).unwrap_or_default(),
                    uid,
                    usage,
                }
            })
            .collect(),
        unattributed: unattributed.spend(),
    })
}

#[cfg(test)]
#[path = "usage_tests.rs"]
mod tests;
