//! CLI parsing and output over libatomic's single recorded-source review builder.

use crate::{
    commands::find_repository_root,
    error::{CliError, CliResult},
};
use atomic_repository::Repository;
use clap::Args;
use libatomic::review::{ReviewReport, ReviewRequest};
use std::{io::Read, path::Path};

#[derive(Args, Debug, Clone, Default)]
pub struct IncrementalArgs {
    /// Inspect exactly one ledger turn (SESSION:TURN), including pending work.
    #[arg(long, value_name="SESSION:TURN", conflicts_with_all=["intent","change","view"])]
    pub turn: Option<String>,
    /// Inspect changes with an actual recorded governing intent declaration.
    #[arg(long, value_name="ID", conflicts_with_all=["turn","change","view"])]
    pub intent: Option<String>,
    /// Inspect one recorded change (full hash or unambiguous Base32 prefix).
    #[arg(long, value_name="HASH", conflicts_with_all=["turn","intent","view"])]
    pub change: Option<String>,
    /// Audit every live recorded file in this view, including inherited files.
    #[arg(long, value_name="NAME", conflicts_with_all=["turn","intent","change","findings","risk_profile"])]
    pub view: Option<String>,
    /// Proposed source view; requires --to.
    #[arg(long, value_name="VIEW", requires="to", conflicts_with_all=["view","change","turn","intent","findings","risk_profile"])]
    pub from: Option<String>,
    /// Destination/base view; requires --from.
    #[arg(long, value_name="VIEW", requires="from", conflicts_with_all=["view","change","turn","intent","findings","risk_profile"])]
    pub to: Option<String>,
    #[arg(long, conflicts_with = "html")]
    pub json: bool,
    /// Open an offline file/region review viewer in the default browser.
    #[arg(long, conflicts_with = "details")]
    pub html: bool,
    /// Do not open a browser; emit HTML to stdout or --output.
    #[arg(long, requires = "html")]
    pub no_open: bool,
    #[arg(short, long, requires = "html", value_name = "FILE")]
    pub output: Option<std::path::PathBuf>,
    /// Add exact-scope reviewer findings, criterion judgments and risk assessment.
    #[arg(long, value_name = "FILE")]
    pub findings: Option<std::path::PathBuf>,
    /// Override versioned change-review risk thresholds with a JSON profile.
    #[arg(long, value_name = "FILE")]
    pub risk_profile: Option<std::path::PathBuf>,
    /// Include the inspection worklist, intent text and diffs below the graph.
    #[arg(long)]
    pub details: bool,
}

pub(super) fn input(path: Option<&Path>, limit: usize) -> CliResult<Option<Vec<u8>>> {
    path.map(|path| {
        let mut bytes = Vec::new();
        std::fs::File::open(path)?
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > limit {
            return Err(CliError::InvalidArgument {
                message: format!("{} exceeds {} bytes", path.display(), limit),
            });
        }
        Ok(bytes)
    })
    .transpose()
}

pub(super) fn request(args: &IncrementalArgs) -> CliResult<ReviewRequest> {
    let session_id = if args.view.is_none() && args.from.is_none() && args.to.is_none() {
        match std::env::var("ATOMIC_SESSION_ID") {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => {
                return Err(CliError::InvalidArgument {
                    message: "ATOMIC_SESSION_ID is not valid Unicode".into(),
                })
            }
        }
    } else {
        None
    };
    Ok(ReviewRequest {
        turn: args.turn.clone(),
        intent: args.intent.clone(),
        change: args.change.clone(),
        view: args.view.clone(),
        from: args.from.clone(),
        to: args.to.clone(),
        session_id,
        findings: input(args.findings.as_deref(), 1024 * 1024)?,
        risk_profile: input(args.risk_profile.as_deref(), 64 * 1024)?,
    })
}

pub fn resolve(repo: &Repository, args: &IncrementalArgs) -> CliResult<ReviewReport> {
    libatomic::review::incremental::resolve(repo, &request(args)?).map_err(Into::into)
}

pub fn run(args: &IncrementalArgs) -> CliResult<()> {
    let root = find_repository_root()?;
    let thinking = super::progress::Thinking::start(args.json || args.html);
    let report = crate::commands::rpc::review(&request(args)?)?;
    drop(thinking);
    if args.html {
        let repo =
            crate::commands::open_readonly_repository(&root).map_err(CliError::Repository)?;
        let html = super::html::render(&repo, &report)?;
        if !args.no_open {
            crate::output::html::write_and_open_html(&html, args.output.as_deref(), |url| {
                open::that(url)
            })?;
        } else if let Some(path) = &args.output {
            std::fs::write(path, html)?;
        } else {
            print!("{html}");
        }
    } else if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| CliError::Internal(e.into()))?
        );
    } else {
        print!(
            "{}",
            libatomic::review::incremental::render(&report, args.details)?
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: IncrementalArgs,
    }

    #[test]
    fn clap_selectors_are_exclusive_but_json_is_orthogonal() {
        let cli = Cli::try_parse_from([
            "review",
            "--change",
            "ABCD",
            "--findings",
            "observations.json",
            "--details",
            "--json",
        ])
        .unwrap();
        assert!(cli.args.details && cli.args.json && cli.args.findings.is_some());
        for args in [
            vec!["review", "--turn", "s:0", "--intent", "1"],
            vec!["review", "--intent", "1", "--change", "ABCD"],
            vec!["review", "--turn", "s:0", "--change", "ABCD"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
        assert!(
            Cli::try_parse_from(["review", "--change", "ABCD", "--json"])
                .unwrap()
                .args
                .json
        );
    }

    #[test]
    fn html_flags_follow_existing_export_conventions_without_leaking_to_json() {
        let cli = Cli::try_parse_from([
            "review",
            "--change",
            "ABCD",
            "--html",
            "--no-open",
            "--output",
            "review.html",
        ])
        .unwrap();
        assert!(cli.args.html && cli.args.no_open);
        assert_eq!(
            cli.args.output.unwrap(),
            std::path::PathBuf::from("review.html")
        );
        for args in [
            vec!["review", "--html", "--json"],
            vec!["review", "--html", "--details"],
            vec!["review", "--no-open"],
            vec!["review", "--output", "review.html"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }
}
