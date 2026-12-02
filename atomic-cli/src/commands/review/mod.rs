//! Recorded evidence, focused source-intent reviews and explicit human approval.
pub(crate) mod incremental;
mod progress;
mod publish;
use libatomic::review::html;

use crate::{commands::Command, error::CliResult};
use clap::{Args, Subcommand};

/// Inspect recorded evidence or prepare/approve a single source-intent review.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct Review {
    #[command(flatten)]
    incremental: incremental::IncrementalArgs,
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Open one source-intent review, explicitly approve it, or inspect old artifacts.
    Publish(publish::PublishArgs),
}

impl Command for Review {
    fn run(&self) -> CliResult<()> {
        match &self.action {
            Some(Action::Publish(args)) => publish::run(args),
            None => incremental::run(&self.incremental),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        review: Review,
    }

    #[test]
    fn default_inspection_needs_no_agent_or_publication() {
        assert!(Cli::try_parse_from(["review"])
            .unwrap()
            .review
            .action
            .is_none());
        for args in [
            vec!["review", "--json"],
            vec!["review", "--view", "draft", "--html"],
            vec!["review", "--from", "draft", "--to", "dev", "--json"],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
    }

    #[test]
    fn new_reviews_require_one_explicit_source_not_a_view_or_legacy_evaluation() {
        for args in [
            vec!["review", "publish", "--source", "work", "--json"],
            vec![
                "review",
                "publish",
                "--source",
                "work",
                "--change",
                "HASH",
                "--findings",
                "findings.json",
                "--dry-run",
            ],
            vec!["review", "publish", "inspect"],
        ] {
            assert!(Cli::try_parse_from(args.clone()).is_ok(), "{args:?}");
        }
        for args in [
            vec!["review", "publish"],
            vec!["review", "publish", "--view", "draft"],
            vec!["review", "publish", "--from", "draft", "--to", "dev"],
            vec!["review", "publish", "--evaluation", "old.json"],
            vec!["review", "publish", "prepare"],
            vec!["review", "publish", "--change", "HASH"],
        ] {
            assert!(Cli::try_parse_from(args.clone()).is_err(), "{args:?}");
        }
    }

    #[test]
    fn human_approval_names_exact_review_and_has_no_implicit_consent() {
        assert!(Cli::try_parse_from([
            "review",
            "publish",
            "review-id",
            "--approve",
            "--identity",
            "lee",
            "--accept-finding",
            "F2=Mitigated"
        ])
        .is_ok());
        for args in [
            vec!["review", "publish", "--approve"],
            vec!["review", "publish", "review-id"],
            vec![
                "review",
                "publish",
                "review-id",
                "--approve",
                "--source",
                "work",
            ],
            vec!["review", "publish", "--source", "work", "--yes"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }

    #[test]
    fn bundled_guidance_uses_original_criteria_and_single_human_handoff() {
        let skill = include_str!("../../../skills/review/SKILL.md");
        let workflow = include_str!("../../../skills/review/references/review-intent.md");
        assert!(skill.contains("references/review-intent.md"));
        for required in [
            "atomic intent list --review --json",
            "--source <source-intent>",
            "atomic vault sync",
            "atomic intent validate <review-id>",
            "--accept-finding 'F<number>=<human rationale>'",
            "original acceptance criterion",
        ] {
            assert!(
                workflow.contains(required),
                "missing review contract: {required}"
            );
        }
        assert!(!workflow.contains("publish --from"));
        assert!(!workflow.contains("publish --view"));
    }
}
