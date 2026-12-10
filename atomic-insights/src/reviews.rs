//! Publication reviews a view retains, read as the documents state them.
//!
//! A recorded review (`atomic triage publication-review`) is a tracked vault
//! file, `.vault/publication-reviews/<artifact>/review.md`, whose body is a
//! JSON document pinning the exact changes it covers: the changes the
//! reviewer was asked to review (its roots) and, as context, everything those
//! depend on. The server reads which changes were reviewed and nothing more:
//! it holds neither the signers' keys nor the project's trust policy, so it
//! does not re-validate a review.
//!
//! These files are kept out of the vault the graph is built from. The
//! library's graph rebuild refuses the whole view when one entry under the
//! prefix does not parse or names another project, and the read-model's
//! project identity is never the client's. Here a review that cannot be read
//! is reported and skipped instead.
//!
//! The same holds for the approvals a review workflow retains
//! (`atomic review publish --approve`):
//! `.vault/review-workflows/approvals/<hash>/approval.md` is a signed
//! document naming the client's project, which the library verifies against
//! the repository it is read in. They are kept out too. Nothing is read from
//! them yet: where an intent stands with review comes from its review
//! intents, as before.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;

use super::read_model::VaultFiles;
use super::vault_file::split_front_matter;

/// Where recorded reviews live inside a vault.
pub const REVIEW_PREFIX: &str = "publication-reviews/";
/// Where a review workflow's signed approvals live inside a vault.
pub const APPROVAL_PREFIX: &str = "review-workflows/approvals/";

#[derive(Debug, Deserialize)]
struct ReviewDocument {
    subject: ReviewSubject,
}

#[derive(Debug, Deserialize)]
struct ReviewSubject {
    /// Full hashes of the changes the review was prepared for. The document
    /// also pins their dependencies (`changes`); those were not reviewed.
    roots: Vec<String>,
}

/// What a view's review documents say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReviewClaims {
    /// Hashes of the changes at least one readable review was prepared for.
    pub changes: BTreeSet<String>,
    /// Review files that could not be read: vault path → why.
    pub unreadable: BTreeMap<String, String>,
    /// Signed review-workflow approvals kept out of the graph's vault, by
    /// vault path.
    pub approvals: Vec<String>,
}

/// Split a view's vault files into the files the graph is built from and
/// what its review documents claim. Signed approvals are held out of both.
pub fn split_reviews(files: VaultFiles) -> (VaultFiles, ReviewClaims) {
    let (approvals, files): (VaultFiles, VaultFiles) = files
        .into_iter()
        .partition(|(path, _)| path.starts_with(APPROVAL_PREFIX));
    let (reviews, rest): (VaultFiles, VaultFiles) = files
        .into_iter()
        .partition(|(path, _)| path.starts_with(REVIEW_PREFIX));

    if !approvals.is_empty() {
        tracing::debug!(
            approvals = approvals.len(),
            "keeping signed review approvals out of the graph: they name the client's project"
        );
    }
    let mut claims = ReviewClaims {
        approvals: approvals.into_keys().collect(),
        ..ReviewClaims::default()
    };
    for (path, content) in reviews {
        let (_, body) = split_front_matter(&content);
        match serde_json::from_str::<ReviewDocument>(body) {
            Ok(document) => claims.changes.extend(document.subject.roots),
            Err(error) => {
                claims.unreadable.insert(path, error.to_string());
            }
        }
    }
    (rest, claims)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A review as `atomic triage publication-review` stores it: system front
    /// matter, then the signed JSON document (fields the server does not
    /// read are left in on purpose).
    fn stored_review(hashes: &[&str]) -> String {
        let pins: Vec<serde_json::Value> = hashes
            .iter()
            .map(|hash| {
                serde_json::json!({
                    "hash": hash, "governing_intents": [], "provenance": [], "session": null
                })
            })
            .collect();
        let document = serde_json::json!({
            "schema": "atomic.publication-review.v2",
            "reviewed_at": "2026-11-19T10:00:00Z",
            "attributedTo": "did:atomic:REVIEWER",
            "subject": {
                "project": "urn:atomic:project:SOMEONE-ELSES-ID",
                "roots": [hashes[0]],
                "changes": pins,
                "review": { "id": "urn:atomic:intent:R1" },
                "work": [{ "id": "urn:atomic:intent:W1" }],
            },
            "proof": { "type": "DataIntegrityProof" },
        });
        format!(
            "---\nentry_type: attestation\ncontent_hash: ABC\n---\n{}\n",
            serde_json::to_string_pretty(&document).unwrap()
        )
    }

    fn files(entries: &[(&str, String)]) -> VaultFiles {
        entries
            .iter()
            .map(|(path, content)| (path.to_string(), content.clone()))
            .collect()
    }

    /// A review pins the changes it was asked to review (its roots) and,
    /// for context, everything they depend on. Only the roots were reviewed.
    #[test]
    fn a_review_names_the_changes_it_reviewed_and_is_kept_out_of_the_vault() {
        let (rest, claims) = split_reviews(files(&[
            (
                "intents/U1/intent.md",
                "---\nstatus: done\n---\nbody\n".to_string(),
            ),
            (
                "publication-reviews/aa/review.md",
                stored_review(&["ROOT", "DEP"]),
            ),
        ]));

        assert_eq!(rest.keys().collect::<Vec<_>>(), ["intents/U1/intent.md"]);
        assert_eq!(
            claims
                .changes
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["ROOT"]
        );
        assert!(claims.unreadable.is_empty());
    }

    /// A signed approval of a review workflow names the client's project.
    /// The read-model's project identity is its own, so the library's graph
    /// rebuild would refuse the whole view over one such file.
    #[test]
    fn a_signed_approval_is_kept_out_of_the_vault() {
        let approval = "review-workflows/approvals/AA/approval.md";
        let (rest, claims) = split_reviews(files(&[
            (
                "intents/U1/intent.md",
                "---\nstatus: done\n---\nbody\n".to_string(),
            ),
            (
                approval,
                "---\nentry_type: attestation\n---\n{\"project\":\"urn:atomic:project:THE-CLIENTS-ID\"}\n"
                    .to_string(),
            ),
            (
                "review-workflows/history/BB/attested.md",
                "---\nentry_type: attestation\n---\n{}\n".to_string(),
            ),
        ]));

        assert_eq!(
            rest.keys().collect::<Vec<_>>(),
            [
                "intents/U1/intent.md",
                "review-workflows/history/BB/attested.md"
            ]
        );
        assert_eq!(claims.approvals, [approval]);
        assert!(claims.changes.is_empty());
        assert!(claims.unreadable.is_empty());
    }

    #[test]
    fn a_file_that_is_not_a_review_is_reported_and_the_rest_still_counts() {
        let (rest, claims) = split_reviews(files(&[
            ("publication-reviews/aa/review.md", stored_review(&["ROOT"])),
            (
                "publication-reviews/bb/review.md",
                "not a review\n".to_string(),
            ),
            (
                "publication-reviews/cc/review.md",
                "---\n---\n{\"subject\":{}}\n".to_string(),
            ),
        ]));

        assert!(rest.is_empty());
        assert_eq!(claims.changes.len(), 1);
        assert_eq!(
            claims.unreadable.keys().collect::<Vec<_>>(),
            [
                "publication-reviews/bb/review.md",
                "publication-reviews/cc/review.md"
            ]
        );
    }
}
