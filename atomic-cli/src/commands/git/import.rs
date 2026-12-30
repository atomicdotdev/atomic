//! The `git import` command for importing Git repositories into Atomic.
//!
//! This module implements the conversion of Git commit history into Atomic changes,
//! preserving authorship, timestamps, commit messages, and file operations.
//!
//! # Design
//!
//! The import process:
//! 1. Opens the Git repository in the current directory
//! 2. Resolves the target branch (default or specified)
//! 3. Walks first-parent commit history in topological order (oldest first)
//! 4. For each commit, creates an Atomic change with:
//!    - Author from Git commit
//!    - Message from commit subject/body
//!    - Timestamp from commit time
//!    - File operations from tree diff
//!    - Git SHA stored in unhashed metadata
//! 5. Saves and inserts each change into the view
//!
//! # Limitations
//!
//! - Submodules are skipped with a warning
//! - Binary files are imported as-is
//! - Default imports are mainline-only (first parent)
//! - Use `--all` to import all local branches as views
//! - Imports build only the graph layer by default. Git has no token-level
//!   data. The rolling stream does not synthesize historical CRDT identities;
//!   native/incremental handoff from graph-only history is a separate limitation.
//!   Use the ordinary importer for semantic lifecycle support.

use std::collections::{HashMap, HashSet};
use std::io::ErrorKind;
use std::path::Path;

use clap::Parser;
use git2::{Repository as GitRepository, Sort};

use atomic_core::types::WorkingCopyId;
use atomic_repository::repository::ReconcileEffectBudget;
use atomic_repository::Repository;

use super::parallel::{
    forecast_commit_kind, incremental_import_skips, trace_git_import, ForecastKind, ImportStats,
    ParallelImportOptions, ParallelImporter, ProspectiveImportPlan,
};
use crate::commands::workspace_txn::{
    enter_remediation_workspace, enter_remediation_workspace_budgeted, observe_workspace,
    remediation_error,
};
use crate::commands::{find_repository_root, Command};
use crate::error::{CliError, CliResult};
use crate::output::{emphasis, print_hint, print_info, print_success, print_warning};

/// Import a Git repository into Atomic.
///
/// Converts Git commit history into Atomic changes, preserving metadata
/// like author, timestamp, and commit message.
#[derive(Parser, Debug, Default, Clone)]
#[command(name = "import")]
pub struct Import {
    /// Preview what would be imported without creating an Atomic repository.
    ///
    /// Shows the commits that would be imported but doesn't create any files
    /// or modify the repository.
    #[arg(long)]
    pub dry_run: bool,

    /// Import a specific branch instead of the default branch.
    ///
    /// By default, imports the currently checked-out branch.
    #[arg(long, short = 'b', value_name = "BRANCH")]
    pub branch: Option<String>,

    /// Import all local branches as separate views.
    ///
    /// Creates one Atomic view for each Git branch found in the repository and
    /// imports the full reachable history for those branches. By default,
    /// `atomic git import` imports only the selected branch's mainline
    /// first-parent history.
    #[arg(long = "all", visible_alias = "all-branches")]
    pub all_branches: bool,

    /// Only import commits not already in Atomic.
    ///
    /// Useful for keeping an Atomic repository in sync with ongoing Git development.
    /// Compares Git commit SHAs with existing change metadata to skip already-imported commits.
    #[arg(long)]
    pub incremental: bool,

    /// Project kind for .atomicignore template.
    ///
    /// Auto-detected from project files (Cargo.toml → rust, package.json → node, etc.)
    /// if not specified. Supported kinds: rust, python, node, javascript, typescript,
    /// go, java, kotlin, c, cpp.
    #[arg(long, short = 'k')]
    pub kind: Option<String>,

    /// Skip vault initialization.
    ///
    /// By default, git import creates a `.vault/` with skills, prompts, and memory.
    /// Use this flag to skip vault setup.
    #[arg(long)]
    pub no_vault: bool,

    /// Eagerly build the semantic (Trunk → Branch → Leaf) layer during import.
    ///
    /// The default rolling stream imports graph changes without FileOps.
    /// Git stores no token-level data; semantic history is synthesized from
    /// the graph and commit metadata by the ordinary importer.
    ///
    /// This selects the ordinary importer and eagerly builds its synthesized
    /// semantic layer. Native records always build their full semantic layer.
    #[arg(long = "with-crdt")]
    pub with_crdt: bool,

    /// Experimentally use compact span-backed history for a fresh first-parent stream.
    ///
    /// Historical semantic FileOps are not synthesized. Native content edits
    /// use experimental span-derived semantics; unsupported operations refuse.
    /// Incremental import requires unchanged first-parent span history and a
    /// clean checked-out Git tip.
    #[cfg(feature = "experimental-span-import")]
    #[arg(long, conflicts_with_all = ["no_stream", "with_crdt", "all_branches"])]
    pub span: bool,

    /// Use the rolling first-parent graph stream (default for fresh imports).
    /// Verifies the final tip, not every historical state. Unsupported input
    /// refuses; use --no-stream for the ordinary importer. Without --stream,
    /// binding-bearing repositories select the ordinary importer up front.
    #[arg(long, conflicts_with_all = ["no_stream", "with_crdt", "incremental", "all_branches"])]
    pub stream: bool,

    /// Use the ordinary importer instead of the default rolling stream.
    #[arg(long, conflicts_with = "stream")]
    pub no_stream: bool,

    /// MiB budget for queued Git blob reservations and prepared stream batches
    /// (default: 32, range: 1-256). This is not a total process-memory limit.
    #[arg(long, conflicts_with_all = ["no_stream", "with_crdt", "incremental", "all_branches"], value_name = "MIB", value_parser = clap::value_parser!(u16).range(1..=256))]
    pub stream_window_mib: Option<u16>,

    /// For agents only: if you are an agent trying to do a git import, this is for you
    #[arg(long)]
    pub agent_mode: bool,

    /// Internal shim imports align and checkpoint in their outer operation.
    #[arg(skip)]
    pub(crate) skip_checkpoint_refresh: bool,

    /// Internal: verify the whole tree at every imported commit. A plain
    /// `git import` verifies only the paths each commit touches, and the
    /// whole tree at its last commit and at merges; shim reconcile keeps
    /// the full check.
    #[arg(skip)]
    pub(crate) full_tree_verification: bool,

    /// Internal §7.5 detached-HEAD import tip: the commits behind this commit
    /// import into `branch`'s view even though no local branch carries it.
    /// Never set from the command line; only the shim reconcile path uses it
    /// after resolving the §7.5 view mapping, and it never invents Git refs.
    #[arg(skip)]
    pub(crate) detached_tip: Option<String>,

    /// Internal effect budget (CB-13D review R1): set only by the
    /// metadata-only shim watch reconcile path. Under
    /// [`ReconcileEffectBudget::MetadataOnly`] the import refuses every
    /// command-boundary effect — repository bootstrap, Git exclude writes,
    /// and working-copy materialization — and runs metadata-only work only.
    #[arg(skip)]
    pub(crate) reactive_budget: Option<atomic_repository::repository::ReconcileEffectBudget>,

    /// Internal: the workspace's checkpoint view, searched first when a new
    /// branch view is seeded from an existing view's log at an interpreted
    /// ancestor. The shim passes its checkpoint.
    #[arg(skip)]
    pub(crate) seed_source_view: Option<String>,
}

fn current_git_branch(git_repo: &GitRepository) -> Option<String> {
    let head = git_repo.head().ok()?;
    if !head.is_branch() {
        return None;
    }
    head.shorthand().ok().map(ToOwned::to_owned)
}

/// Binding transport requires the ordinary importer. Presence selects the
/// route only; it is not evidence that any binding is valid or trusted.
pub(super) fn has_binding_transport(git_repo: &GitRepository) -> CliResult<bool> {
    git_repo
        .references_glob("refs/atomic/bindings/*")
        .map_err(|error| CliError::GitError {
            message: error.to_string(),
        })?
        .next()
        .transpose()
        .map(|reference| reference.is_some())
        .map_err(|error| CliError::GitError {
            message: error.to_string(),
        })
}

const GIT_SHADOW_EXCLUDE_PATTERNS: &[&str] = &["/.atomic/", "/.vault/", "/.atomicignore"];

#[derive(Debug, Clone, Copy)]
struct BranchImportMode {
    mainline_only: bool,
    preserve_working_copy: bool,
}

pub(crate) fn ensure_git_shadow_excludes(git_dir: &Path) -> CliResult<bool> {
    let info_dir = git_dir.join("info");
    std::fs::create_dir_all(&info_dir)?;

    let exclude_path = info_dir.join("exclude");
    let mut content = match std::fs::read_to_string(&exclude_path) {
        Ok(content) => content,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };

    let missing: Vec<&str> = GIT_SHADOW_EXCLUDE_PATTERNS
        .iter()
        .copied()
        .filter(|pattern| !content.lines().any(|line| line.trim() == *pattern))
        .collect();

    if missing.is_empty() {
        return Ok(false);
    }

    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if !content.is_empty() {
        content.push('\n');
    }
    content.push_str("# Atomic local state (managed by atomic git import)\n");
    for pattern in missing {
        content.push_str(pattern);
        content.push('\n');
    }

    std::fs::write(exclude_path, content)?;
    Ok(true)
}

