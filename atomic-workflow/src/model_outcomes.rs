//! Outcomes and reviews of a [`WorkflowModel`].

use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};

use super::super::facts::{IntentFacts, Link};
use super::super::history::since;
use super::super::intents::{Contributor, IntentReview, Progress};
use super::super::outcomes::{Outcome, OutcomeReport, Unlinked};
use super::super::usage::{
    usage_report, ChangeUsage, DaySpend, Spend, UsageError, UsageReport, Window,
};
use super::{
    count, WorkflowModel, AWAITS_REVIEW, CRITERION_MET, INTENT_DONE, REVIEWED, REVIEW_KIND,
};

impl WorkflowModel {
    /// The view's business outcomes, by spend, and the work that names none.
    pub fn outcomes(&self, window: Window) -> Result<OutcomeReport, UsageError> {
        let owners = self.owners();
        let counted_on = self.counted_on(&owners);
        let mut outcomes = self
            .goals
            .iter()
            .map(|(id, goal)| {
                let id = id.as_str();
                let goal = goal.clone();
                let counted: Vec<&IntentFacts> = self
                    .intents
                    .values()
                    .filter(|intent| self.outcome_of(intent) == Some(id))
                    .collect();
                let spent: Vec<&String> = owners
                    .iter()
                    .filter(|(_, owner)| self.spend_outcome_of(owner) == Some(id))
                    .map(|(hash, _)| *hash)
                    .collect();
                let report = self.part_usage(&spent, &counted_on, window)?;
                let all_time = self.part_usage(&spent, &counted_on, Window::default())?;
                Ok(Outcome {
                    id: id.to_string(),
                    title: goal.title.unwrap_or_else(|| id.to_string()),
                    description: goal.description,
                    owner: goal.owner,
                    status: goal.status,
                    started_at: goal.started_at,
                    accepted: !goal.conditions.is_empty()
                        && goal.conditions.iter().all(|condition| condition.met),
                    conditions: goal.conditions,
                    intents: counted.iter().map(|intent| intent.uid.clone()).collect(),
                    related_intents: self
                        .intents
                        .values()
                        .filter(|intent| self.outcomes_named(intent).skip(1).any(|goal| goal == id))
                        .map(|intent| intent.uid.clone())
                        .collect(),
                    intents_by_status: by_status(&counted),
                    unreviewed_intents: counted
                        .iter()
                        .filter(|intent| AWAITS_REVIEW.contains(&intent.status.as_str()))
                        .filter(|intent| review_state(&self.reviews_of(intent)) != REVIEWED)
                        .count() as u64,
                    by_day: days_with_usage(&report),
                    by_day_all_time: days_with_usage(&all_time),
                    by_model: report.by_model,
                    budget_usd_micros: goal.budget_usd_micros,
                    due: goal.due,
                    usage: report.total,
                    usage_all_time: all_time.total,
                })
            })
            .collect::<Result<Vec<Outcome>, UsageError>>()?;
        outcomes.sort_by(|a, b| {
            b.usage
                .cost_usd_micros
                .cmp(&a.usage.cost_usd_micros)
                .then_with(|| a.id.cmp(&b.id))
        });

        let unlinked: Vec<&IntentFacts> = self
            .intents
            .values()
            // A review is about other work; it is not work without an outcome.
            .filter(|intent| self.outcome_of(intent).is_none() && intent.kind != REVIEW_KIND)
            .collect();
        // Its spend does count somewhere: with the work it reviews, here
        // when that work names no outcome.
        let unlinked_spent: Vec<&String> = owners
            .iter()
            .filter(|(_, owner)| self.spend_outcome_of(owner).is_none())
            .map(|(hash, _)| *hash)
            .collect();
        Ok(OutcomeReport {
            view: self.view.clone(),
            outcomes,
            unlinked: Unlinked {
                intents: unlinked.iter().map(|intent| intent.uid.clone()).collect(),
                intents_by_status: by_status(&unlinked),
                usage: self.part_usage(&unlinked_spent, &counted_on, window)?.total,
                usage_all_time: self
                    .part_usage(&unlinked_spent, &counted_on, Window::default())?
                    .total,
            },
        })
    }

