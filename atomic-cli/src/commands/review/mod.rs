//! Local recorded-source inspection and accountable native review publication.
//!
//! The CLI owns parsing and output; libatomic's review service owns the AST builder.

pub(crate) mod incremental;
mod progress;
mod publish;
use libatomic::review::html;

use crate::commands::Command;
use crate::error::CliResult;
use clap::{Args, Subcommand};

/// Review the current recorded intent/change, or publish a frozen review scope.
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
    /// Open a directive review intent, or explicitly approve one with a local identity.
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
    fn default_is_incremental_and_needs_no_agent() {
        assert!(Cli::try_parse_from(["review"])
            .unwrap()
            .review
            .action
            .is_none());
    }

    #[test]
    fn publication_uses_native_source_to_target_scope_without_a_runner() {
        let cli = Cli::try_parse_from([
            "review",
            "publish",
            "--from",
            "draft",
            "--to",
            "dev",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(cli.review.action, Some(Action::Publish(_))));
        assert!(Cli::try_parse_from(["review", "publish", "--views", "a,b"]).is_err());
        assert!(Cli::try_parse_from(["review", "publish", "--runner", "opencode"]).is_err());
        assert!(Cli::try_parse_from(["review", "publish", "--session", "session"]).is_err());
        assert!(Cli::try_parse_from(["review", "publish", "--resume", "job"]).is_err());
    }

    #[test]
    fn inspection_selectors_cannot_leak_into_publication() {
        assert!(Cli::try_parse_from(["review", "--intent", "work", "publish"]).is_err());
    }

    #[test]
    fn approval_always_names_a_review_and_acceptances_are_explicit() {
        assert!(Cli::try_parse_from(["review", "publish", "--approve"]).is_err());
        assert!(Cli::try_parse_from(["review", "publish", "review-id"]).is_err());
        assert!(Cli::try_parse_from([
            "review",
            "publish",
            "review-id",
            "--approve",
            "--identity",
            "lee",
            "--accept-finding",
            "F2=Accepted with mitigation"
        ])
        .is_ok());
        assert!(Cli::try_parse_from([
            "review",
            "publish",
            "review-id",
            "--approve",
            "--view",
            "draft"
        ])
        .is_err());
        assert!(Cli::try_parse_from([
            "review",
            "publish",
            "--view",
            "draft",
            "--accept-finding",
            "F2=reason"
        ])
        .is_err());
        assert!(Cli::try_parse_from(["review", "publish", "--change", "HASH"]).is_ok());
    }

    #[test]
    fn review_preparation_skill_uses_existing_html_and_explicit_human_handoff() {
        let skill = include_str!("../../../skills/review/SKILL.md");
        let workflow = include_str!("../../../skills/review/references/review-intent.md");
        assert!(skill.contains("references/review-intent.md"));
        for required in [
            "atomic intent list --review --json",
            "review.path",
            "review.report_hash",
            "atomic vault sync",
            "atomic intent show <review-id>",
            "atomic intent validate <review-id>",
            "Leave unmet/open for the human",
            "The review stays `in_progress`",
            "--accept-finding 'F<number>=<human rationale>'",
            "atomic review --from <source> --to <target> --html",
        ] {
            assert!(
                workflow.contains(required),
                "missing review preparation contract: {required}"
            );
        }
        for args in [
            vec![
                "review", "publish", "--from", "draft", "--to", "dev", "--json",
            ],
            vec!["review", "publish", "--view", "draft", "--json"],
            vec![
                "review",
                "publish",
                "--change",
                "HASH",
                "--findings",
                "observations.json",
                "--json",
            ],
            vec!["review", "--from", "draft", "--to", "dev", "--html"],
            vec![
                "review",
                "--from",
                "draft",
                "--to",
                "dev",
                "--html",
                "--no-open",
                "--output",
                "review.html",
            ],
            vec!["review", "--view", "draft", "--html"],
            vec![
                "review",
                "--change",
                "HASH",
                "--findings",
                "observations.json",
                "--html",
            ],
        ] {
            assert!(
                Cli::try_parse_from(args.clone()).is_ok(),
                "invalid documented command: {args:?}"
            );
        }
    }

    #[test]
    fn bundled_skill_is_a_thin_wrapper_for_the_implemented_routes() {
        let skill = include_str!("../../../skills/review/SKILL.md");
        assert!(skill.contains("atomic review --json"));
        assert!(skill.contains("atomic review publish --from draft --to dev"));
        assert!(!skill.contains("identity agent create"));
        assert!(!skill.contains("smolvm machine"));
        assert!(skill.contains("changes[].analysis"));
        let contract = include_str!("../../../skills/review/references/review-contract.md");
        assert!(contract.contains("introduced_by_change"));
        assert!(contract.contains("Local semantic audit pass"));
        for flag in [
            "--review-model",
            "--review-runner",
            "--review-timeout-seconds",
        ] {
            assert_eq!(
                Cli::try_parse_from(["review", flag, "unused"])
                    .err()
                    .unwrap()
                    .kind(),
                clap::error::ErrorKind::UnknownArgument
            );
        }
        assert_eq!(
            Cli::try_parse_from(["review", "--preflight-only"])
                .err()
                .unwrap()
                .kind(),
            clap::error::ErrorKind::UnknownArgument
        );
        for args in [
            vec!["review", "--json"],
            vec!["review", "publish", "--from", "draft", "--to", "dev"],
            vec![
                "review",
                "publish",
                "--from",
                "draft",
                "--to",
                "dev",
                "--dry-run",
                "--json",
            ],
        ] {
            assert!(Cli::try_parse_from(args).is_ok());
        }
    }
}