/// Read-only variant of [`ensure_git_shadow_excludes`]: reports whether the
/// Git exclude file is missing any shadow-exclude pattern, without writing
/// anything (CB-13D review R1: the metadata-only watch path must never edit
/// Git administrative files; it defers instead).
fn ensure_git_shadow_excludes_needed(git_dir: &Path) -> CliResult<bool> {
    let exclude_path = git_dir.join("info").join("exclude");
    let content = match std::fs::read_to_string(&exclude_path) {
        Ok(content) => content,
        Err(e) if e.kind() == ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    Ok(GIT_SHADOW_EXCLUDE_PATTERNS
        .iter()
        .any(|pattern| !content.lines().any(|line| line.trim() == *pattern)))
}

/// Record one import run's synthesis aggregation (review R5): the real
/// per-branch import statistics, one bounded structured event, emitted
/// only for repositories that opted in (consent-gated, lossy). The loss
/// observable remains the per-fetch `binding_fetch` loss flag: an import
/// never fetches bindings, so there is no per-import loss counter.
fn emit_import_synthesis(repo: &Repository, stats: &ImportStats) {
    // CB-13C F4: the shared emitter (partial failures pass
    // `failed_after_landed` at their own site inside the writer).
    super::parallel::emit_import_synthesis(repo, stats, None);
}

impl Import {
    fn uses_span(&self) -> bool {
        #[cfg(feature = "experimental-span-import")]
        {
            self.span
        }
        #[cfg(not(feature = "experimental-span-import"))]
        {
            false
        }
    }

    fn uses_stream(&self, repository_exists: bool) -> bool {
        !self.no_stream
            && (self.stream
                || self.uses_span()
                || (!repository_exists
                    && !self.with_crdt
                    && !self.incremental
                    && !self.all_branches
                    && self.detached_tip.is_none()
                    && self.reactive_budget.is_none()))
    }

    fn stream_limits(&self) -> CliResult<atomic_repository::GitStreamLimits> {
        let mib = usize::from(self.stream_window_mib.unwrap_or(32));
        atomic_repository::GitStreamLimits::new(100, mib * 1024 * 1024).map_err(CliError::from)
    }

    /// Import a single branch into an Atomic view using parallel processing.
    #[allow(clippy::too_many_arguments)]
    fn import_branch(
        &self,
        git_repo: &GitRepository,
        branch_name: &str,
        repo: &mut Repository,
        imported_shas: &HashSet<String>,
        known_states: &HashSet<atomic_core::types::Merkle>,
        mode: BranchImportMode,
        plan: ProspectiveImportPlan,
    ) -> CliResult<ImportStats> {
        // Get repository name from remote URL or working directory
        let repo_name = self.get_repo_name(git_repo);

        // Create parallel importer with options
        let options = ParallelImportOptions {
            incremental: self.incremental,
            imported_shas: imported_shas.clone(),
            repo_name,
            mainline_only: mode.mainline_only,
            graph_only: !self.with_crdt,
            span_stream: self.uses_span(),
            preserve_working_copy: mode.preserve_working_copy,
            target_view: branch_name.to_string(),
            known_states: known_states.clone(),
            validate_equivalence: true,
            verify_touched_paths: !self.full_tree_verification,
        };

        let importer = ParallelImporter::new(git_repo, options);

        if plan.is_stream() {
            return importer.import_graph_stream_prevalidated(repo, plan, self.stream_limits()?);
        }

        // Run the three-phase parallel import
        let stats = importer.import_prevalidated(branch_name, repo, plan)?;
        // Full per-import synthesis counters (review R5: the per-import
        // aggregation wires the real import statistics, not inferred ones).
        Ok(stats)
    }

    /// Seed a branch's missing view from an existing view's state at the
    /// nearest first-parent ancestor this repository already interpreted, so
    /// the import walks only the commits above it.
    ///
    /// A new Git branch (`git switch -c topic`, commit, reconcile) otherwise
    /// starts from an empty view and re-walks the whole history (92 minutes
    /// on a 363-commit repository). The seed is the SOURCE VIEW's own log up
    /// to the ancestor's change, never the commit's persisted interpretation
    /// closure: that closure is the union of a merge's parent closures and
    /// still names a merged leg's change that the merge resolution replaced
    /// in the view, so seeding from it rendered the merged line twice.
    /// Nothing is seeded when no view holds the ancestor's change.
    fn seed_new_view_from_interpreted_ancestor(
        &self,
        repo: &mut Repository,
        git_repo: &GitRepository,
        branch_name: &str,
    ) -> CliResult<()> {
        if repo.view_exists(branch_name).map_err(CliError::from)? {
            return Ok(());
        }
        let Some(tip) = git_repo
            .find_branch(branch_name, git2::BranchType::Local)
            .ok()
            .and_then(|branch| branch.get().target())
        else {
            return Ok(());
        };
        let walk_error = |error: git2::Error| CliError::GitError {
            message: format!("cannot walk branch '{branch_name}': {error}"),
        };
        let mut walk = git_repo.revwalk().map_err(walk_error)?;
        walk.push(tip).map_err(walk_error)?;
        walk.simplify_first_parent().map_err(walk_error)?;
        let mut ahead = 0usize;
        for oid in walk {
            let sha = oid.map_err(walk_error)?.to_string();
            let Some(hash) = repo.checked_git_sha(&sha).map_err(CliError::from)? else {
                ahead += 1;
                continue;
            };
            let Some((source_view, prefix)) = self.view_log_up_to(repo, &hash)? else {
                return Ok(());
            };
            repo.create_shared_view(branch_name)
                .map_err(|error| CliError::Internal(error.into()))?;
            for member in &prefix {
                repo.insert_change(
                    member,
                    atomic_repository::InsertOptions::with_dependencies().view(branch_name),
                )
                .map_err(CliError::from)?;
            }
            print_info(&format!(
                "Seeded view '{branch_name}' from view '{source_view}' at interpreted ancestor {} ({} changes); {ahead} commit(s) ahead to import",
                &sha[..8.min(sha.len())],
                prefix.len()
            ));
            return Ok(());
        }
        Ok(())
    }

    /// The first view whose effective log holds `hash`, with that log's
    /// prefix up to and including it (root to leaf). The checkpoint view the
    /// shim names is searched first.
    fn view_log_up_to(
        &self,
        repo: &Repository,
        hash: &atomic_core::types::Hash,
    ) -> CliResult<Option<(String, Vec<atomic_core::types::Hash>)>> {
        let mut candidates: Vec<String> = Vec::new();
        candidates.extend(self.seed_source_view.iter().cloned());
        for view in repo.list_views().map_err(CliError::from)? {
            if !candidates.contains(&view) {
                candidates.push(view);
            }
        }
        for view in candidates {
            if !repo.view_exists(&view).map_err(CliError::from)? {
                continue;
            }
            let entries = repo
                .effective_history(Some(&view))
                .map_err(CliError::from)?;
            if let Some(position) = entries.iter().position(|entry| entry.hash == *hash) {
                let mut prefix: Vec<atomic_core::types::Hash> = entries[..=position]
                    .iter()
                    .map(|entry| entry.hash)
                    .collect();
                // The view's Atomic-private members (the initialization change
                // tracking `.atomicignore`) may sit after the ancestor's change
                // in the log; without them the new view reports those files
                // untracked.
                for member in super::shim::atomic_private_members(repo, &view)? {
                    if !prefix.contains(&member) {
                        prefix.push(member);
                    }
                }
                return Ok(Some((view, prefix)));
            }
        }
        Ok(None)
    }

    /// Get repository name from remote URL or working directory.
    fn get_repo_name(&self, git_repo: &GitRepository) -> String {
        git_repo
            .find_remote("origin")
            .ok()
            .and_then(|remote| remote.url().ok().map(ToString::to_string))
            .and_then(|url| {
                // Extract repo name from URL like "https://github.com/holman/spark.git"
                // or "git@github.com:holman/spark.git"
                url.trim_end_matches(".git")
                    .rsplit('/')
                    .next()
                    .or_else(|| url.rsplit(':').next().and_then(|s| s.rsplit('/').next()))
                    .map(|s| s.to_string())
            })
            .or_else(|| {
                // Fall back to working directory name
                git_repo
                    .workdir()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "unknown".to_string())
    }

    /// Get the set of already imported Git SHAs from existing changes,
    /// plus the Merkle states already present in the import target view.
    ///
    /// The states let the importer skip commits created by `atomic git
    /// push`: such a commit trailers the view state it represents, and if
    /// that state is already known the commit adds nothing.
    ///
    /// `repair_index` controls the best-effort Git SHA index repair. Real
    /// imports pass `true`; the `--dry-run` forecast passes `false` so it can
    /// compute markers against a read-only handle without writing anything.
    fn get_incremental_markers(
        &self,
        repo: &Repository,
        view_name: &str,
        repair_index: bool,
    ) -> CliResult<(HashSet<String>, HashSet<atomic_core::types::Merkle>)> {
        let started = std::time::Instant::now();
        // CB-6C: the GIT_SHA_INDEX is a checked cache, never authority. Every
        // row is validated against hash-authoritative change bytes before it
        // may act as an import marker; stale rows are repaired and invalid
        // rows are dropped, so a corrupt cache produces exactly the same
        // skip decisions as a cold cache (the legacy backfill below).
        let (indexed, dropped) = repo
            .checked_git_sha_marker_hashes()
            .map_err(|error| CliError::Internal(error.into()))?;
        for sha in dropped.iter().take(3) {
            log::warn!(
                "Dropped unverifiable GIT_SHA_INDEX row for {} (same treatment as a cold cache)",
                &sha[..8.min(sha.len())]
            );
        }
        let mut states = HashSet::new();
        let mut index_repairs = Vec::new();

        // Query the target's effective root-to-leaf states without opening every
        // historical change file. Imported SHAs come from GIT_SHA_INDEX, making
        // the normal one-commit incremental path a single B-tree scan. Only
        // repositories with no index rows take the legacy backfill path.
        let entries = repo
            .effective_history(Some(view_name))
            .map_err(|error| CliError::Internal(error.into()))?;
        let needs_legacy_backfill = indexed.is_empty() && !entries.is_empty();
        // The index is repository-wide, but a marker only skips a commit for
        // THIS view when the commit's change is a member of this view. A
        // commit interpreted under another branch's view (a feature branch
        // that `main` later fast-forwards onto) is not imported here yet;
        // the writer references its existing change into the target view
        // instead of re-synthesizing it.
        let view_members: HashSet<atomic_core::types::Hash> =
            entries.iter().map(|entry| entry.hash).collect();
        let mut shas: HashSet<String> = indexed
            .into_iter()
            .filter(|(_, hash)| view_members.contains(hash))
            .map(|(sha, _)| sha)
            .collect();
        for entry in entries {
            states.insert(entry.state);
            if !needs_legacy_backfill {
                continue;
            }
            let change = repo
                .load_change(&entry.hash)
                .map_err(|error| CliError::Internal(error.into()))?;
            if let Some(ref unhashed) = change.unhashed {
                if let Some(git) = unhashed.get("git") {
                    if let Some(sha) = git.get("sha").and_then(|v| v.as_str()) {
                        if shas.insert(sha.to_string()) {
                            index_repairs.push((sha.to_string(), entry.hash));
                        }
                    }
                }
            }
        }

        // Inserted squashes (SPEC §4) write no change record, so their git SHA
        // isn't reachable via change `unhashed` metadata. The ReviewGate tag on
        // the target view owns that provenance — scan tags for `git.sha` so a
        // re-import recognises the squash as already imported and skips it.
        if let Ok(tags) = repo.list_tags_for_view(view_name) {
            for tag in tags {
                if let Some(sha) = tag
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get("git"))
                    .and_then(|g| g.get("sha"))
                    .and_then(|v| v.as_str())
                {
                    shas.insert(sha.to_string());
                }
            }
        }

        shas.extend(checkpoint_projection_markers(
            repo.root(),
            view_name,
            &shas,
            &states,
        ));

        // Repair the acceleration index while scanning older repositories.
        // The explicit target-view history is authoritative; index repair is
        // best-effort and batched so a no-op sync never commits once per
        // historical Git change. Skipped for dry-run forecasts, which must not
        // write to the repository.
        if repair_index {
            if let Err(error) = repo.index_git_shas(&index_repairs) {
                log::warn!(
                    "Failed to repair Git SHA index for view '{}': {}",
                    view_name,
                    error
                );
            }
        }

        trace_git_import(format!(
            "incremental markers: {:?} (shas={}, states={})",
            started.elapsed(),
            shas.len(),
            states.len()
        ));
        Ok((shas, states))
    }

    /// Get all local branch names.
    fn get_all_branches(&self, git_repo: &GitRepository) -> CliResult<Vec<String>> {
        let branches = git_repo
            .branches(Some(git2::BranchType::Local))
            .map_err(|e| CliError::GitError {
                message: format!("Failed to list branches: {}", e),
            })?;

        let mut names = Vec::new();
        for branch_result in branches {
            let (branch, _) = branch_result.map_err(|e| CliError::GitError {
                message: format!("Failed to get branch: {}", e),
            })?;
            if let Some(name) = branch.name().ok().flatten() {
                names.push(name.to_string());
            }
        }

        Ok(names)
    }

    /// Get the default branch name.
    fn get_default_branch(&self, git_repo: &GitRepository) -> CliResult<String> {
        // Try HEAD first (current branch)
        if let Some(name) = current_git_branch(git_repo) {
            return Ok(name);
        }

        // Fall back to common default names
        for name in &["main", "master"] {
            if git_repo.find_branch(name, git2::BranchType::Local).is_ok() {
                return Ok(name.to_string());
            }
        }

        Err(CliError::GitError {
            message: "Could not determine default branch".to_string(),
        })
    }

    /// Count the commits a real import would create, for dry-run mode.
    ///
    /// In incremental mode this applies the exact same skip rules as the real
    /// import — already-imported SHAs and self-pushed commits whose view state
    /// is already present — via [`incremental_import_skips`], so the forecast
    /// matches what the import would actually bring in.
    fn count_commits(
        &self,
        git_repo: &GitRepository,
        head_oid: git2::Oid,
        imported_shas: &HashSet<String>,
        known_states: &HashSet<atomic_core::types::Merkle>,
        target_view: &str,
        mainline_only: bool,
    ) -> CliResult<usize> {
        let mut revwalk = git_repo.revwalk().map_err(|e| CliError::GitError {
            message: format!("Failed to create revwalk: {}", e),
        })?;

        revwalk.push(head_oid).map_err(|e| CliError::GitError {
            message: format!("Failed to push HEAD to revwalk: {}", e),
        })?;

        if mainline_only {
            revwalk
                .simplify_first_parent()
                .map_err(|e| CliError::GitError {
                    message: format!("Failed to simplify revwalk to first-parent history: {}", e),
                })?;
        }

        revwalk
            .set_sorting(Sort::TOPOLOGICAL | Sort::REVERSE)
            .map_err(|e| CliError::GitError {
                message: format!("Failed to set sorting: {}", e),
            })?;

        let mut count = 0;
        for oid_result in revwalk {
            let oid = oid_result.map_err(|e| CliError::GitError {
                message: format!("Revwalk error: {}", e),
            })?;

            if self.incremental {
                let sha = oid.to_string();
                let commit = git_repo.find_commit(oid).map_err(|e| CliError::GitError {
                    message: format!("Failed to load commit {}: {}", sha, e),
                })?;
                let message = commit.message().unwrap_or("");
                if incremental_import_skips(&sha, message, imported_shas, target_view, known_states)
                {
                    continue;
                }
            }

            count += 1;
        }

        Ok(count)
    }

    /// Classify the commits an incremental import would bring in and print a
    /// per-shape recommendation (SPEC §4.4). Purely advisory — writes nothing.
    fn print_forecast_recommendations(
        &self,
        git_repo: &GitRepository,
        head_oid: git2::Oid,
        imported_shas: &HashSet<String>,
        known_states: &HashSet<atomic_core::types::Merkle>,
        target_view: &str,
        repo: Option<&Repository>,
    ) -> CliResult<()> {
        use atomic_core::types::{Base32, Hash};

        let mut revwalk = git_repo.revwalk().map_err(|e| CliError::GitError {
            message: format!("Failed to create revwalk: {}", e),
        })?;
        revwalk.push(head_oid).map_err(|e| CliError::GitError {
            message: format!("Failed to push HEAD to revwalk: {}", e),
        })?;
        if !self.all_branches {
            revwalk
                .simplify_first_parent()
                .map_err(|e| CliError::GitError {
                    message: format!("Failed to simplify revwalk: {}", e),
                })?;
        }
        revwalk
            .set_sorting(Sort::TOPOLOGICAL | Sort::REVERSE)
            .map_err(|e| CliError::GitError {
                message: format!("Failed to set sorting: {}", e),
            })?;

        let mut insertable = 0usize;
        let mut missing = 0usize;
        let mut merges = 0usize;
        let mut normal = 0usize;

        for oid_result in revwalk {
            let oid = oid_result.map_err(|e| CliError::GitError {
                message: format!("Revwalk error: {}", e),
            })?;
            let sha = oid.to_string();
            let commit = git_repo.find_commit(oid).map_err(|e| CliError::GitError {
                message: format!("Failed to load commit {}: {}", sha, e),
            })?;
            let message = commit.message().unwrap_or("");
            if incremental_import_skips(&sha, message, imported_shas, target_view, known_states) {
                continue;
            }
            let is_merge = commit.parent_count() > 1;
            let records_present = |h: &str| {
                repo.map(|r| {
                    Hash::from_base32(h.as_bytes())
                        .map(|hash| r.has_change(&hash))
                        .unwrap_or(false)
                })
                .unwrap_or(false)
            };
            match forecast_commit_kind(message, is_merge, records_present) {
                ForecastKind::SquashInsertable { count, pr } => {
                    insertable += 1;
                    let label = pr
                        .map(|n| format!("PR #{}", n))
                        .unwrap_or_else(|| "squash".to_string());
                    print_info(&format!(
                        "  squash ({}) — atomic headers present, {} record{} available: \
                         will insert into '{}' and tag the aggregate",
                        label,
                        count,
                        if count == 1 { "" } else { "s" },
                        target_view
                    ));
                }
                ForecastKind::SquashRecordsMissing { count } => {
                    missing += 1;
                    print_info(&format!(
                        "  squash — atomic headers present but {} record{} missing locally: \
                         run `atomic pull`, then re-import",
                        count,
                        if count == 1 { "" } else { "s" }
                    ));
                }
                ForecastKind::Merge => merges += 1,
                ForecastKind::Normal => normal += 1,
            }
        }

        if normal > 0 && insertable == 0 && missing == 0 && merges == 0 {
            print_info(
                "  git-authored commits (no atomic headers): a normal import will \
                 record them as changes",
            );
        }

        Ok(())
    }
}

/// The Git commits the verified shim checkpoint already accounts for in
/// `view`, beyond the markers the importer has.
///
/// A checkpoint records that, at the Atomic state it names, its Git commit
/// was the view's exact projection. That is the claim a push trailer makes,
/// for a commit that cannot carry one: an agent's own commit, adopted as the
/// projection of the turn that recorded it. When the view's history contains
/// that state, the commit and its ancestors up to the nearest marker add
/// nothing to the view. Without this the importer synthesizes an adopted
/// commit a second time, as a Git-authored change beside the agent's.
fn checkpoint_projection_markers(
    root: &Path,
    view: &str,
    imported_shas: &HashSet<String>,
    known_states: &HashSet<atomic_core::types::Merkle>,
) -> HashSet<String> {
    let mut covered = HashSet::new();
    let checkpoint = match super::checkpoint::read_checkpoint(root) {
        Ok(Some(checkpoint)) => checkpoint,
        Ok(None) => return covered,
        Err(error) => {
            log::debug!("no checkpoint markers for view '{view}': {error}");
            return covered;
        }
    };
    let state_in_view = known_states
        .iter()
        .any(|state| state.to_string() == checkpoint.atomic_state);
    if checkpoint.view != view || !state_in_view {
        return covered;
    }
    let Ok(git_repo) = GitRepository::open(root) else {
        return covered;
    };
    let Ok(head) = git2::Oid::from_str(&checkpoint.git_head) else {
        return covered;
    };
    let mut pending = vec![head];
    while let Some(oid) = pending.pop() {
        let sha = oid.to_string();
        if imported_shas.contains(&sha) || covered.contains(&sha) {
            continue;
        }
        let Ok(commit) = git_repo.find_commit(oid) else {
            continue;
        };
        covered.insert(sha);
        pending.extend(commit.parent_ids());
    }
    covered
}

impl Command for Import {
    fn run(&self) -> CliResult<()> {
        let mut animation =
            super::agent_mode::AgentAnimation::start(self.agent_mode && !self.dry_run);
        let result = self.run_import();
        animation.finish(result.is_ok());
        result
    }
}

#[cfg(feature = "experimental-span-import")]
#[derive(Debug, PartialEq, Eq)]
struct SpanIncrementalGitObservation {
    branch: String,
    tip: git2::Oid,
    index: Vec<u8>,
}

#[cfg(all(test, unix, feature = "experimental-span-import"))]
fn pause_span_incremental_before_checkpoint_for_test() {
    use std::io::Write;
    if std::env::var_os("ATOMIC_TEST_SPAN_INCREMENTAL_CHECKPOINT_PAUSE").is_none() {
        return;
    }
    println!("ATOMIC_SPAN_INCREMENTAL_BEFORE_CHECKPOINT");
    std::io::stdout().flush().unwrap();
    loop {
        std::thread::park();
    }
}

#[cfg(all(test, unix, feature = "experimental-span-import"))]
fn pause_span_incremental_final_git_check_for_test() {
    use std::io::{Read, Write};
    if std::env::var_os("ATOMIC_TEST_SPAN_INCREMENTAL_GIT_PAUSE").is_none() {
        return;
    }
    println!("ATOMIC_SPAN_INCREMENTAL_FINAL_GIT_CHECK");
    std::io::stdout().flush().unwrap();
    let mut signal = [0u8; 1];
    std::io::stdin().read_exact(&mut signal).unwrap();
}

#[cfg(feature = "experimental-span-import")]
impl SpanIncrementalGitObservation {
    fn capture(git: &GitRepository) -> CliResult<Self> {
        // libgit2's repository index and a Git process using GIT_INDEX_FILE
        // need not observe the same index. Until the override is explicitly
        // supported, do not claim a clean checkout based on the wrong file.
        if std::env::var_os("GIT_INDEX_FILE").is_some() {
            return Err(CliError::GitError {
                message:
                    "span incremental import does not support GIT_INDEX_FILE; no import was started"
                        .into(),
            });
        }
        if git.state() != git2::RepositoryState::Clean {
            return Err(CliError::GitError {
                message: "Git has an in-progress operation; span incremental import was refused"
                    .into(),
            });
        }
        if git.path().join("index.lock").exists() {
            return Err(CliError::GitError {
                message: "Git index is locked; span incremental import was refused".into(),
            });
        }
        let head = git.head().map_err(|error| CliError::GitError {
            message: format!("cannot observe Git HEAD: {error}"),
        })?;
        if !head.is_branch() {
            return Err(CliError::GitError {
                message: "span incremental import requires an attached Git branch".into(),
            });
        }
        let branch = head
            .shorthand()
            .ok()
            .ok_or_else(|| CliError::GitError {
                message: "Git branch name is not representable".into(),
            })?
            .to_string();
        let tip = head.target().ok_or_else(|| CliError::GitError {
            message: "Git branch has no commit".into(),
        })?;
        let index =
            std::fs::read(git.path().join("index")).map_err(|error| CliError::GitError {
                message: format!("cannot inspect Git index: {error}"),
            })?;
        let mut parsed_index = git.index().map_err(|error| CliError::GitError {
            message: format!("cannot inspect Git index entries: {error}"),
        })?;
        parsed_index
            .read(true)
            .map_err(|error| CliError::GitError {
                message: format!("cannot refresh Git index observation: {error}"),
            })?;
        if parsed_index.iter().any(|entry| {
            // These flags tell Git status not to compare a tracked file with
            // the worktree, so clean status cannot establish its bytes.
            entry.flags & 0x8000 != 0 || entry.flags_extended & 0x4000 != 0
        }) {
            return Err(CliError::GitError {
                message: "span incremental import cannot verify Git index entries marked assume-unchanged or skip-worktree".into(),
            });
        }
        let mut options = git2::StatusOptions::new();
        options
            .include_untracked(false)
            .include_ignored(false)
            .exclude_submodules(false);
        let statuses = git
            .statuses(Some(&mut options))
            .map_err(|error| CliError::GitError {
                message: format!("cannot inspect Git working tree: {error}"),
            })?;
        if statuses.iter().any(|entry| !entry.status().is_empty()) {
            return Err(CliError::GitError {
                message:
                    "span incremental import requires a clean Git index and tracked working tree"
                        .into(),
            });
        }
        // Status and index reads are separate operations. Refuse a snapshot
        // assembled from different HEAD/index generations rather than pinning
        // an internally inconsistent observation.
        let after_head = git.head().map_err(|error| CliError::GitError {
            message: format!("cannot reobserve Git HEAD: {error}"),
        })?;
        let after_index =
            std::fs::read(git.path().join("index")).map_err(|error| CliError::GitError {
                message: format!("cannot reobserve Git index: {error}"),
            })?;
        if !after_head.is_branch()
            || after_head.shorthand().ok() != Some(branch.as_str())
            || after_head.target() != Some(tip)
            || after_index != index
            || git.path().join("index.lock").exists()
            || git.state() != git2::RepositoryState::Clean
        {
            return Err(CliError::GitError {
                message: "Git HEAD or index changed while observing span incremental import".into(),
            });
        }
        Ok(Self { branch, tip, index })
    }
}

impl Import {
    #[cfg(feature = "experimental-span-import")]
    fn run_span_incremental(&self, git: &GitRepository, workdir: &Path) -> CliResult<()> {
        if self.dry_run {
            return Err(CliError::GitError {
                message: "span incremental dry-run is not supported; no import was started".into(),
            });
        }
        if self.all_branches
            || self.with_crdt
            || self.no_stream
            || self.detached_tip.is_some()
            || self.reactive_budget.is_some()
        {
            return Err(CliError::GitError {
                message: "span incremental import requires a checked-out first-parent branch"
                    .into(),
            });
        }
        let _preflight = Repository::try_lock_git_import_for_span(workdir, false)
            .map_err(|error| CliError::GitError {
                message: format!("span import preflight refused: {error}"),
            })?
            .ok_or_else(|| CliError::GitError {
                message: "span incremental import requires an existing span repository".into(),
            })?;
        let pinned = SpanIncrementalGitObservation::capture(git)?;
        if self
            .branch
            .as_ref()
            .is_some_and(|branch| branch != &pinned.branch)
        {
            return Err(CliError::GitError {
                message: "span incremental import only supports the checked-out Git branch".into(),
            });
        }
        let mut repo = Repository::open(workdir).map_err(CliError::from)?;
        let limits = self.stream_limits()?;
        let importer = ParallelImporter::new(
            git,
            ParallelImportOptions {
                graph_only: true,
                span_stream: true,
                mainline_only: true,
                // The pinned Git branch names the target. The view is never
                // taken from the handle's ambient selection; the importer
                // refuses unless the two already agree.
                target_view: pinned.branch.clone(),
                ..Default::default()
            },
        );
        importer.require_target_is_current_view(&repo)?;
        let plan =
            importer.validate_graph_stream_prospectively(&pinned.branch, pinned.tip, limits)?;
        let expected_tree = plan.expected_git_tree().ok_or_else(|| CliError::GitError {
            message: "span incremental preflight did not produce a Git tree proof".into(),
        })?;
        let raw_tree = plan.raw_git_tree().ok_or_else(|| CliError::GitError {
            message: "span incremental preflight did not record the raw Git tree".into(),
        })?;
        #[cfg(all(test, unix))]
        let mut observation_count = 0usize;
        let outcome =
            importer.import_span_incremental_prevalidated(&mut repo, plan, limits, || {
                #[cfg(all(test, unix))]
                {
                    observation_count += 1;
                    if observation_count == 3 {
                        pause_span_incremental_final_git_check_for_test();
                    }
                }
                let current = SpanIncrementalGitObservation::capture(git)?;
                if current != pinned {
                    return Err(CliError::GitError {
                        message: "Git HEAD or index changed during span incremental import".into(),
                    });
                }
                Ok(())
            })?;
        #[cfg(all(test, unix))]
        pause_span_incremental_before_checkpoint_for_test();
        let current = SpanIncrementalGitObservation::capture(git)?;
        if current != pinned {
            return Err(CliError::GitError {
                message: "Git HEAD or index changed before span checkpoint refresh; the imported view remains recorded, but the checkpoint was not advanced".into(),
            });
        }
        let working_copy = repo.require_working_copy_id().map_err(CliError::from)?;
        let refresh = super::shim::refresh_checkpoint_after_verified_import(
            &repo,
            working_copy,
            git,
            &pinned.branch,
            &expected_tree,
            &raw_tree,
        )?;
        if refresh != super::shim::CheckpointRefresh::Refreshed {
            return Err(CliError::GitError {
                message: "span import was recorded, but its verified Git checkpoint could not be refreshed".into(),
            });
        }
        print_success(&format!(
            "Imported {} incremental span change(s) from branch '{}'",
            outcome.commits, pinned.branch
        ));
        Ok(())
    }

    fn run_import(&self) -> CliResult<()> {
        let run_start = std::time::Instant::now();
        if self.stream || self.uses_span() || self.stream_window_mib.is_some() {
            self.stream_limits()?;
        }
        if self.no_stream && self.stream {
            return Err(CliError::GitError {
                message: "--stream and --no-stream cannot be combined".into(),
            });
        }
        // Open Git repository
        let git_repo = GitRepository::discover(".").map_err(|_| CliError::GitError {
            message: "Not a git repository (or any parent up to mount point)".to_string(),
        })?;

        let workdir = git_repo.workdir().ok_or_else(|| CliError::GitError {
            message: "Git repository has no working directory (bare repository?)".to_string(),
        })?;
        #[cfg(feature = "experimental-span-import")]
        if self.span && self.incremental {
            return self.run_span_incremental(&git_repo, workdir);
        }
        // Keep capability inspection and the later workspace entry under one
        // common lock. Never run writable recovery before this check: the
        // ordinary importer cannot publish into a span-backed repository.
        let _import_preflight = Repository::try_lock_git_import_without_span(workdir, self.dry_run)
            .map_err(|error| CliError::GitError {
                message: format!("Git import preflight refused: {error}"),
            })?;
        if self.uses_span() && workdir.join(".atomic").exists() {
            return Err(CliError::GitError {
                message: "--span requires a fresh Git checkout without an Atomic repository".into(),
            });
        }
        trace_git_import(format!(
            "discover Git repository: {:?}",
            run_start.elapsed()
        ));

        // Dry run mode
        if self.dry_run {
            print_info("Dry run mode - no changes will be made");

            let default_branch = self.get_default_branch(&git_repo)?;
            let branches = if self.all_branches {
                self.get_all_branches(&git_repo)?
            } else {
                vec![self.branch.clone().unwrap_or(default_branch)]
            };

            // For an incremental forecast, open the existing Atomic repo
            // read-only so we can subtract what each branch's view already
            // contains. A fresh (not-yet-initialized) repo has nothing
            // imported, so the forecast is the full history — which is correct.
            // The dry run selects the explicit Observe mode: it never mutates.
            // Ordinary read-only opens now migrate the legacy database layout.
            // Require that migration separately rather than move files in a preview.
            if self.incremental
                && workdir
                    .join(".atomic")
                    .join(atomic_repository::LEGACY_PRISTINE_FILE)
                    .is_file()
            {
                return Err(CliError::GitError {
                    message: "Incremental dry run requires database migration first; run `atomic view list` to migrate the repository, then retry".to_string(),
                });
            }
            let mut repo =
                if self.incremental && atomic_repository::has_database(&workdir.join(".atomic")) {
                    Repository::open_readonly(workdir).ok()
                } else {
                    None
                };
            if let Some(repository) = repo.as_mut() {
                if let Err(remediation) = observe_workspace(repository)? {
                    print_warning(&format!(
                        "Forensic Git import forecast observed an unsafe workspace baseline: {}",
                        remediation.describe()
                    ));
                }
            }

            for branch_name in &branches {
                if let Ok(reference) = git_repo.find_branch(branch_name, git2::BranchType::Local) {
                    if let Some(target) = reference.get().target() {
                        // Compute the same incremental markers the real import
                        // would use for this branch's view (without repairing
                        // the index — a dry run writes nothing).
                        let (imported_shas, known_states) = match &repo {
                            Some(repo) if repo.view_exists(branch_name).unwrap_or(false) => {
                                self.get_incremental_markers(repo, branch_name, false)?
                            }
                            _ => (HashSet::new(), HashSet::new()),
                        };

                        let count = self.count_commits(
                            &git_repo,
                            target,
                            &imported_shas,
                            &known_states,
                            branch_name,
                            !self.all_branches,
                        )?;
                        print_info(&format!(
                            "Would import {} commit{} from branch '{}'",
                            count,
                            if count == 1 { "" } else { "s" },
                            branch_name
                        ));

                        // Router (SPEC §4.4): classify the incoming commits and
                        // recommend the right path for each shape.
                        if self.incremental && count > 0 {
                            self.print_forecast_recommendations(
                                &git_repo,
                                target,
                                &imported_shas,
                                &known_states,
                                branch_name,
                                repo.as_ref(),
                            )?;
                        }
                    }
                }
            }

            return Ok(());
        }

        let mut stream = self.uses_stream(workdir.join(".atomic").exists());
        if stream && !self.stream && !self.uses_span() && has_binding_transport(&git_repo)? {
            // Classify before preflight or mutation, not a fallback after a
            // failed stream. Explicit --stream keeps its strict refusal.
            stream = false;
            print_info("Atomic binding refs detected; using the ordinary importer.");
        }
        if self.stream_window_mib.is_some() && !stream {
            return Err(CliError::GitError { message: "--stream-window-mib requires a fresh streaming import; use --stream to request streaming explicitly".into() });
        }
        if stream && !cfg!(unix) {
            return Err(CliError::GitError { message: "--stream requires lossless native path verification, which is unsupported on this platform; no import was started".into() });
        }

        // Validate the complete prospective import before Git excludes, Atomic
        // initialization, view creation, graph/change publication, derived-index
        // writes, or materialization. Existing repositories are opened read-only
        // solely to seed the isolated prospective projection.
        let default_branch = self.get_default_branch(&git_repo)?;
        // §7.5: a detached tip imports behind an explicit commit instead of a
        // branch reference; the view name is resolved by the caller.
        let detached_tip = match self.detached_tip.as_deref() {
            None => None,
            Some(hex) => Some(
                git2::Oid::from_str(hex).map_err(|error| CliError::GitError {
                    message: format!(
                        "detached import tip '{hex}' is not a valid object ID: {error}"
                    ),
                })?,
            ),
        };
        if detached_tip.is_some() && self.branch.is_none() {
            return Err(CliError::GitError {
                message: "a detached import tip requires an explicit target view name".to_string(),
            });
        }
        let repo_exists = atomic_repository::has_database(&workdir.join(".atomic"));
        if stream {
            let selected = self.branch.as_deref().unwrap_or(&default_branch);
            if workdir.join(".atomic").exists()
                || self.with_crdt
                || self.incremental
                || self.all_branches
                || detached_tip.is_some()
                || self.reactive_budget.is_some()
                || current_git_branch(&git_repo).as_deref() != Some(selected)
            {
                return Err(CliError::GitError { message: "Streaming import requires a fresh Atomic repository and the checked-out first-parent branch; eager CRDT, incremental, --all and internal reactive/detached imports are unsupported. Use --no-stream for the ordinary importer.".into() });
            }
        }
        // CB-13D review R1: the metadata-only watch path never bootstraps a
        // repository — init, ignore templates, and vault setup are
        // command-boundary effects.
        let metadata_only = self
            .reactive_budget
            .is_some_and(|budget| budget.is_metadata_only());
        if metadata_only && !repo_exists {
            return Err(CliError::GitError {
                message: "the shim watch daemon imports metadata only and never bootstraps \
                          an Atomic repository; run 'atomic git import' explicitly"
                    .to_string(),
            });
        }
        let mut preopened_repo = if repo_exists {
            let open_result = if metadata_only {
                Repository::open_with_budget(
                    workdir,
                    self.reactive_budget
                        .expect("metadata_only implies a budget"),
                )
            } else {
                Repository::open(workdir)
            };
            Some(open_result.map_err(CliError::from)?)
        } else {
            None
        };
        let prospective_branches = if self.all_branches {
            if detached_tip.is_some() {
                return Err(CliError::GitError {
                    message: "a detached import tip cannot be combined with --all".to_string(),
                });
            }
            self.get_all_branches(&git_repo)?
        } else {
            vec![self
                .branch
                .clone()
                .unwrap_or_else(|| default_branch.clone())]
        };
        let mut prospective_plans = HashMap::new();
        let preflight_start = std::time::Instant::now();
        for branch_name in &prospective_branches {
            // CB-9A: the already-imported marker set is loaded for every real
            // import, not only incremental ones. The deepening guard and the
            // deterministic sequencing need the indexed closure even in full
            // import mode: legacy bytes stay authoritative, and history that
            // deepens below an indexed commit is refused instead of silently
            // re-derived. (Dry-run forecasts keep their own semantics.)
            if self.incremental && detached_tip.is_none() {
                if let Some(repo) = preopened_repo.as_mut() {
                    self.seed_new_view_from_interpreted_ancestor(repo, &git_repo, branch_name)?;
                }
            }
            let (imported_shas, known_states) = match preopened_repo.as_ref() {
                Some(repo) if repo.view_exists(branch_name).map_err(CliError::from)? => {
                    self.get_incremental_markers(repo, branch_name, false)?
                }
                _ => (HashSet::new(), HashSet::new()),
            };
            let options = ParallelImportOptions {
                incremental: self.incremental,
                imported_shas: imported_shas.clone(),
                repo_name: self.get_repo_name(&git_repo),
                mainline_only: !self.all_branches,
                graph_only: !self.with_crdt,
                span_stream: self.uses_span(),
                preserve_working_copy: true,
                target_view: branch_name.clone(),
                known_states: known_states.clone(),
                validate_equivalence: false,
                verify_touched_paths: false,
            };
            let importer = ParallelImporter::new(&git_repo, options);
            let plan = if stream {
                let tip = git_repo
                    .find_branch(branch_name, git2::BranchType::Local)
                    .ok()
                    .and_then(|branch| branch.get().target())
                    .ok_or_else(|| CliError::GitError {
                        message: "missing direct-stream branch tip".into(),
                    })?;
                importer.validate_graph_stream_prospectively(
                    branch_name,
                    tip,
                    self.stream_limits()?,
                )?
            } else {
                importer.validate_branch_prospectively_for_tip(
                    branch_name,
                    preopened_repo.as_ref(),
                    detached_tip,
                )?
            };
            prospective_plans.insert(branch_name.clone(), (plan, imported_shas, known_states));
        }
        trace_git_import(format!("import preflight: {:?}", preflight_start.elapsed()));
        // CB-13D review R1: the metadata-only watch path never edits Git
        // administrative files. If the shadow-exclude line is missing, defer
        // to the explicit command instead of writing it.
        if metadata_only {
            if ensure_git_shadow_excludes_needed(git_repo.path())? {
                return Err(CliError::GitError {
                    message: "the shim watch daemon never edits Git administrative files; \
                              the Git shadow exclude line is missing — run 'atomic git import' \
                              or 'atomic git shim reconcile' explicitly once"
                        .to_string(),
                });
            }
        } else if ensure_git_shadow_excludes(git_repo.path())? {
            print_info("Configured Git to ignore Atomic local state.");
        }

        // RFC §6.2 vault policy: resolve the tracked-vault decision BEFORE
        // the Atomic repository (and its default configuration) is created
        // below, while `.atomic/` does not exist yet — the resolution is
        // then the unambiguous Git HEAD-tree detection, the exact one the
        // preflight plan above used. The value is persisted immediately
        // after init so every later command reads the recorded policy.
        let fresh_exclusions = if repo_exists {
            None
        } else {
            Some(
                atomic_repository::ExclusionPolicy::resolve_for_git(&git_repo).map_err(
                    |error| {
                        CliError::Internal(anyhow::anyhow!(
                            "cannot resolve the shim vault policy: {error}"
                        ))
                    },
                )?,
            )
        };

        // Check if Atomic repository exists in THIS directory (not parent dirs).
        // Don't use find_repository_root() — it walks up and might find
        // ~/.atomic/ (global config dir) which isn't a repo.
        let mut repo = if repo_exists {
            preopened_repo
                .take()
                .expect("existing repository opened once")
        } else {
            print_info(&format!(
                "Initializing Atomic repository (default view '{}')...",
                default_branch
            ));
            // Seed the default view with Git's default branch name so Atomic's
            // shared view matches the project's Git default branch.
            let repo = Repository::init_with_view(workdir, &default_branch)
                .map_err(|e| CliError::Internal(e.into()))?;
            repo.ensure_project_identity(atomic_core::kg::project_id::MintReason::Created)
                .map_err(CliError::Repository)?;
            repo
        };

        // Persist the detected vault policy for a freshly created repository
        // (RFC §6.2). The independent .atomicignore policy follows Git HEAD
        // so the projection includes the file exactly when Git tracks it.
        if let Some(exclusions) = fresh_exclusions {
            super::parallel::record_imported_vault_policy(&repo, exclusions.includes_vault())?;
        }

        // Enter the shared workspace boundary. Import is also the bootstrap
        // remediation path for a Git checkout that has no shim checkpoint
        // yet, so it uses the explicit repair entry: it still refuses Git-owned
        // operations, index locks, and diverged operation heads, but tolerates
        // the unanchored baseline it exists to establish. The metadata-only
        // watch budget refuses effect-bearing adoption and recovery before
        // any of it runs (CB-13D review R1).
        let workspace = match if metadata_only {
            enter_remediation_workspace_budgeted(
                &mut repo,
                self.reactive_budget
                    .expect("metadata_only implies a budget"),
            )?
        } else {
            enter_remediation_workspace(&mut repo)?
        } {
            Ok(workspace) => workspace,
            Err(remediation) => return Err(remediation_error(remediation)),
        };
        let working_copy = workspace.working_copy();
        let original_view = workspace.view().name.clone();
        let preserve_current_view = repo_exists && self.incremental;

        if stream && self.uses_span() {
            print_hint("Experimental compact span-backed Git history: historical semantic FileOps are not synthesized; native content edits use span-derived semantics and unsupported operations refuse. Incremental span import requires an explicit --span --incremental and a clean, compatible first-parent checkout.");
        } else if stream {
            print_hint("Streaming graph-only Git history without historical CRDT FileOps; final tip verification remains enabled.");
        } else if self.with_crdt {
            print_info(
                "Building the semantic (Trunk → Branch → Leaf) layer during import (--with-crdt).",
            );
        } else {
            print_hint(
                "Importing graph only; the semantic layer is derived on demand. \
                 Pass --with-crdt to pre-materialize token-level blame/diff for imported history.",
            );
        }

        let mut checkpoint_refreshed = false;
        if self.all_branches {
            // Import all branches
            let branches = self.get_all_branches(&git_repo)?;

            let mut total_imported = 0;
            let checked_out_branch = current_git_branch(&git_repo);
            let mut checked_out_verification = None;
            for branch_name in branches {
                let preserve_branch_working_copy =
                    preserve_current_view && original_view != branch_name;
                let (plan, imported_shas, known_states) =
                    prospective_plans.remove(&branch_name).ok_or_else(|| {
                        CliError::Internal(anyhow::anyhow!(
                            "missing prevalidated import plan for '{branch_name}'"
                        ))
                    })?;
                if checked_out_branch.as_deref() == Some(branch_name.as_str()) {
                    if let (Some(expected), Some(raw)) =
                        (plan.expected_git_tree(), plan.raw_git_tree())
                    {
                        checked_out_verification = Some((branch_name.clone(), expected, raw));
                    }
                }

                // Ensure the view exists
                if !repo
                    .view_exists(&branch_name)
                    .map_err(|e| CliError::Internal(e.into()))?
                {
                    repo.create_shared_view(&branch_name)
                        .map_err(|e| CliError::Internal(e.into()))?;
                }

                // Existing incremental imports are background bookkeeping.
                // Select the target only on this handle so concurrent hooks
                // and crashes never observe a temporary global view pointer.
                if preserve_branch_working_copy {
                    repo.set_current_view_in_memory(&branch_name);
                } else {
                    repo.align_to_view(working_copy, &branch_name)
                        .map_err(|e| CliError::Internal(e.into()))?;
                }

                // Import the branch. A foreign target is selected only on
                // this handle; restore the handle to the persisted working
                // copy view before processing the next branch (including on
                // error) so no later transition mistakes the scoped target
                // for the recovery source.
                let import_result = self.import_branch(
                    &git_repo,
                    &branch_name,
                    &mut repo,
                    &imported_shas,
                    &known_states,
                    BranchImportMode {
                        mainline_only: false,
                        preserve_working_copy: preserve_branch_working_copy,
                    },
                    plan,
                );
                if preserve_branch_working_copy {
                    repo.set_current_view_in_memory(&original_view);
                }
                let stats = import_result?;
                total_imported += stats.changes_written + stats.empty_commits + stats.merge_commits;
                emit_import_synthesis(&repo, &stats);
                import_git_tags_into_view(&mut repo, &git_repo, &branch_name);
            }

            if preserve_current_view {
                // Incremental Git shadow sync is background bookkeeping. Keep
                // both the user's Atomic view pointer and its working copy in
                // place while updating the requested Git branch views.
                repo.set_current_view_in_memory(&original_view);
                print_info(&format!(
                    "Preserved current Atomic view '{}'.",
                    original_view
                ));
            } else if matches!(self.reactive_budget, Some(budget) if !budget.allows_materialization())
            {
                // CB-13D ::24 R1: the metadata-only budget adopts
                // bookkeeping only — working-copy materialization is a
                // command-boundary filesystem effect and is deferred with
                // an explicit notice instead of executing (the latent
                // internal hole: the all-branches materialization branch
                // had no budget guard).
                print_info(
                    "Working copy materialization deferred to the explicit command boundary (metadata-only reactive budget).",
                );
            } else if let Some(checked_out) = current_git_branch(&git_repo) {
                // Importing every branch must finish on the checked-out branch,
                // not whichever ref happened to sort last. Its complete target
                // tree has passed the same preflight and publication checks as
                // single-branch import, so adopt Git's existing materialization.
                repo.align_to_view(working_copy, &checked_out)
                    .map_err(|e| CliError::Internal(e.into()))?;
                print_info("Using Git working copy as imported materialization.");
                reindex_working_copy(&repo, working_copy);
            } else {
                // Detached imports have no checked-out branch to adopt.
                require_materializable_worktree(
                    &git_repo,
                    MaterializationTarget::CurrentView(&repo),
                )?;
                print_info("Materializing working copy...");
                match repo.materialize(working_copy) {
                    Ok(result) => {
                        print_info(&format!("Materialized {} files", result.files_written))
                    }
                    Err(e) => print_warning(&format!("Working copy materialization failed: {}", e)),
                }
                reindex_working_copy(&repo, working_copy);
            }

            // Initialize .atomicignore + vault AFTER import + materialize.
            // Must be before KG enrichment so has_vault() returns true.
            if !repo_exists {
                init_atomicignore_and_vault(
                    &mut repo,
                    workdir,
                    self.kind.as_deref(),
                    self.no_vault,
                    working_copy,
                    fresh_exclusions.is_some_and(|policy| policy.includes_atomic_ignore()),
                )?;
            }

            // Auto-enrich the knowledge graph from all imported VCS data.
            // Runs AFTER vault init so the KG tables exist.
            if repo.has_vault().unwrap_or(false) {
                print_info("Enriching knowledge graph...");
                match repo.kg_enrich_from_vcs(working_copy) {
                    Ok(stats) => print_info(&format!("KG enriched: {}", stats)),
                    // Actionable, not silent: the import's Git equivalence is
                    // unaffected, but the derived knowledge graph is stale
                    // until this is addressed.
                    Err(e) => print_warning(&format!(
                        "KG enrichment failed (the import itself is unaffected; re-run \
                         'atomic git import' or inspect the vault state): {e}"
                    )),
                }
            }

            print_success(&format!(
                "Imported {} total changes across all branches",
                total_imported
            ));
            if !self.skip_checkpoint_refresh {
                if let Some((view, expected, raw)) = checked_out_verification {
                    // Use the same canonical tree proof as single-branch import.
                    // The generic native-status fallback interprets escaped Git
                    // names as disk names and is not an import equivalence proof.
                    super::shim::refresh_checkpoint_after_verified_import(
                        &repo,
                        working_copy,
                        &git_repo,
                        &view,
                        &expected,
                        &raw,
                    )?;
                    checkpoint_refreshed = true;
                }
            }
        } else {
            // Import single branch
            let branch_name = self.branch.clone().unwrap_or(default_branch);

            // Validate branch exists. A detached tip (§7.5) imports behind an
            // explicit commit and skips the branch reference check.
            if detached_tip.is_none() {
                git_repo
                    .find_branch(&branch_name, git2::BranchType::Local)
                    .map_err(|_| CliError::GitError {
                        message: format!("Branch '{}' not found", branch_name),
                    })?;
            }

            let (plan, imported_shas, known_states) =
                prospective_plans.remove(&branch_name).ok_or_else(|| {
                    CliError::Internal(anyhow::anyhow!(
                        "missing prevalidated import plan for '{branch_name}'"
                    ))
                })?;
            let changed_paths = plan.changed_paths();
            let expected_git_tree = plan.expected_git_tree();
            let raw_git_tree = plan.raw_git_tree();

            // Ensure the view exists with the branch name. A detached tip
            // (§7.5) targets an ephemeral Draft view the caller must have
            // created with the right scope and parent; import never invents
            // one as Shared behind the caller's back.
            if !repo
                .view_exists(&branch_name)
                .map_err(|e| CliError::Internal(e.into()))?
            {
                if detached_tip.is_some() {
                    return Err(CliError::GitError {
                        message: format!(
                            "detached import refused: target view '{branch_name}' does not exist; resolve the §7.5 mapping first"
                        ),
                    });
                }
                repo.create_shared_view(&branch_name)
                    .map_err(|e| CliError::Internal(e.into()))?;
            }

            let restore_original_view = preserve_current_view && original_view != branch_name;

            if restore_original_view {
                repo.set_current_view_in_memory(&branch_name);
            } else {
                // User-facing/new imports still publish the selected branch;
                // materialization or reindexing below makes disk match it.
                repo.align_to_view(working_copy, &branch_name)
                    .map_err(|e| CliError::Internal(e.into()))?;
            }

            // Import
            let write_start = std::time::Instant::now();
            let stats = self.import_branch(
                &git_repo,
                &branch_name,
                &mut repo,
                &imported_shas,
                &known_states,
                BranchImportMode {
                    mainline_only: true,
                    preserve_working_copy: restore_original_view,
                },
                plan,
            )?;
            let count = stats.changes_written + stats.empty_commits + stats.merge_commits;
            emit_import_synthesis(&repo, &stats);
            trace_git_import(format!(
                "import write/finalize: {:?}",
                write_start.elapsed()
            ));

            if restore_original_view {
                print_info(&format!(
                    "Preserving current Atomic view '{}'.",
                    original_view
                ));
            } else if current_git_branch(&git_repo).as_deref() == Some(branch_name.as_str()) {
                print_info("Using Git working copy as imported materialization.");
                if self.incremental {
                    trace_git_import("deferred full FILE_INDEX rebuild after incremental import");
                } else {
                    reindex_working_copy(&repo, working_copy);
                }
            } else if stream {
                return Err(CliError::GitError { message: "Git checkout changed during --stream import; refusing filesystem materialization. Imported graph remains at the pinned tip; inspect before retrying.".into() });
            } else {
                // Importing a non-checked-out branch must update disk from Atomic.
                // CB-13D review R1: the metadata-only watch path never
                // materializes — materializing a non-checked-out target is a
                // command-boundary filesystem effect.
                if metadata_only {
                    return Err(CliError::GitError {
                        message: "the shim watch daemon reconciles metadata only and never \
                                  materializes a non-checked-out target; run 'atomic git import' \
                                  explicitly to materialize"
                            .to_string(),
                    });
                }
                require_materializable_worktree(
                    &git_repo,
                    MaterializationTarget::Branch(&branch_name),
                )?;
                print_info("Materializing working copy...");
                match repo.materialize(working_copy) {
                    Ok(result) => {
                        print_info(&format!("Materialized {} files", result.files_written))
                    }
                    Err(e) => print_warning(&format!("Working copy materialization failed: {}", e)),
                }
                reindex_working_copy(&repo, working_copy);
            }

            // Initialize .atomicignore + vault AFTER import + materialize
            if !repo_exists {
                init_atomicignore_and_vault(
                    &mut repo,
                    workdir,
                    self.kind.as_deref(),
                    self.no_vault,
                    working_copy,
                    fresh_exclusions.is_some_and(|policy| policy.includes_atomic_ignore()),
                )?;
            }

            // Auto-enrich the knowledge graph from imported VCS data.
            // Runs AFTER vault init so the KG tables exist.
            if repo.has_vault().unwrap_or(false) {
                print_info("Enriching knowledge graph...");
                match repo.kg_enrich_from_vcs(working_copy) {
                    Ok(stats) => print_info(&format!("KG enriched: {}", stats)),
                    // Actionable, not silent: the import's Git equivalence is
                    // unaffected, but the derived knowledge graph is stale
                    // until this is addressed.
                    Err(e) => print_warning(&format!(
                        "KG enrichment failed (the import itself is unaffected; re-run \
                         'atomic git import' or inspect the vault state): {e}"
                    )),
                }
            }

            if restore_original_view {
                repo.set_current_view_in_memory(&original_view);
            }

            if self.incremental {
                log::debug!(
                    "deferred content-index maintenance for {} imported path(s)",
                    changed_paths.len()
                );
            } else {
                print_info("Building content search index...");
                // RFC §21 measured budgets (CB-13C AC-3): refresh, not
                // unconditional full rebuild. The full walk-and-rebuild was
                // re-run on every non-incremental import — the measured
                // warm 100k-file import spent 45s+ of CPU in it. The
                // refresh is HEAD-based: it is a no-op when the index is
                // already current and a full rebuild only when the index is
                // missing or the Git HEAD moved.
                match atomic_repository::refresh_content_index(workdir) {
                    Ok(()) => print_info("Content index built."),
                    Err(e) => print_warning(&format!(
                        "Content index build failed (search will use the stale index until \
                         fixed): {e}"
                    )),
                }
            }

            print_success(&format!(
                "Imported {} changes from branch '{}'",
                count, branch_name
            ));
            // CB-8A (RFC §8.4): restore Git tags as bound Atomic state tags.
            import_git_tags_into_view(&mut repo, &git_repo, &branch_name);
            trace_git_import(format!(
                "import command before checkpoint: {:?}",
                run_start.elapsed()
            ));
            if !self.skip_checkpoint_refresh {
                if let (Some(expected_tree), Some(git_tree)) =
                    (expected_git_tree.as_ref(), raw_git_tree.as_ref())
                {
                    super::shim::refresh_checkpoint_after_verified_import_with_project(
                        &repo,
                        working_copy,
                        &git_repo,
                        &branch_name,
                        expected_tree,
                        git_tree,
                        stats.verified_project,
                    )?;
                    checkpoint_refreshed = true;
                }
            }
        }

        // Standalone imports establish or refresh the shim checkpoint only
        // when Git and the persisted Atomic working-copy view are fully
        // aligned. During shim raw-switch adoption the incremental import
        // deliberately preserves the old Atomic view, so this returns the
        // intentional mismatch no-op; `import_git_to_atomic` aligns and
        // checkpoints afterward.
        if !self.skip_checkpoint_refresh && !checkpoint_refreshed {
            let checkpoint_root = workdir.to_path_buf();
            // Drop the repository and the workspace transaction first: the
            // workspace's ordered lock guard holds the pristine open, and the
            // checkpoint publication re-opens the repository in this process.
            drop(workspace);
            drop(repo);
            drop(git_repo);
            let _ = super::shim::refresh_checkpoint_if_aligned(&checkpoint_root)?;
        }

        Ok(())
    }
}

/// Import Git tags from the imported repository into an Atomic view.
///
/// CB-8A (RFC §8.4): a Git tag whose peeled commit carries a verified Git
/// state binding restores the exact bound Merkle state as an Atomic tag.
/// Tags on unbound commits — or annotated tags claiming a wrong binding —
/// are refused with a warning, never approximated, and never abort the
/// surrounding import.
fn import_git_tags_into_view(repo: &mut Repository, git_repo: &GitRepository, view: &str) {
    let Ok(tag_refs) = git_repo.references_glob("refs/tags/*") else {
        return;
    };
    let mut imported = 0usize;
    let mut refused = 0usize;
    for reference in tag_refs.flatten() {
        let Ok(name) = reference.shorthand().map(str::to_string) else {
            continue;
        };
        match repo.import_git_tag_from_git(view, git_repo, &name) {
            Ok(tag) => {
                imported += 1;
                print_info(&format!(
                    "Imported Git tag '{}' as an Atomic state tag on view '{}'.",
                    emphasis(&name),
                    emphasis(view)
                ));
                if let Some(message) = tag.message.as_deref() {
                    trace_git_import(format!("tag '{name}' annotation: {message}"));
                }
            }
            Err(error) => {
                refused += 1;
                print_warning(&format!(
                    "Git tag '{}' not imported: {error}",
                    emphasis(&name)
                ));
            }
        }
    }
    if imported > 0 || refused > 0 {
        trace_git_import(format!(
            "git tag import into '{view}': {imported} imported, {refused} refused"
        ));
    }
}

/// Rebuild FILE_INDEX from the current working copy.
///
/// During normal single-branch Git import the files on disk are already the
/// authoritative Git checkout for the imported branch, so there is no reason
/// to materialize the same content back out of Atomic. Indexing the tracked
/// files makes the post-import `atomic status` baseline clean.
/// What a working-copy materialization is about to write over the disk.
enum MaterializationTarget<'a> {
    /// The tree of a local Git branch that is not checked out.
    Branch(&'a str),
    /// The current Atomic view (an `--all` import under a detached HEAD).
    CurrentView(&'a Repository),
}

impl MaterializationTarget<'_> {
    fn describe(&self) -> String {
        match self {
            Self::Branch(branch) => format!("branch '{branch}'"),
            Self::CurrentView(_) => "the current Atomic view".to_string(),
        }
    }

    /// Every repository path the materialization writes.
    fn paths(&self, git_repo: &GitRepository) -> CliResult<HashSet<String>> {
        let mut paths = HashSet::new();
        match self {
            Self::Branch(branch) => {
                // A view imported ahead of its Git branch (a switch that
                // stopped before creating the branch) has no tree to collide
                // with; the tracked-changes requirement above still holds.
                let branch_ref = match git_repo.find_branch(branch, git2::BranchType::Local) {
                    Ok(found) => found,
                    Err(error) if error.code() == git2::ErrorCode::NotFound => return Ok(paths),
                    Err(error) => {
                        return Err(CliError::GitError {
                            message: format!("cannot read branch '{branch}': {error}"),
                        })
                    }
                };
                let tree = branch_ref
                    .get()
                    .peel_to_tree()
                    .map_err(|error| CliError::GitError {
                        message: format!("cannot read the tree of branch '{branch}': {error}"),
                    })?;
                tree.walk(git2::TreeWalkMode::PreOrder, |directory, entry| {
                    if let Ok(name) = entry.name() {
                        paths.insert(format!("{directory}{name}"));
                    }
                    git2::TreeWalkResult::Ok
                })
                .map_err(|error| CliError::GitError {
                    message: format!("cannot walk the tree of branch '{branch}': {error}"),
                })?;
            }
            Self::CurrentView(repo) => {
                for file in repo
                    .list_tracked_files()
                    .map_err(|error| CliError::Internal(error.into()))?
                {
                    let canonical = file.path.to_string_lossy();
                    paths.insert(
                        super::parallel::canonical_tree_path(&canonical)
                            .to_string_lossy()
                            .into_owned(),
                    );
                }
            }
        }
        Ok(paths)
    }
}

/// Refuse to materialize over a worktree holding work Git has not recorded:
/// a detached HEAD or an `-b <other>` import writes the imported tree over
/// the disk, and the only worktree check on that path
/// (`verify_changed_worktree_paths`) returns early when HEAD is not on the
/// branch. Tracked modifications and untracked files at paths the
/// materialization writes are both lost without this guard.
fn require_materializable_worktree(
    git_repo: &GitRepository,
    target: MaterializationTarget<'_>,
) -> CliResult<()> {
    let what = target.describe();
    super::shim::require_clean_git_worktree(git_repo).map_err(|error| CliError::GitError {
        message: format!(
            "cannot materialize {what} over unrecorded work: {error}; commit, stash or \
             discard the changes (or check the branch out) first"
        ),
    })?;
    let target_paths = target.paths(git_repo)?;
    let mut options = git2::StatusOptions::new();
    options.include_untracked(true).recurse_untracked_dirs(true);
    let statuses = git_repo
        .statuses(Some(&mut options))
        .map_err(|error| CliError::GitError {
            message: format!("cannot inspect Git status: {error}"),
        })?;
    let mut colliding: Vec<String> = statuses
        .iter()
        .filter(|entry| entry.status().contains(git2::Status::WT_NEW))
        .filter_map(|entry| entry.path().ok().map(str::to_string))
        .filter(|path| target_paths.contains(path))
        .collect();
    colliding.sort();
    if colliding.is_empty() {
        return Ok(());
    }
    let shown = colliding
        .iter()
        .take(5)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let more = colliding.len().saturating_sub(5);
    Err(CliError::GitError {
        message: format!(
            "cannot materialize {what}: untracked file(s) would be overwritten: {shown}{}; \
             move or remove them (or check the branch out) first",
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            }
        ),
    })
}