    /// The intent each linked change counts with when spend is split into
    /// parts of one total. A change can be evidence for several intents; it
    /// was made for one: the intent a session planned it against, before one
    /// that declares it, before one whose file it merely edits (the first by
    /// uid among equals).
    fn owners(&self) -> BTreeMap<&String, &IntentFacts> {
        let mut owners: BTreeMap<&String, (Link, &IntentFacts)> = BTreeMap::new();
        // Intents are visited in uid order, so an equal claim does not replace.
        for intent in self.intents.values() {
            for (hash, links) in &intent.links {
                let Some(strongest) = links.iter().next().copied() else {
                    continue;
                };
                match owners.get(hash) {
                    Some((held, _)) if *held <= strongest => {}
                    _ => {
                        owners.insert(hash, (strongest, intent));
                    }
                }
            }
        }
        owners
            .into_iter()
            .map(|(hash, (_, intent))| (hash, intent))
            .collect()
    }

    /// Where each usage record counts when spend is split into parts: the
    /// earliest change carrying it that was made for an intent (one turn can
    /// leave its record on several changes), dated by the earliest change
    /// carrying it at all — the day every other figure counts it on. A
    /// record whose copies disagree counts nowhere, as in every other figure.
    fn counted_on<'a>(
        &'a self,
        owners: &BTreeMap<&'a String, &'a IntentFacts>,
    ) -> BTreeMap<&'a str, Counted<'a>> {
        // Earliest first, undated last, hash to break ties: the order the
        // usage report picks a shared record's change in.
        let mut ordered: Vec<&ChangeUsage> = self.changes.values().map(|c| &c.usage).collect();
        ordered
            .sort_by(|a, b| (a.at.is_none(), a.at, &a.hash).cmp(&(b.at.is_none(), b.at, &b.hash)));

        let mut first: BTreeMap<&str, &ChangeUsage> = BTreeMap::new();
        let mut disagree: BTreeSet<&str> = BTreeSet::new();
        let mut counted: BTreeMap<&str, Counted<'a>> = BTreeMap::new();
        for change in ordered {
            for record in &change.records {
                let id = record.id.as_str();
                let earliest = *first.entry(id).or_insert(change);
                if earliest.records.iter().find(|seen| seen.id == id) != Some(record) {
                    disagree.insert(id);
                }
                if owners.contains_key(&change.hash) {
                    counted.entry(id).or_insert(Counted {
                        change: &change.hash,
                        at: earliest.at,
                    });
                }
            }
        }
        counted.retain(|id, _| !disagree.contains(id));
        counted
    }

    /// The usage report inside `window` of one part of the total: the
    /// records that count on `hashes`, each on the day it is counted
    /// everywhere else.
    fn part_usage(
        &self,
        hashes: &[&String],
        counted_on: &BTreeMap<&str, Counted<'_>>,
        window: Window,
    ) -> Result<UsageReport, UsageError> {
        let scope: Vec<ChangeUsage> = hashes
            .iter()
            .filter_map(|hash| self.changes.get(*hash))
            .flat_map(|facts| {
                let usage = &facts.usage;
                usage.records.iter().filter_map(move |record| {
                    let counted = counted_on.get(record.id.as_str())?;
                    (counted.change == &usage.hash).then(|| ChangeUsage {
                        at: counted.at,
                        records: vec![record.clone()],
                        ..usage.clone()
                    })
                })
            })
            .collect();
        usage_report(&self.view, &scope, &BTreeMap::new(), window)
    }

    /// The outcome an intent's spend counts under. Work counts under the
    /// first outcome it names. A review names none of its own: what it cost
    /// is part of what the work it reviews cost, so it counts where that
    /// work counts — the first reviewed intent, by uid, that counts under an
    /// outcome, following a review of a review to the work at the end.
    fn spend_outcome_of<'a>(&'a self, intent: &'a IntentFacts) -> Option<&'a str> {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        let mut reviews = vec![intent];
        while let Some(review) = reviews.pop() {
            if let Some(own) = self.outcome_of(review) {
                return Some(own);
            }
            if review.kind != REVIEW_KIND || !seen.insert(review.uid.as_str()) {
                continue;
            }
            // Popped last-in first-out: push in reverse so the lowest uid is next.
            reviews.extend(
                self.intents
                    .values()
                    .filter(|work| work.reviewed_by.contains(&review.uid))
                    .rev(),
            );
        }
        None
    }

    /// AI usage inside `window` of the changes linked to any of `intents`,
    /// on any view, each record once.
    pub(super) fn spend_of_intents(
        &self,
        intents: &[&IntentFacts],
        window: Window,
    ) -> Result<Spend, UsageError> {
        Ok(self.usage_of_intents(intents, window)?.total)
    }

    /// The usage report inside `window` of the changes linked to any of
    /// `intents`, on any view, each record once: its total and its days.
    fn usage_of_intents(
        &self,
        intents: &[&IntentFacts],
        window: Window,
    ) -> Result<UsageReport, UsageError> {
        let hashes: Vec<&String> = intents
            .iter()
            .flat_map(|intent| intent.links.keys())
            .collect::<BTreeSet<&String>>()
            .into_iter()
            .collect();
        self.usage_of_changes(&hashes, window)
    }

    /// The usage report inside `window` of `hashes`, each record once.
    fn usage_of_changes(
        &self,
        hashes: &[&String],
        window: Window,
    ) -> Result<UsageReport, UsageError> {
        let scope: Vec<ChangeUsage> = hashes
            .iter()
            .filter_map(|hash| self.changes.get(*hash))
            .map(|facts| facts.usage.clone())
            .collect();
        usage_report(&self.view, &scope, &BTreeMap::new(), window)
    }

    /// Who recorded the changes linked to `intent`, most changes first. An
    /// author whose changes carry AI usage is listed with the tool used.
    pub(super) fn contributors_of(&self, intent: &IntentFacts) -> Vec<Contributor> {
        let mut counts: BTreeMap<(String, Option<String>), u64> = BTreeMap::new();
        for change in intent
            .links
            .keys()
            .filter_map(|hash| self.changes.get(hash))
        {
            let agent = change
                .usage
                .records
                .first()
                .map(|record| record.tool.clone());
            for author in &change.authors {
                *counts.entry((author.clone(), agent.clone())).or_insert(0) += 1;
            }
        }
        let mut contributors: Vec<Contributor> = counts
            .into_iter()
            .map(|((name, agent), changes)| Contributor {
                name,
                agent,
                changes,
            })
            .collect();
        contributors.sort_by(|a, b| {
            b.changes
                .cmp(&a.changes)
                .then_with(|| (&a.name, &a.agent).cmp(&(&b.name, &b.agent)))
        });
        contributors
    }

    /// The review intents that review `intent`, by display key.
    pub(super) fn reviews_of(&self, intent: &IntentFacts) -> Vec<IntentReview> {
        let mut reviews: Vec<IntentReview> = intent
            .reviewed_by
            .iter()
            .filter_map(|uid| self.intents.get(uid))
            .map(|review| IntentReview {
                uid: review.uid.clone(),
                key: review.key.clone(),
                title: review.title.clone(),
                status: review.status.clone(),
                reviewer: review.created_by.clone(),
                signed_by: review.signed_by.clone(),
                independent: match (&review.signed_by, &intent.signed_by) {
                    (Some(reviewer), Some(author)) => Some(reviewer != author),
                    _ => None,
                },
                criteria: Progress {
                    total: review.criteria.len() as u64,
                    done: count(&review.criteria, |c| {
                        c.status.as_deref() == Some(CRITERION_MET)
                    }),
                },
                status_since: since(&review.history, &review.status),
            })
            .collect();
        reviews.sort_by(|a, b| a.key.cmp(&b.key).then_with(|| a.uid.cmp(&b.uid)));
        reviews
    }
}

/// Where a usage record counts when spend is split into parts.
struct Counted<'a> {
    /// The change whose intent decides the part.
    change: &'a String,
    /// When the earliest change carrying the record was recorded.
    at: Option<DateTime<Utc>>,
}

/// Whether an intent has a finished review, one under way, or none.
pub(super) fn review_state(reviews: &[IntentReview]) -> &'static str {
    if reviews.iter().any(|review| review.status == INTENT_DONE) {
        REVIEWED
    } else if reviews.is_empty() {
        "none"
    } else {
        "in_review"
    }
}

fn by_status(intents: &[&IntentFacts]) -> BTreeMap<String, u64> {
    let mut counts = BTreeMap::new();
    for intent in intents {
        *counts.entry(intent.status.clone()).or_insert(0) += 1;
    }
    counts
}

/// The days of a report on which usage was recorded, in date order.
fn days_with_usage(report: &UsageReport) -> Vec<DaySpend> {
    report
        .by_day
        .iter()
        .filter(|day| day.usage.records > 0)
        .map(|day| DaySpend {
            date: day.date,
            usage: day.usage,
        })
        .collect()
}