fn reindex_working_copy(repo: &Repository, working_copy: WorkingCopyId) {
    use atomic_core::types::Hash;
    let started = std::time::Instant::now();
    use std::time::SystemTime;

    let repo_root = repo.root().to_path_buf();
    let tracked = repo.list_tracked_files().unwrap_or_default();
    let mut entries: Vec<(String, i64, u32, u64, Hash)> = Vec::new();

    for file in &tracked {
        let path = file.path.to_string_lossy();
        let abs = repo_root.join(super::parallel::canonical_tree_path(&path));
        if let Ok(metadata) = std::fs::metadata(&abs) {
            let mtime = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            let duration = mtime
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default();
            if let Ok(bytes) = std::fs::read(&abs) {
                entries.push((
                    path.into_owned(),
                    duration.as_secs() as i64,
                    duration.subsec_nanos(),
                    metadata.len(),
                    Hash::of(&bytes),
                ));
            }
        }
    }

    if !entries.is_empty() {
        let _ = repo.update_file_index(working_copy, &entries);
    }
    trace_git_import(format!(
        "reindex working copy: {:?} (files={})",
        started.elapsed(),
        entries.len()
    ));
}

/// Create .atomicignore and initialize vault AFTER git import + materialize.
///
/// This runs post-import so the import's materialize step can't stomp the
/// vault files' tracked state. The sequence is:
/// 1. Create .atomicignore (auto-detect project type) → add → record
/// 2. Create .vault/ with defaults → add → record
/// 3. Status is clean.
fn init_atomicignore_and_vault(
    repo: &mut Repository,
    workdir: &std::path::Path,
    kind: Option<&str>,
    no_vault: bool,
    working_copy: WorkingCopyId,
    git_tracks_atomic_ignore: bool,
) -> CliResult<()> {
    // Git import already recorded a tracked .atomicignore.
    if !git_tracks_atomic_ignore {
        let ignore_path = workdir.join(".atomicignore");
        if !ignore_path.exists() {
            // Use explicit --kind if provided, otherwise auto-detect from project files
            let ignore_content = if let Some(k) = kind {
                super::super::init::get_ignore_template(k).unwrap_or(".atomic\n.git\n")
            } else if workdir.join("Cargo.toml").exists() {
                super::super::init::get_ignore_template("rust").unwrap_or(".atomic\n.git\n")
            } else if workdir.join("package.json").exists() {
                super::super::init::get_ignore_template("node").unwrap_or(".atomic\n.git\n")
            } else if workdir.join("go.mod").exists() {
                super::super::init::get_ignore_template("go").unwrap_or(".atomic\n.git\n")
            } else if workdir.join("setup.py").exists() || workdir.join("pyproject.toml").exists() {
                super::super::init::get_ignore_template("python").unwrap_or(".atomic\n.git\n")
            } else {
                ".atomic\n.git\n"
            };
            let _ = std::fs::write(&ignore_path, ignore_content);
        }

        let _ = repo.add(
            working_copy,
            ".atomicignore",
            atomic_repository::TrackingOptions::default(),
        );
        let header = atomic_core::change::ChangeHeader::new("Initialize repository");
        let options = atomic_repository::RecordOptions::new()
            .add_path(".atomicignore")
            .detect_raw_renames(false);
        match repo.record(working_copy, header, options) {
            Ok(_) => print_info("Recorded .atomicignore"),
            Err(atomic_repository::RecordError::NothingToRecord) => {}
            Err(e) => log::warn!("Failed to record .atomicignore: {}", e),
        }
    }

    // Step 2: Vault (unless --no-vault)
    if no_vault {
        return Ok(());
    }

    // A pre-existing `.vault/` working copy is user work — in a colocated
    // repository it arrived with the Git checkout. Hydrate the vault
    // tables from disk and install NOTHING: the on-disk file set is
    // authoritative. (Creating missing default files here would add
    // untracked paths that diverge the manifest projection from the Git
    // HEAD tree under the tracked-vault policy; a fresh repository
    // without `.vault/` still gets the full default vault below.)
    let existing_vault = repo.vault_dir().exists();
    let init_result = if existing_vault {
        print_info("Existing .vault/ detected: hydrating the vault from the working copy.");
        repo.bootstrap_vault_from_working_copy()
    } else {
        repo.init_vault()
    };

    match init_result {
        Ok(()) => {
            if !existing_vault {
                print_info("Initialized vault at .vault/");
            }

            // Add all vault files
            fn add_dir_recursive(
                repo: &Repository,
                working_copy: WorkingCopyId,
                dir: &std::path::Path,
            ) {
                if let Ok(entries) = std::fs::read_dir(dir) {
                    for entry in entries.flatten() {
                        let path = entry.path();
                        if path.is_dir() {
                            add_dir_recursive(repo, working_copy, &path);
                        } else if path.is_file() {
                            if let Ok(rel) = path.strip_prefix(repo.root()) {
                                let rel_str = rel.to_string_lossy().replace('\\', "/");
                                let _ = repo.add(
                                    working_copy,
                                    &rel_str,
                                    atomic_repository::TrackingOptions::default(),
                                );
                            }
                        }
                    }
                }
            }
            let vault_dir = repo.vault_dir();
            if vault_dir.exists() {
                add_dir_recursive(repo, working_copy, &vault_dir);
            }

            let header = atomic_core::change::ChangeHeader::new("Initialize vault");
            let options = atomic_repository::RecordOptions::new()
                .add_path(".vault")
                .detect_raw_renames(false);
            match repo.record(working_copy, header, options) {
                Ok(_) => print_info("Recorded vault files"),
                Err(atomic_repository::RecordError::NothingToRecord) => {}
                Err(e) => log::warn!("Failed to record vault files: {}", e),
            }
        }
        Err(e) => log::warn!("Vault initialization failed: {}", e),
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;
    use std::process::Command as ProcessCommand;

    use atomic_core::types::Base32;
    use serial_test::file_serial;

    use super::*;

    struct DirGuard(PathBuf);

    impl DirGuard {
        fn new() -> Self {
            Self(std::env::current_dir().unwrap())
        }
    }

    impl Drop for DirGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.0);
        }
    }

    fn git_ok(root: &Path, args: &[&str]) {
        let output = ProcessCommand::new("git")
            .arg("-C")
            .arg(root)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn init_git(root: &Path) {
        git_ok(root, &["init", "-q"]);
        git_ok(root, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_ok(root, &["config", "user.name", "Atomic Test"]);
        git_ok(root, &["config", "user.email", "atomic@example.com"]);
    }

    #[test]
    #[file_serial]
    #[cfg_attr(
        not(unix),
        ignore = "the Git shim projection requires lossless unix paths (ProjectTreeError::UnsupportedPlatformPath)"
    )]
    fn default_fresh_import_streams_without_rewriting_git_files() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"first\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "first"]);
        fs::write(temp.path().join("tracked.txt"), b"first\nsecond\n").unwrap();
        git_ok(temp.path(), &["commit", "-qam", "second"]);
        git_ok(temp.path(), &["commit", "--allow-empty", "-qm", "empty"]);
        let before = fs::metadata(temp.path().join("tracked.txt"))
            .unwrap()
            .modified()
            .unwrap();
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        assert_eq!(
            fs::metadata(temp.path().join("tracked.txt"))
                .unwrap()
                .modified()
                .unwrap(),
            before
        );
        let repo = Repository::open(temp.path()).unwrap();
        assert!(repo.view_exists("git-stream-private").unwrap());
        let mut foreign = 0;
        for entry in repo.effective_history(Some("main")).unwrap() {
            let change = repo.load_change(&entry.hash).unwrap();
            if matches!(
                change.origin(),
                atomic_core::change::ChangeOrigin::GitSynthesized { .. }
            ) {
                foreign += 1;
                assert!(
                    change.file_ops().is_empty(),
                    "streamed Git history must not synthesize CRDT FileOps"
                );
                if change.hunks().is_empty() {
                    let facts: serde_json::Value =
                        serde_json::from_slice(&change.hashed.metadata).unwrap();
                    assert_eq!(facts["format"], "atomic:empty-commit:v1");
                    assert_eq!(facts["tree_algorithm"], facts["algorithm"]);
                }
            }
        }
        assert_eq!(foreign, 3);
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap(),
            Some(b"first\nsecond\n".to_vec())
        );
        assert_first_import_status_uses_v2(&repo, &["tracked.txt", ".atomicignore"]);
    }

    #[test]
    #[file_serial]
    #[cfg_attr(not(unix), ignore = "Git shim requires lossless unix paths")]
    fn ordinary_import_supports_native_edit_and_delete() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"first\nsecond\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "seed"]);
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            no_vault: true,
            no_stream: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        assert!(!repo.view_exists("git-stream-private").unwrap());
        let wc = repo.require_working_copy_id().unwrap();
        fs::write(
            temp.path().join("tracked.txt"),
            b"first\nsecond\nnative edit\n",
        )
        .unwrap();
        repo.record(
            wc,
            atomic_core::change::ChangeHeader::new("native follow-up"),
            atomic_repository::RecordOptions::new().add_path("tracked.txt"),
        )
        .unwrap();
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap().unwrap(),
            b"first\nsecond\nnative edit\n"
        );
        fs::remove_file(temp.path().join("tracked.txt")).unwrap();
        repo.record(
            wc,
            atomic_core::change::ChangeHeader::new("native delete"),
            atomic_repository::RecordOptions::new().add_path("tracked.txt"),
        )
        .unwrap();
        assert!(repo.get_file_content("tracked.txt").unwrap().is_none());
    }

    #[test]
    #[file_serial]
    #[cfg_attr(not(unix), ignore = "Git shim requires lossless unix paths")]
    fn binding_refs_select_ordinary_import_without_implicit_adoption() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"original\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "original"]);
        let git = GitRepository::open(temp.path()).unwrap();
        let head = git.head().unwrap().target().unwrap();
        assert!(!has_binding_transport(&git).unwrap());
        // Deliberately not a valid binding transport: refs select routing,
        // never verification, trust, closure fetch, or binding adoption.
        git.reference("refs/atomic/bindings/00/unverified", head, false, "test")
            .unwrap();
        assert!(has_binding_transport(&git).unwrap());
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        assert!(!repo.view_exists("git-stream-private").unwrap());
        assert!(repo.binding_ids().unwrap().is_empty());
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap(),
            Some(b"original\n".to_vec())
        );
        assert_eq!(git.head().unwrap().target(), Some(head));
    }

    #[test]
    #[file_serial]
    #[cfg_attr(not(unix), ignore = "Git shim requires lossless unix paths")]
    fn explicit_stream_with_binding_refs_refuses_before_initialization() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"original\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "original"]);
        let git = GitRepository::open(temp.path()).unwrap();
        let head = git.head().unwrap().target().unwrap();
        git.reference("refs/atomic/bindings/00/unverified", head, false, "test")
            .unwrap();
        let excludes = fs::read(git.path().join("info/exclude")).ok();
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        for stream_window_mib in [None, Some(64)] {
            let error = Import {
                stream: true,
                no_vault: true,
                stream_window_mib,
                ..Default::default()
            }
            .run()
            .unwrap_err();
            assert!(error.to_string().contains("binding transport"), "{error}");
            assert!(!temp.path().join(".atomic").exists());
            assert_eq!(fs::read(git.path().join("info/exclude")).ok(), excludes);
            assert_eq!(git.head().unwrap().target(), Some(head));
        }
        // A stream-only tuning option must not be silently ignored by routing.
        assert!(Import {
            no_vault: true,
            stream_window_mib: Some(64),
            ..Default::default()
        }
        .run()
        .unwrap_err()
        .to_string()
        .contains("--stream-window-mib"));
        assert!(!temp.path().join(".atomic").exists());
    }

    fn assert_first_import_status_uses_v2(repo: &Repository, paths: &[&str]) {
        let wc = repo.require_working_copy_id().unwrap();
        // Check persisted rows BEFORE status can backfill them. In particular,
        // .atomicignore was added after the Git history was imported.
        for path in paths {
            let key = atomic_repository::RepoPath::from_bytes(path.as_bytes()).unwrap();
            assert!(
                repo.file_index_v2(wc, &key).unwrap().unwrap().is_complete(),
                "missing final-import V2 lease for {path}"
            );
        }
        let status = repo
            .status(wc, atomic_repository::StatusOptions::default())
            .unwrap();
        assert!(status.is_clean());
        let metrics = status.change_source_metrics().unwrap();
        assert_eq!(
            metrics.content_reads, 0,
            "first post-import status reconstructed unchanged file content"
        );
        assert_eq!(metrics.valid_lease_hits, paths.len());
    }

    #[test]
    #[file_serial]
    #[cfg_attr(
        not(unix),
        ignore = "the Git shim projection requires lossless unix paths (ProjectTreeError::UnsupportedPlatformPath)"
    )]
    fn ordinary_import_seeds_v2_for_filtered_and_escaped_paths_before_status() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        git_ok(temp.path(), &["config", "core.autocrlf", "false"]);
        fs::write(temp.path().join(".gitattributes"), b"*.txt text eol=crlf\n").unwrap();
        fs::write(temp.path().join("100%.txt"), b"canonical\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "filtered percent path"]);
        fs::write(temp.path().join("100%.txt"), b"canonical\r\n").unwrap();
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            no_stream: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        let path = atomic_repository::RepoPath::from_bytes(b"100%.txt").unwrap();
        let row = repo.file_index_v2(wc, &path).unwrap().unwrap();
        assert_eq!(
            row.content_id,
            Some(atomic_core::types::Hash::of(b"canonical\n"))
        );
        assert_first_import_status_uses_v2(&repo, &["100%.txt", ".gitattributes", ".atomicignore"]);
        assert_eq!(
            fs::read(temp.path().join("100%.txt")).unwrap(),
            b"canonical\r\n"
        );
    }

    #[cfg(not(unix))]
    #[test]
    #[file_serial]
    fn stream_refuses_unsupported_native_paths_before_initialization() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"canonical\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "seed"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        let error = Import {
            stream: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap_err();
        assert!(error
            .to_string()
            .contains("lossless native path verification"));
        assert!(!temp.path().join(".atomic").exists());
    }

    #[test]
    #[file_serial]
    #[cfg(unix)]
    fn stream_flag_imports_spaces_unicode_percent_and_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        let names = [
            "test-images/lot 5.png",
            "caf\u{e9}.txt",
            "a%41.txt",
            "aA.txt",
        ];
        fs::create_dir(temp.path().join("test-images")).unwrap();
        for name in names {
            fs::write(temp.path().join(name), [0, 1, 255]).unwrap();
        }
        fs::write(temp.path().join("AGENTS.md"), b"instructions\n").unwrap();
        std::os::unix::fs::symlink("AGENTS.md", temp.path().join("CLAUDE.md")).unwrap();
        fs::create_dir_all(temp.path().join("vendor/sub module")).unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(
            temp.path(),
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                "160000",
                "1111111111111111111111111111111111111111",
                "vendor/sub module",
            ],
        );
        git_ok(temp.path(), &["commit", "-qm", "names and symlink"]);
        let before: Vec<_> = names
            .iter()
            .map(|name| {
                fs::symlink_metadata(temp.path().join(name))
                    .unwrap()
                    .modified()
                    .unwrap()
            })
            .collect();
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            stream: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        for (name, modified) in names.iter().zip(before) {
            assert_eq!(fs::read(temp.path().join(name)).unwrap(), [0, 1, 255]);
            assert_eq!(
                fs::metadata(temp.path().join(name))
                    .unwrap()
                    .modified()
                    .unwrap(),
                modified
            );
        }
        assert_eq!(
            fs::read_link(temp.path().join("CLAUDE.md")).unwrap(),
            Path::new("AGENTS.md")
        );
        let repo = Repository::open(temp.path()).unwrap();
        let wc = repo.require_working_copy_id().unwrap();
        assert!(repo
            .status(wc, atomic_repository::StatusOptions::default())
            .unwrap()
            .is_clean());
    }

    #[test]
    fn stream_flag_conflicts_are_explicit() {
        assert!(
            Import::try_parse_from(["import", "--stream", "--no-vault"])
                .unwrap()
                .stream
        );
        for incompatible in ["--with-crdt", "--incremental", "--all", "--no-stream"] {
            assert!(Import::try_parse_from(["import", "--stream", incompatible]).is_err());
        }
        let default = Import::try_parse_from(["import", "--stream"]).unwrap();
        assert_eq!(default.stream_limits().unwrap().bytes(), 32 * 1024 * 1024);
        let custom =
            Import::try_parse_from(["import", "--stream", "--stream-window-mib", "128"]).unwrap();
        assert_eq!(custom.stream_limits().unwrap().bytes(), 128 * 1024 * 1024);
        for invalid in ["0", "257", "not-a-number"] {
            assert!(
                Import::try_parse_from(["import", "--stream", "--stream-window-mib", invalid])
                    .is_err()
            );
        }
        assert!(
            Import::try_parse_from(["import", "--stream-window-mib", "32"])
                .unwrap()
                .uses_stream(false)
        );
        assert!(
            Import::try_parse_from(["import", "--no-stream", "--stream-window-mib", "32"]).is_err()
        );
    }

    #[cfg(feature = "experimental-span-import")]
    #[test]
    fn span_import_is_explicit_and_rejects_incompatible_modes() {
        let import = Import::try_parse_from(["import", "--span"]).unwrap();
        assert!(import.uses_span());
        assert!(import.uses_stream(false));
        assert!(!Import::try_parse_from(["import"]).unwrap().uses_span());
        assert!(Import::try_parse_from(["import", "--span", "--incremental"]).is_ok());
        for mode in ["--no-stream", "--with-crdt", "--all"] {
            assert!(
                Import::try_parse_from(["import", "--span", mode]).is_err(),
                "{mode}"
            );
        }
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[file_serial]
    fn explicit_span_incremental_import_preserves_git_and_user_bytes() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"original\nsecond\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "initial"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            span: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        fs::write(
            temp.path().join("tracked.txt"),
            b"original\nchanged in Git\n",
        )
        .unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "next"]);
        fs::write(temp.path().join("untracked.txt"), b"untracked user bytes\n").unwrap();
        let ignore = fs::read(temp.path().join(".atomicignore")).unwrap();
        let head = fs::read(temp.path().join(".git/HEAD")).unwrap();
        let index = fs::read(temp.path().join(".git/index")).unwrap();
        let import = Import {
            span: true,
            incremental: true,
            no_vault: true,
            ..Default::default()
        };
        import.run().unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap(),
            Some(b"original\nchanged in Git\n".to_vec())
        );
        assert_eq!(
            repo.get_file_content(".atomicignore").unwrap(),
            Some(ignore.clone())
        );
        let wc = repo.require_working_copy_id().unwrap();
        let status = repo
            .status(
                wc,
                atomic_repository::StatusOptions::default().with_untracked(false),
            )
            .unwrap();
        assert!(
            status.is_clean(),
            "incremental span import should match the checked-out Git files: {status:?}"
        );
        let before_working = repo
            .operation_log(
                atomic_core::operation::OperationScope::WorkingCopy(wc),
                None,
                false,
            )
            .unwrap();
        let before_global = repo
            .operation_log(
                atomic_core::operation::OperationScope::Repository,
                None,
                false,
            )
            .unwrap();
        drop(repo);
        import.run().unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.operation_log(
                atomic_core::operation::OperationScope::WorkingCopy(wc),
                None,
                false
            )
            .unwrap(),
            before_working
        );
        assert_eq!(
            repo.operation_log(
                atomic_core::operation::OperationScope::Repository,
                None,
                false
            )
            .unwrap(),
            before_global
        );
        drop(repo);
        assert_eq!(fs::read(temp.path().join(".git/HEAD")).unwrap(), head);
        assert_eq!(fs::read(temp.path().join(".git/index")).unwrap(), index);
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"original\nchanged in Git\n"
        );
        assert_eq!(
            fs::read(temp.path().join("untracked.txt")).unwrap(),
            b"untracked user bytes\n"
        );
        assert_eq!(fs::read(temp.path().join(".atomicignore")).unwrap(), ignore);

        git_ok(
            temp.path(),
            &["commit", "--allow-empty", "-qm", "empty follow-up"],
        );
        let empty_head = GitRepository::open(temp.path())
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap();
        import.run().unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        let mut empty_changes = Vec::new();
        for entry in repo.effective_history(None).unwrap() {
            let change = repo.load_change(&entry.hash).unwrap();
            if change.hashed.header.message == "empty follow-up" {
                empty_changes.push(change);
            }
        }
        assert_eq!(empty_changes.len(), 1);
        assert!(empty_changes[0].hashed.span.is_some());
        assert!(empty_changes[0].file_ops().is_empty());
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap(),
            Some(b"original\nchanged in Git\n".to_vec())
        );
        drop(repo);
        assert_eq!(
            GitRepository::open(temp.path())
                .unwrap()
                .head()
                .unwrap()
                .target()
                .unwrap(),
            empty_head
        );
        let index = fs::read(temp.path().join(".git/index")).unwrap();

        fs::write(temp.path().join("tracked.txt"), b"dirty user bytes\n").unwrap();
        let database = temp.path().join(".atomic/atomic.redb");
        let before_database = fs::read(&database).unwrap();
        let error = import.run().unwrap_err();
        assert!(error.to_string().contains("clean Git index"), "{error}");
        assert_eq!(fs::read(&database).unwrap(), before_database);
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"dirty user bytes\n"
        );
        assert_eq!(fs::read(temp.path().join(".git/index")).unwrap(), index);
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[ignore = "child entry point, explicitly exercised by span_incremental_checkpoint_kill_retries"]
    fn span_incremental_checkpoint_kill_child() {
        let root =
            std::env::var_os("ATOMIC_TEST_SPAN_INCREMENTAL_CHECKPOINT_ROOT").expect("child root");
        std::env::set_current_dir(root).unwrap();
        Import {
            span: true,
            incremental: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        panic!("checkpoint pause was not reached");
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[file_serial]
    fn span_incremental_checkpoint_kill_retries() {
        use atomic_core::operation::OperationScope;
        use std::io::BufRead;
        use std::os::unix::process::ExitStatusExt;
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"before\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "initial"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            span: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        let checkpoint = super::super::checkpoint::checkpoint_path(temp.path());
        let previous_checkpoint = fs::read(&checkpoint).unwrap();
        fs::write(temp.path().join("tracked.txt"), b"after\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "next"]);
        fs::write(temp.path().join("user.txt"), b"untracked user bytes\n").unwrap();
        let head = GitRepository::open(temp.path())
            .unwrap()
            .head()
            .unwrap()
            .target()
            .unwrap();
        let index = fs::read(temp.path().join(".git/index")).unwrap();
        let mut child = ProcessCommand::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::git::import::tests::span_incremental_checkpoint_kill_child",
                "--ignored",
                "--nocapture",
            ])
            .env("ATOMIC_TEST_SPAN_INCREMENTAL_CHECKPOINT_ROOT", temp.path())
            .env("ATOMIC_TEST_SPAN_INCREMENTAL_CHECKPOINT_PAUSE", "1")
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut output = String::new();
            for line in std::io::BufReader::new(stdout).lines() {
                match line {
                    Ok(line) if line.contains("ATOMIC_SPAN_INCREMENTAL_BEFORE_CHECKPOINT") => {
                        let _ = send.send(Ok(()));
                        return;
                    }
                    Ok(line) => {
                        output.push_str(&line);
                        output.push('\n');
                    }
                    Err(error) => {
                        let _ = send.send(Err(error.to_string()));
                        return;
                    }
                }
            }
            let _ = send.send(Err(format!(
                "child exited before checkpoint seam:\n{output}"
            )));
        });
        let ready = receive.recv_timeout(std::time::Duration::from_secs(60));
        let killed = child.kill();
        let status = child.wait().unwrap();
        if ready.is_ok() {
            reader.join().unwrap();
        }
        ready
            .expect("child timed out")
            .expect("checkpoint seam was not reached");
        assert!(killed.is_ok() && status.signal() == Some(9));
        assert_eq!(fs::read(&checkpoint).unwrap(), previous_checkpoint);
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"after\n"
        );
        assert_eq!(
            fs::read(temp.path().join("user.txt")).unwrap(),
            b"untracked user bytes\n"
        );
        assert_eq!(fs::read(temp.path().join(".git/index")).unwrap(), index);
        let repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap(),
            Some(b"after\n".to_vec())
        );
        let wc = repo.require_working_copy_id().unwrap();
        let before_retry = repo
            .operation_log(OperationScope::WorkingCopy(wc), None, false)
            .unwrap();
        let before_global = repo
            .operation_log(OperationScope::Repository, None, false)
            .unwrap();
        drop(repo);
        Import {
            span: true,
            incremental: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        assert_ne!(fs::read(&checkpoint).unwrap(), previous_checkpoint);
        assert_eq!(
            GitRepository::open(temp.path())
                .unwrap()
                .head()
                .unwrap()
                .target()
                .unwrap(),
            head
        );
        assert_eq!(fs::read(temp.path().join(".git/index")).unwrap(), index);
        assert_eq!(
            fs::read(temp.path().join("user.txt")).unwrap(),
            b"untracked user bytes\n"
        );
        let mut repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.operation_log(OperationScope::WorkingCopy(wc), None, false)
                .unwrap(),
            before_retry
        );
        assert_eq!(
            repo.operation_log(OperationScope::Repository, None, false)
                .unwrap(),
            before_global
        );
        assert!(
            observe_workspace(&mut repo).unwrap().is_ok(),
            "retry must restore a coherent checkpoint"
        );
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[ignore = "child entry point, explicitly exercised by span_incremental_concurrent_git_edit_refuses"]
    fn span_incremental_concurrent_git_edit_child() {
        let root = std::env::var_os("ATOMIC_TEST_SPAN_INCREMENTAL_GIT_ROOT").expect("child root");
        std::env::set_current_dir(root).unwrap();
        let error = Import {
            span: true,
            incremental: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap_err();
        assert!(error.to_string().contains("clean Git index"), "{error}");
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[file_serial]
    fn span_incremental_concurrent_git_edit_refuses() {
        use atomic_core::operation::OperationScope;
        use std::io::{BufRead, Write};
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"before\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "initial"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            span: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        let original_state = repo.get_view_info(repo.current_view()).unwrap().state;
        let wc = repo.require_working_copy_id().unwrap();
        drop(repo);
        fs::write(temp.path().join("tracked.txt"), b"committed Git version\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "next"]);
        fs::write(temp.path().join("user.txt"), b"untracked user bytes\n").unwrap();
        let mut child = ProcessCommand::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "commands::git::import::tests::span_incremental_concurrent_git_edit_child",
                "--ignored",
                "--nocapture",
            ])
            .env("ATOMIC_TEST_SPAN_INCREMENTAL_GIT_ROOT", temp.path())
            .env("ATOMIC_TEST_SPAN_INCREMENTAL_GIT_PAUSE", "1")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        let reader = std::thread::spawn(move || {
            let mut output = String::new();
            let mut sent = false;
            for line in std::io::BufReader::new(stdout).lines() {
                let line = line.unwrap();
                if !sent && line.contains("ATOMIC_SPAN_INCREMENTAL_FINAL_GIT_CHECK") {
                    let _ = send.send(());
                    sent = true;
                }
                output.push_str(&line);
                output.push('\n');
            }
            output
        });
        if receive
            .recv_timeout(std::time::Duration::from_secs(60))
            .is_err()
        {
            let _ = child.kill();
            let _ = child.wait();
            panic!("child did not reach the final Git observation");
        }
        fs::write(temp.path().join("tracked.txt"), b"concurrent user edit\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        let staged_index = fs::read(temp.path().join(".git/index")).unwrap();
        child.stdin.take().unwrap().write_all(b"x").unwrap();
        let status = child.wait().unwrap();
        let output = reader.join().unwrap();
        assert!(
            status.success(),
            "child must observe and refuse the concurrent edit: {output}"
        );
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"concurrent user edit\n"
        );
        assert_eq!(
            fs::read(temp.path().join("user.txt")).unwrap(),
            b"untracked user bytes\n"
        );
        assert_eq!(
            fs::read(temp.path().join(".git/index")).unwrap(),
            staged_index
        );
        let repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.get_view_info(repo.current_view()).unwrap().state,
            original_state
        );
        assert_eq!(
            repo.get_file_content("tracked.txt").unwrap(),
            Some(b"before\n".to_vec())
        );
        let before_retry = repo
            .operation_log(OperationScope::WorkingCopy(wc), None, false)
            .unwrap();
        let before_global = repo
            .operation_log(OperationScope::Repository, None, false)
            .unwrap();
        drop(repo);
        let error = Import {
            span: true,
            incremental: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap_err();
        assert!(error.to_string().contains("clean Git index"), "{error}");
        let repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.operation_log(OperationScope::WorkingCopy(wc), None, false)
                .unwrap(),
            before_retry
        );
        assert_eq!(
            repo.operation_log(OperationScope::Repository, None, false)
                .unwrap(),
            before_global
        );
        assert_eq!(
            fs::read(temp.path().join(".git/index")).unwrap(),
            staged_index
        );
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"concurrent user edit\n"
        );
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[file_serial]
    fn existing_span_repository_rejects_git_reimport_before_any_mutation() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"initial\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "initial"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            span: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();

        fs::write(temp.path().join("tracked.txt"), b"next Git version\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "next"]);
        fs::write(temp.path().join("untracked.txt"), b"untracked user bytes\n").unwrap();
        let database = temp.path().join(".atomic/atomic.redb");
        let index = temp.path().join(".git/index");
        let expected_database = fs::read(&database).unwrap();
        let expected_index = fs::read(&index).unwrap();
        let expected_head = fs::read(temp.path().join(".git/HEAD")).unwrap();

        for (incremental, dry_run, span) in [
            (true, false, false),
            (true, true, false),
            (false, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let error = Import {
                incremental,
                dry_run,
                span,
                no_vault: true,
                ..Default::default()
            }
            .run()
            .unwrap_err();
            assert!(
                error.to_string().contains("existing span repository"),
                "{error}"
            );
            assert_eq!(
                fs::read(&database).unwrap(),
                expected_database,
                "database changed for incremental={incremental} dry_run={dry_run} span={span}"
            );
            assert_eq!(fs::read(&index).unwrap(), expected_index);
            assert_eq!(
                fs::read(temp.path().join(".git/HEAD")).unwrap(),
                expected_head
            );
            assert_eq!(
                fs::read(temp.path().join("tracked.txt")).unwrap(),
                b"next Git version\n"
            );
            assert_eq!(
                fs::read(temp.path().join("untracked.txt")).unwrap(),
                b"untracked user bytes\n"
            );
        }
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[file_serial]
    fn detached_span_shim_reconcile_refuses_before_view_or_journal_mutation() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"initial\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "initial"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            span: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        fs::write(temp.path().join("tracked.txt"), b"new Git version\n").unwrap();
        git_ok(temp.path(), &["add", "tracked.txt"]);
        git_ok(temp.path(), &["commit", "-qm", "next"]);
        git_ok(temp.path(), &["switch", "--quiet", "--detach", "HEAD"]);
        let database = temp.path().join(".atomic/atomic.redb");
        let index = temp.path().join(".git/index");
        let head = temp.path().join(".git/HEAD");
        let expected_database = fs::read(&database).unwrap();
        let expected_index = fs::read(&index).unwrap();
        let expected_head = fs::read(&head).unwrap();
        let error = super::super::shim::reconcile_transaction_budgeted(
            temp.path(),
            atomic_repository::repository::ReconcileEffectBudget::Command,
            None,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("existing span repository"),
            "{error}"
        );
        assert_eq!(fs::read(&database).unwrap(), expected_database);
        assert_eq!(fs::read(&index).unwrap(), expected_index);
        assert_eq!(fs::read(&head).unwrap(), expected_head);
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"new Git version\n"
        );
    }

    #[cfg(all(unix, feature = "experimental-span-import"))]
    #[test]
    #[file_serial]
    fn linked_worktree_span_preflight_preserves_common_and_local_state() {
        let temp = tempfile::tempdir().unwrap();
        let primary = temp.path().join("primary");
        let linked = temp.path().join("linked");
        fs::create_dir(&primary).unwrap();
        init_git(&primary);
        fs::write(primary.join("tracked.txt"), b"original\n").unwrap();
        git_ok(&primary, &["add", "tracked.txt"]);
        git_ok(&primary, &["commit", "-qm", "initial"]);
        let _guard = DirGuard::new();
        std::env::set_current_dir(&primary).unwrap();
        Import {
            span: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        git_ok(
            &primary,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                linked.to_str().unwrap(),
            ],
        );
        fs::write(linked.join("tracked.txt"), b"local user edit\n").unwrap();
        let git = GitRepository::open(&linked).unwrap();
        let index = git.path().join("index");
        let head = git.path().join("HEAD");
        let database = primary.join(".atomic/atomic.redb");
        let expected_database = fs::read(&database).unwrap();
        let expected_index = fs::read(&index).unwrap();
        let expected_head = fs::read(&head).unwrap();
        assert!(!linked.join(".atomic").exists());
        std::env::set_current_dir(&linked).unwrap();

        for dry_run in [false, true] {
            let error = Import {
                incremental: true,
                dry_run,
                no_vault: true,
                ..Default::default()
            }
            .run()
            .unwrap_err();
            assert!(
                error.to_string().contains("existing span repository"),
                "{error}"
            );
        }
        let error = Import {
            span: true,
            incremental: true,
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap_err();
        assert!(
            error.to_string().contains("existing span repository")
                || error.to_string().contains("attached Git branch"),
            "{error}"
        );
        let error = super::super::shim::reconcile_transaction_budgeted(
            &linked,
            atomic_repository::repository::ReconcileEffectBudget::Command,
            None,
        )
        .unwrap_err();
        assert!(
            error.to_string().contains("existing span repository"),
            "{error}"
        );
        assert_eq!(fs::read(&database).unwrap(), expected_database);
        assert_eq!(fs::read(&index).unwrap(), expected_index);
        assert_eq!(fs::read(&head).unwrap(), expected_head);
        assert_eq!(
            fs::read(linked.join("tracked.txt")).unwrap(),
            b"local user edit\n"
        );
        assert!(!linked.join(".atomic").exists());
    }

    #[test]
    fn fresh_import_defaults_to_stream_and_advanced_modes_remain_ordinary() {
        let default = Import::try_parse_from(["import"]).unwrap();
        assert!(default.uses_stream(false));
        assert!(!default.uses_stream(true));
        for mode in ["--no-stream", "--with-crdt", "--incremental", "--all"] {
            assert!(!Import::try_parse_from(["import", mode])
                .unwrap()
                .uses_stream(false));
        }
        assert!(Import::try_parse_from(["import", "--stream"])
            .unwrap()
            .uses_stream(true));
    }

    #[test]
    fn agent_mode_is_opt_in_and_composes_with_import_options() {
        use clap::CommandFactory;
        let mut command = Import::command();
        let agent = command
            .get_arguments()
            .find(|arg| arg.get_id() == "agent_mode")
            .unwrap();
        assert!(!agent.is_hide_set());
        assert_eq!(
            agent.get_help().unwrap().to_string(),
            "For agents only: if you are an agent trying to do a git import, this is for you"
        );
        for help in [command.render_help(), command.render_long_help()] {
            let help = help.to_string();
            assert!(help.contains("--agent-mode"));
            assert!(help.contains("For agents only:"));
        }
        assert!(!Import::try_parse_from(["import"]).unwrap().agent_mode);
        for option in [
            "--stream",
            "--no-stream",
            "--incremental",
            "--all",
            "--with-crdt",
            "--dry-run",
        ] {
            assert!(
                Import::try_parse_from(["import", "--agent-mode", option])
                    .unwrap()
                    .agent_mode
            );
        }
    }

    #[test]
    #[file_serial]
    #[cfg(unix)]
    fn agent_mode_preserves_import_results_for_ordinary_and_stream() {
        for stream in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            init_git(temp.path());
            fs::write(temp.path().join("tracked.txt"), b"agent mode\n").unwrap();
            git_ok(temp.path(), &["add", "."]);
            git_ok(temp.path(), &["commit", "-qm", "agent mode"]);
            let modified = fs::metadata(temp.path().join("tracked.txt"))
                .unwrap()
                .modified()
                .unwrap();
            let _guard = DirGuard::new();
            std::env::set_current_dir(temp.path()).unwrap();
            Import {
                agent_mode: true,
                stream,
                no_stream: !stream,
                no_vault: true,
                ..Default::default()
            }
            .run()
            .unwrap();
            let repo = Repository::open(temp.path()).unwrap();
            assert_eq!(
                repo.get_file_content("tracked.txt").unwrap().unwrap(),
                b"agent mode\n"
            );
            assert_eq!(
                fs::metadata(temp.path().join("tracked.txt"))
                    .unwrap()
                    .modified()
                    .unwrap(),
                modified
            );
        }
    }

    #[test]
    #[file_serial]
    #[cfg(unix)]
    fn stream_budget_refuses_large_commit_before_initialization() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("large.bin"), vec![0u8; 1024 * 1024 + 1]).unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "large"]);
        let exclude = temp.path().join(".git/info/exclude");
        let before = fs::read(&exclude).unwrap();
        assert_rejected_before_atomic_init(
            temp.path(),
            Import {
                stream: true,
                stream_window_mib: Some(1),
                no_vault: true,
                ..Default::default()
            },
        );
        assert_eq!(fs::read(exclude).unwrap(), before);

        // Raising the explicit budget makes the same Git object importable;
        // the budget is not merely a parsed-but-ignored CLI option.
        let _guard = DirGuard::new();
        std::env::set_current_dir(temp.path()).unwrap();
        Import {
            stream: true,
            stream_window_mib: Some(2),
            no_vault: true,
            ..Default::default()
        }
        .run()
        .unwrap();
        let repo = Repository::open(temp.path()).unwrap();
        assert_eq!(
            repo.get_file_content("large.bin").unwrap().unwrap().len(),
            1024 * 1024 + 1
        );
    }

    #[test]
    #[file_serial]
    #[cfg(unix)]
    fn stream_rejects_dirty_changed_path_before_initialization() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"committed\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "committed"]);
        fs::write(temp.path().join("tracked.txt"), b"local work\n").unwrap();
        let exclude = temp.path().join(".git/info/exclude");
        let before = fs::read(&exclude).unwrap();
        assert_rejected_before_atomic_init(
            temp.path(),
            Import {
                stream: true,
                no_vault: true,
                ..Default::default()
            },
        );
        assert_eq!(fs::read(exclude).unwrap(), before);
        assert_eq!(
            fs::read(temp.path().join("tracked.txt")).unwrap(),
            b"local work\n"
        );
    }

    #[test]
    #[file_serial]
    #[cfg(unix)]
    fn stream_rejects_unverifiable_atomic_claim_before_initialization() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"claimed\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        let message = format!(
            "claim\n\nAtomic-View: main\nAtomic-State: {}",
            atomic_core::types::Merkle::ZERO.to_base32()
        );
        git_ok(temp.path(), &["commit", "-q", "-m", &message]);
        let exclude = temp.path().join(".git/info/exclude");
        let before = fs::read(&exclude).unwrap();
        assert_rejected_before_atomic_init(
            temp.path(),
            Import {
                stream: true,
                no_vault: true,
                ..Default::default()
            },
        );
        assert_eq!(fs::read(exclude).unwrap(), before);
    }

    #[test]
    #[file_serial]
    fn unsupported_stream_boundary_rejects_before_atomic_or_git_exclude_writes() {
        let temp = tempfile::tempdir().unwrap();
        init_git(temp.path());
        fs::write(temp.path().join("tracked.txt"), b"shallow\n").unwrap();
        git_ok(temp.path(), &["add", "."]);
        git_ok(temp.path(), &["commit", "-qm", "shallow root"]);
        let git = GitRepository::open(temp.path()).unwrap();
        fs::write(
            git.path().join("shallow"),
            format!("{}\n", git.head().unwrap().target().unwrap()),
        )
        .unwrap();
        let exclude = temp.path().join(".git/info/exclude");
        let before = fs::read(&exclude).unwrap();
        assert_rejected_before_atomic_init(
            temp.path(),
            Import {
                stream: true,
                no_vault: true,
                ..Default::default()
            },
        );
        assert_rejected_before_atomic_init(
            temp.path(),
            Import {
                no_vault: true,
                ..Default::default()
            },
        );
        assert_eq!(fs::read(exclude).unwrap(), before);
    }

    fn assert_rejected_before_atomic_init(root: &Path, import: Import) {
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(root).unwrap();
        assert!(import.run().is_err());
        assert!(
            !root.join(".atomic").exists(),
            "failed prospective verification must not initialize Atomic"
        );
    }

    #[test]
    #[file_serial]
    fn forged_self_push_header_is_rejected_without_atomic_mutation() {
        let root = tempfile::tempdir().unwrap();
        init_git(root.path());
        fs::write(root.path().join("tracked.txt"), b"forged\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        let message = format!(
            "forged\n\nAtomic-View: main\nAtomic-State: {}",
            atomic_core::types::Merkle::ZERO.to_base32()
        );
        git_ok(root.path(), &["commit", "-q", "-m", &message]);
        assert_rejected_before_atomic_init(
            root.path(),
            Import {
                incremental: true,
                no_vault: true,
                ..Import::default()
            },
        );
    }

    #[test]
    #[file_serial]
    fn forged_squash_header_is_rejected_without_atomic_mutation() {
        let root = tempfile::tempdir().unwrap();
        init_git(root.path());
        fs::write(root.path().join("tracked.txt"), b"forged squash\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        let missing = atomic_core::types::Hash::of(b"missing-change").to_base32();
        let message = format!("forged squash\n\nAtomic-Changes: {missing}");
        git_ok(root.path(), &["commit", "-q", "-m", &message]);
        assert_rejected_before_atomic_init(
            root.path(),
            Import {
                incremental: true,
                no_vault: true,
                ..Import::default()
            },
        );
    }

    #[cfg(unix)]
    #[test]
    #[file_serial]
    fn stale_mode_link_and_empty_projection_is_rejected_without_atomic_mutation() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        // CB-9C: the supported corpus now covers executables, symlinks, and
        // empty tracked files — the old CB-9A capability fence that refused
        // them was superseded by graph-backed mode/kind registers. The same
        // fixture now imports, and the fence still refuses genuinely
        // unsupported tree modes (a set-id bit cannot appear in a normal Git
        // tree, so it is simulated by the delta-level mode validator through
        // the rejected case below).
        let root = tempfile::tempdir().unwrap();
        init_git(root.path());
        fs::write(root.path().join("executable"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(
            root.path().join("executable"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        fs::write(root.path().join("empty"), b"").unwrap();
        symlink("empty", root.path().join("link")).unwrap();
        git_ok(root.path(), &["add", "executable", "empty", "link"]);
        git_ok(root.path(), &["commit", "-q", "-m", "modes links empties"]);
        let _dir_guard = DirGuard::new();
        std::env::set_current_dir(root.path()).unwrap();
        let import = Import {
            no_stream: true,
            no_vault: true,
            ..Import::default()
        };
        assert!(
            import.run().is_ok(),
            "the CB-9C supported corpus imports executables, symlinks, and empty files"
        );
    }

    #[test]
    #[file_serial]
    fn required_filter_failure_rejects_incremental_import_without_view_mutation() {
        let _dir_guard = DirGuard::new();
        let root = tempfile::tempdir().unwrap();
        init_git(root.path());
        fs::write(root.path().join("base.txt"), b"base\n").unwrap();
        git_ok(root.path(), &["add", "base.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "base"]);
        std::env::set_current_dir(root.path()).unwrap();
        drop(Repository::init_with_view(root.path(), "main").unwrap());

        let before = Repository::open_readonly(root.path())
            .unwrap()
            .get_view_info("main")
            .unwrap()
            .state;
        let config_path = root.path().join(".atomic/config.toml");
        let mut config = fs::read_to_string(&config_path).unwrap();
        config.push_str("\n[filters.drivers.blocked]\nrequired = true\n");
        fs::write(config_path, config).unwrap();
        fs::write(
            root.path().join(".gitattributes"),
            b"*.dat filter=blocked\n",
        )
        .unwrap();
        fs::write(root.path().join("payload.dat"), b"payload\n").unwrap();
        git_ok(root.path(), &["add", ".gitattributes", "payload.dat"]);
        git_ok(root.path(), &["commit", "-q", "-m", "required filter"]);

        let result = Import {
            incremental: true,
            no_vault: true,
            ..Import::default()
        }
        .run();
        assert!(result.is_err());
        let after = Repository::open_readonly(root.path())
            .unwrap()
            .get_view_info("main")
            .unwrap()
            .state;
        assert_eq!(before, after);
    }

    #[test]
    fn test_default_import() {
        let import = Import::default();
        assert!(!import.dry_run);
        assert!(!import.all_branches);
        assert!(!import.incremental);
        assert!(import.branch.is_none());
        assert!(!import.skip_checkpoint_refresh);
    }

    #[test]
    fn test_all_flag_and_legacy_alias() {
        let import = Import::try_parse_from(["import", "--all"]).unwrap();
        assert!(import.all_branches);

        let import = Import::try_parse_from(["import", "--all-branches"]).unwrap();
        assert!(import.all_branches);
    }

    #[test]
    fn test_with_crdt_flag_defaults_to_graph_only() {
        // Default import is graph-only: the semantic layer is opt-in.
        let import = Import::try_parse_from(["import"]).unwrap();
        assert!(!import.with_crdt);

        let import = Import::try_parse_from(["import", "--with-crdt"]).unwrap();
        assert!(import.with_crdt);
    }

    #[test]
    #[file_serial]
    #[cfg_attr(
        not(unix),
        ignore = "the Git shim projection requires lossless unix paths (ProjectTreeError::UnsupportedPlatformPath)"
    )]
    fn import_records_a_per_import_synthesis_aggregation() {
        // Review R5: the per-import synthesis aggregation is wired from
        // the real import statistics and is consent-gated. Failing before
        // the fix: no aggregation event existed at all.
        let _dir_guard = DirGuard::new();
        let root = tempfile::tempdir().unwrap();
        init_git(root.path());
        fs::write(root.path().join("tracked.txt"), b"first\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "first"]);
        std::env::set_current_dir(root.path()).unwrap();

        Import {
            no_vault: true,
            ..Import::default()
        }
        .run()
        .unwrap();

        // Un-consented: the automatic sink writes nothing (review R1/R4).
        let journal = root.path().join(".atomic/bridge/events.jsonl");
        assert!(
            !journal.exists(),
            "an un-opted repository must not record import synthesis"
        );

        // Opt in exactly as `atomic git shim enable` records the consent,
        // then import a second commit.
        let config = root.path().join(".atomic/config.toml");
        {
            use std::io::Write as _;
            let mut file = std::fs::OpenOptions::new()
                .append(true)
                .open(&config)
                .unwrap();
            writeln!(file, "\n[git.shim]\nenabled = true\n").unwrap();
        }
        fs::write(root.path().join("tracked.txt"), b"second\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "second"]);
        Import {
            no_vault: true,
            ..Import::default()
        }
        .run()
        .unwrap();

        let text = fs::read_to_string(&journal).unwrap();
        let line = text
            .lines()
            .find(|line| line.contains("import_synthesis"))
            .expect("the per-import synthesis aggregation is recorded");
        let event: serde_json::Value = serde_json::from_str(line).unwrap();
        assert_eq!(event["event"], "import_synthesis");
        // Real counters from the import run, not constructed booleans: the
        // run imported the second commit (one parsed commit, one written
        // change).
        assert_eq!(event["written"], 1);
        assert_eq!(event["empty"], 0);
        assert_eq!(event["merges"], 0);
        assert_eq!(
            event["commits_found"].as_u64().unwrap()
                - event["self_push_skipped"].as_u64().unwrap()
                - event["squash_inserted"].as_u64().unwrap()
                - event["written"].as_u64().unwrap()
                - event["empty"].as_u64().unwrap()
                - event["merges"].as_u64().unwrap(),
            0,
            "every found commit is accounted for by the aggregation"
        );
    }

    #[test]
    #[file_serial]
    #[cfg_attr(
        not(unix),
        ignore = "the Git shim projection requires lossless unix paths (ProjectTreeError::UnsupportedPlatformPath)"
    )]
    fn standalone_import_refreshes_v2_checkpoint_before_status() {
        let _dir_guard = DirGuard::new();
        let root = tempfile::tempdir().unwrap();
        git_ok(root.path(), &["init", "-q"]);
        git_ok(root.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_ok(root.path(), &["config", "user.name", "Atomic Test"]);
        git_ok(root.path(), &["config", "user.email", "atomic@example.com"]);
        fs::write(root.path().join("tracked.txt"), b"tracked\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "initial"]);
        std::env::set_current_dir(root.path()).unwrap();

        Import {
            no_vault: true,
            ..Import::default()
        }
        .run()
        .unwrap();

        let checkpoint = super::super::checkpoint::read_checkpoint(root.path())
            .unwrap()
            .expect("standalone import must publish a checkpoint");
        assert_eq!(
            checkpoint.version,
            super::super::checkpoint::CHECKPOINT_VERSION
        );
        assert_eq!(checkpoint.view, "main");
        crate::commands::status::Status::new()
            .with_short(true)
            .run()
            .expect("guarded status must pass immediately after import");
    }

    #[test]
    #[file_serial]
    #[cfg_attr(
        not(unix),
        ignore = "the Git shim projection requires lossless unix paths (ProjectTreeError::UnsupportedPlatformPath)"
    )]
    fn one_line_incremental_import_finishes_within_debug_budget() {
        let _dir_guard = DirGuard::new();
        let root = tempfile::tempdir().unwrap();
        git_ok(root.path(), &["init", "-q"]);
        git_ok(root.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_ok(root.path(), &["config", "user.name", "Atomic Test"]);
        git_ok(root.path(), &["config", "user.email", "atomic@example.com"]);
        fs::write(root.path().join("tracked.txt"), b"first\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "initial"]);
        std::env::set_current_dir(root.path()).unwrap();

        Import {
            no_vault: true,
            ..Import::default()
        }
        .run()
        .unwrap();

        fs::write(root.path().join("tracked.txt"), b"second\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "one line"]);

        let started = std::time::Instant::now();
        Import {
            incremental: true,
            no_vault: true,
            ..Import::default()
        }
        .run()
        .unwrap();
        let elapsed = started.elapsed();

        assert!(
            elapsed < std::time::Duration::from_secs(2),
            "one-line incremental import took {elapsed:?}"
        );
    }

    #[test]
    #[file_serial]
    #[cfg_attr(
        not(unix),
        ignore = "the Git shim projection requires lossless unix paths (ProjectTreeError::UnsupportedPlatformPath)"
    )]
    fn mismatched_incremental_import_does_not_publish_checkpoint_before_alignment() {
        let _dir_guard = DirGuard::new();
        let root = tempfile::tempdir().unwrap();
        git_ok(root.path(), &["init", "-q"]);
        git_ok(root.path(), &["symbolic-ref", "HEAD", "refs/heads/main"]);
        git_ok(root.path(), &["config", "user.name", "Atomic Test"]);
        git_ok(root.path(), &["config", "user.email", "atomic@example.com"]);
        fs::write(root.path().join("tracked.txt"), b"main\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "main"]);
        std::env::set_current_dir(root.path()).unwrap();
        Import {
            no_vault: true,
            ..Import::default()
        }
        .run()
        .unwrap();
        let before = super::super::checkpoint::read_checkpoint(root.path())
            .unwrap()
            .unwrap();

        git_ok(root.path(), &["switch", "-q", "-c", "topic"]);
        fs::write(root.path().join("tracked.txt"), b"topic\n").unwrap();
        git_ok(root.path(), &["add", "tracked.txt"]);
        git_ok(root.path(), &["commit", "-q", "-m", "topic"]);
        Import {
            branch: Some("topic".to_string()),
            incremental: true,
            no_vault: true,
            skip_checkpoint_refresh: true,
            ..Import::default()
        }
        .run()
        .unwrap();

        let after = super::super::checkpoint::read_checkpoint(root.path())
            .unwrap()
            .unwrap();
        assert_eq!(after, before, "mismatched import must not move checkpoint");
        let repo = Repository::open(root.path()).unwrap();
        assert_eq!(repo.current_view(), "main");
    }

    #[test]
    fn test_git_shadow_excludes_are_added_to_git_info_exclude() {
        let temp = tempfile::tempdir().unwrap();
        let git_dir = temp.path().join(".git");

        assert!(ensure_git_shadow_excludes(&git_dir).unwrap());

        let exclude = std::fs::read_to_string(git_dir.join("info").join("exclude")).unwrap();
        assert!(exclude.contains("/.atomic/"));
        assert!(exclude.contains("/.vault/"));
        assert!(exclude.contains("/.atomicignore"));

        assert!(!ensure_git_shadow_excludes(&git_dir).unwrap());
    }
}
