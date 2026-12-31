//! Command module for the Atomic CLI.
//!
//! This module provides the infrastructure for implementing CLI commands,
//! including the [`Command`] trait that all commands implement, and shared
//! utilities for common operations like finding repositories and formatting
//! output.
//!
//! # Architecture
//!
//! Each command is implemented in its own submodule and implements the
//! [`Command`] trait. The main entry point dispatches to the appropriate
//! command based on CLI arguments.
//!
//! ```text
//! ┌─────────────────────────────────────────────────────────────────────┐
//! │                           commands/                                  │
//! │  ┌─────────┐  ┌─────────┐  ┌─────────┐  ┌─────────┐  ┌─────────┐   │
//! │  │  init   │  │ status  │  │   add   │  │ record  │  │   log   │   │
//! │  └────┬────┘  └────┬────┘  └────┬────┘  └────┬────┘  └────┬────┘   │
//! │       │            │            │            │            │        │
//! │       └────────────┴────────────┼────────────┴────────────┘        │
//! │                                 │                                   │
//! │                          ┌──────┴──────┐                           │
//! │                          │   Command   │                           │
//! │                          │    trait    │                           │
//! │                          └─────────────┘                           │
//! └─────────────────────────────────────────────────────────────────────┘
//! ```
//!
//! # Example
//!
//! ```rust,ignore
//! use atomic::commands::{Command, find_repository_root};
//! use atomic::error::CliResult;
//!
//! struct MyCommand {
//!     // command-specific fields
//! }
//!
//! impl Command for MyCommand {
//!     fn run(&self) -> CliResult<()> {
//!         let repo_root = find_repository_root()?;
//!         // ... perform command logic ...
//!         Ok(())
//!     }
//! }
//! ```
//!
//! # Shared Utilities
//!
//! The module provides several utility functions that commands commonly need:
//!
//! - [`find_repository_root`]: Find the `.atomic` directory by searching upward
//! - [`open_repository`]: Open a repository at a given path
//! - [`format_hash`]: Format a hash for display (with optional truncation)
//! - [`format_timestamp`]: Format a timestamp for human-readable display
//! - [`require_repository`]: Open repo or return user-friendly error

use std::path::{Path, PathBuf};

use dirs::home_dir;

use atomic_core::types::{Base32, Hash};
use atomic_repository::{Repository, SANDBOX_POINTER};
use chrono::{DateTime, Local, Utc};

use crate::error::{CliError, CliResult};

// Command Submodules

// Phase 2: Core Local Commands
pub mod add;
pub mod auth;
pub mod change;
pub mod compact;
pub mod complete;
pub mod completions;
pub mod conflicts;
pub mod diagnostics;
pub mod diff;
pub mod doctor;
pub mod init;
pub mod insert;
pub mod intent;
pub mod log;
pub mod memory;
pub mod mv;
pub mod op;
pub mod provenance;
pub mod record;
pub mod remove;
pub mod repo;
pub mod restore;
pub mod review;
pub mod revise;
pub(crate) mod rpc;
pub mod sandbox;
pub mod session;
mod signing;
pub mod split;
pub mod stage;
pub mod stash;
pub mod status;
pub mod status_git;
pub mod tag;
pub mod triage;
pub mod unrecord;
pub mod update;
pub mod vault;
pub mod view;

// Phase 6: Agent Integration
pub mod agent;

// Phase 3: Remote Commands
pub mod blame;
pub mod clone;
pub mod pull;
pub mod push;
pub mod remote;
pub mod server;
pub mod sidecars;

// Phase 4: Identity Management
pub mod identity;

// Git Interoperability
pub mod git;

// Knowledge graph query (top-level command)
pub mod query;

// Storage management commands (always available)
pub mod client;
pub mod hook;
pub mod project;
pub mod workspace;
pub(crate) mod workspace_txn;

// Team collaboration commands (feature-gated)
#[cfg(feature = "teams")]
pub mod org;
#[cfg(feature = "teams")]
pub mod team;

// Re-export command structs for convenience
pub use add::Add;
pub use agent::Agent;
pub use auth::AuthCmd;
pub use blame::Blame;
pub use change::ChangeCmd;
pub use clone::Clone;
pub use compact::Compact;
pub use completions::Completions;
pub use conflicts::Conflicts;
pub use diagnostics::Diagnostics;
pub use diff::Diff;
pub use doctor::Doctor;
pub use git::Git;
pub use hook::HookCmd;
pub use identity::Identity;
pub use init::Init;
pub use insert::Insert;
pub use intent::Intent;
pub use log::Log;
pub use memory::Memory;
pub use mv::Move;
pub use op::Op;
pub use project::ProjectCmd;
pub use provenance::Provenance;
pub use pull::Pull;
pub use push::Push;
pub use query::Query;
pub use record::Record;
pub use remote::Remote;
pub use remove::Remove;
pub use repo::Repo;
pub use restore::Restore;
pub use review::Review;
pub use revise::Revise;
pub use sandbox::Sandbox;
pub use server::ServerCmd;
pub use session::Session;
pub use split::Split;
pub use stage::{Stage, Unstage};
pub use stash::Stash;
pub use status::Status;
pub use tag::Tag;
pub use triage::Triage;
pub use unrecord::Unrecord;
pub use update::Update;
pub use vault::Vault;
pub use view::View;
pub use workspace::WorkspaceCmd;

#[cfg(feature = "teams")]
pub use org::OrgCmd;
#[cfg(feature = "teams")]
pub use team::TeamCmd;

// Command Trait

/// Trait that all CLI commands must implement.
///
/// This trait provides a uniform interface for executing commands,
/// enabling consistent error handling and testing across all commands.
///
/// # Implementing Commands
///
/// Each command should:
/// 1. Parse and validate its arguments in the struct fields
/// 2. Implement `run()` to perform the actual operation
/// 3. Return appropriate errors using [`CliError`]
///
/// # Example
///
/// ```rust,ignore
/// use atomic::commands::Command;
/// use atomic::error::CliResult;
///
/// #[derive(clap::Parser)]
/// pub struct MyCommand {
///     #[arg(short, long)]
///     verbose: bool,
/// }
///
/// impl Command for MyCommand {
///     fn run(&self) -> CliResult<()> {
///         if self.verbose {
///             println!("Running in verbose mode");
///         }
///         // ... perform command ...
///         Ok(())
///     }
/// }
/// ```
pub trait Command {
    /// Execute the command.
    ///
    /// This method performs the main logic of the command. It should:
    /// - Validate any preconditions
    /// - Perform the requested operation
    /// - Print appropriate output to the user
    /// - Return errors using [`CliError`] for consistent error handling
    ///
    /// # Errors
    ///
    /// Returns a [`CliError`] if the command fails for any reason.
    /// The error should be as specific as possible to help users
    /// understand what went wrong and how to fix it.
    fn run(&self) -> CliResult<()>;
}

// Repository Discovery

/// The name of the Atomic directory.
pub const DOT_DIR: &str = ".atomic";

/// Find the repository root by searching upward from the current directory.
///
/// This function starts at the current working directory and walks up
/// the directory tree looking for `.atomic/atomic.redb`, legacy `pristine.redb`,
/// or a sandbox pointer. This allows commands to work from any subdirectory within a
/// repository without mistaking global configuration for a repository.
///
/// # Returns
///
/// The path to the repository root (the directory containing `.atomic`).
///
/// # Errors
///
/// Returns [`CliError::RepositoryNotFound`] if no repository
/// is found before reaching the filesystem root.
///
/// # Example
///
/// ```rust,ignore
/// let repo_root = find_repository_root()?;
/// println!("Repository found at: {}", repo_root.display());
/// ```
pub fn find_repository_root() -> CliResult<PathBuf> {
    let cwd = std::env::current_dir().map_err(CliError::Io)?;
    find_repository_root_from(&cwd)
}

/// Find the repository root starting from a specific path.
///
/// Like [`find_repository_root`], but starts from the given path instead
/// of the current working directory.
///
/// # Arguments
///
/// * `start_path` - The path to start searching from
///
/// # Returns
///
/// The path to the repository root.
///
/// # Errors
///
/// Returns [`CliError::RepositoryNotFound`] if no repository is found.
///
/// # Example
///
/// ```rust,ignore
/// let repo_root = find_repository_root_from("/home/user/project/src")?;
/// ```
pub fn find_repository_root_from(start_path: &Path) -> CliResult<PathBuf> {
    let mut current = start_path.to_path_buf();

    // Canonicalize if possible to handle symlinks correctly
    if let Ok(canonical) = current.canonicalize() {
        current = canonical;
    }

    // Never walk above $HOME: ~/.atomic holds global configuration (identity,
    // config.toml, logs) but no repository database, so treating it as a
    // search boundary prevents `atomic status`/`record`/etc. from silently
    // failing when run in the home directory, and keeps home from being
    // mistaken for a repo root.
    let home = home_dir();

    loop {
        let dot_dir = current.join(DOT_DIR);
        // A bare `.atomic/` may hold global configuration (e.g. ~/.atomic),
        // not a repository. Require the repository's graph database too.
        if dot_dir.is_dir() && atomic_repository::has_database(&dot_dir) {
            return Ok(current);
        }

        // A sandbox working tree has no `.atomic/` of its own — it carries a
        // pointer to the canonical graph. Treat the sandbox root as a valid
        // repository root; `Repository::open*` resolves the pointer.
        if current.join(SANDBOX_POINTER).is_file() {
            return Ok(current);
        }

        // CB-13D ::24 R1/R5: a LINKED worktree also has no local `.atomic/`
        // — its `.git` pointer resolves to the common repository's `.atomic`.
        // The repository layer's layout detection is authoritative here; a
        // plain `git worktree` used to fall through to "not a repository".
        if current.join(".git").is_file() {
            if let Ok(Some(root)) = atomic_repository::detect_repository_root(&current) {
                return Ok(root);
            }
        }

        // Stop at $HOME rather than walking into / — home is not a repo.
        if home.as_ref().is_some_and(|h| current == *h) {
            return Err(CliError::RepositoryNotFound {
                searched_path: start_path.to_path_buf(),
            });
        }

        // Move to parent directory
        if !current.pop() {
            // Reached the root without finding a repository
            return Err(CliError::RepositoryNotFound {
                searched_path: start_path.to_path_buf(),
            });
        }
    }
}

/// Open a repository, optionally at a specific path.
///
/// If `path` is provided, opens the repository at that path.
/// If `path` is `None`, searches upward from the current directory.
///
/// # Arguments
///
/// * `path` - Optional path to the repository
///
/// # Returns
///
/// An open [`Repository`] handle.
///
/// # Errors
///
/// Returns an error if no repository is found or if the repository
/// cannot be opened.
///
/// # Example
///
/// ```rust,ignore
/// // Open from current directory
/// let repo = open_repository(None)?;
///
/// // Open from specific path
/// let repo = open_repository(Some(Path::new("/home/user/project")))?;
/// ```
pub fn open_repository(path: Option<&Path>) -> CliResult<Repository> {
    let repo_path = match path {
        Some(p) => find_repository_root_from(p)?,
        None => find_repository_root()?,
    };

    Repository::open(&repo_path).map_err(CliError::from)
}

/// Open a repository without migration, recovery, or table-initialization writes.
pub fn open_repository_readonly(path: Option<&Path>) -> CliResult<Repository> {
    let repo_path = match path {
        Some(path) if path.join(DOT_DIR).is_dir() => path.to_path_buf(),
        Some(path) => find_repository_root_from(path)?,
        None => find_repository_root()?,
    };
    Repository::open_readonly(&repo_path).map_err(CliError::from)
}

/// Acquire a read-only repository for a CLI query, allowing short-lived writers
/// (such as Stop checkpoint publication) to finish first. Only typed database
/// contention is retried, for at most ten seconds; all other errors propagate
/// immediately. Callers must not already hold a writable repository handle.
///
/// Keep this policy at the CLI boundary: library callers may require immediate
/// failure or supply their own deadline to `Repository::open_readonly_wait`.
pub(crate) fn open_readonly_repository(
    path: impl AsRef<Path>,
) -> Result<Repository, atomic_repository::RepositoryError> {
    Repository::open_readonly_wait(path, std::time::Duration::from_secs(10))
}

/// Open the repository at `root` for a command that writes to the vault,
/// creating the vault when it does not exist yet.
///
/// Vault *writes* — `goal start/stop/resume`, `materialize`, `sync`,
/// `intent new/update/delete/link/attest`, `memory new/write/attest` — open
/// through this helper so a repository created without a vault
/// (`atomic init --no-vault`, or one that never ran `atomic vault init`) works
/// on first use instead of failing with "Vault not initialized". `vault kind init`
/// and `vault new` call [`ensure_vault_exists`] themselves, once past their checks.
///
/// Read-only commands deliberately do NOT use this helper: they open with
/// [`open_readonly_repository`], so a read never mutates a checkout — an
/// uninitialized vault reads as empty/not-found, and the first write
/// initializes it.
///
/// The initialization is [`Repository::ensure_vault`], the same idempotent
/// path `atomic vault init` uses. It runs at most once: an existing vault is
/// never re-initialized.
pub fn open_repository_with_vault(root: &Path) -> CliResult<Repository> {
    let repo = Repository::open(root).map_err(CliError::from)?;
    ensure_vault_exists(&repo)?;
    Ok(repo)
}

/// One-time implicit vault initialization, announced on stderr so `--json`
/// output stays parseable.
pub(crate) fn ensure_vault_exists(repo: &Repository) -> CliResult<()> {
    if repo.ensure_vault().map_err(CliError::from)? {
        eprintln!("Initialized vault at {}", repo.vault_dir().display());
    }
    Ok(())
}

/// Open a repository or return a user-friendly error.
///
/// This is a convenience wrapper around [`open_repository`] that provides
/// more context in error messages, making it clearer what the user should do.
///
/// # Arguments
///
/// * `path` - Optional path to the repository
///
/// # Returns
///
/// An open [`Repository`] handle.
///
/// # Errors
///
/// Returns a [`CliError`] with helpful suggestions if the repository
/// cannot be found or opened.
pub fn require_repository(path: Option<&Path>) -> CliResult<Repository> {
    open_repository(path)
}

/// Open a repository strictly read-only or return a user-friendly error.
pub fn require_repository_readonly(path: Option<&Path>) -> CliResult<Repository> {
    open_repository_readonly(path)
}

/// Open a repository for native-index checking without implicit migration.
pub fn require_repository_for_native_check(path: Option<&Path>) -> CliResult<Repository> {
    let repo_path = match path {
        Some(path) if path.join(DOT_DIR).is_dir() => path.to_path_buf(),
        Some(path) => find_repository_root_from(path)?,
        None => find_repository_root()?,
    };
    Repository::open_readonly_for_native_repair(repo_path).map_err(CliError::from)
}

/// Open a repository for explicit native-index repair without implicit migration.
pub fn require_repository_for_native_repair(path: Option<&Path>) -> CliResult<Repository> {
    let repo_path = match path {
        Some(path) if path.join(DOT_DIR).is_dir() => path.to_path_buf(),
        Some(path) => find_repository_root_from(path)?,
        None => find_repository_root()?,
    };
    Repository::open_for_native_repair(repo_path).map_err(CliError::from)
}

// Formatting Utilities

/// Default number of characters to show for truncated hashes.
pub const DEFAULT_HASH_LENGTH: usize = 12;

/// Format a hash for display.
///
/// By default, hashes are truncated to [`DEFAULT_HASH_LENGTH`] characters
/// for readability. Use `full = true` to show the complete hash.
///
/// # Arguments
///
/// * `hash` - The hash to format
/// * `full` - Whether to show the full hash or truncate it
///
/// # Returns
///
/// A formatted string representation of the hash.
///
/// # Example
///
/// ```rust,ignore
/// let hash = Hash::from_base32(b"ABCDEFGHIJKLMNOP").unwrap();
///
/// // Truncated (default)
/// println!("{}", format_hash(&hash, false)); // "ABCDEFGHIJKL"
///
/// // Full
/// println!("{}", format_hash(&hash, true));  // "ABCDEFGHIJKLMNOP"
/// ```
pub fn format_hash(hash: &Hash, full: bool) -> String {
    let base32 = hash.to_base32();
    if full || base32.len() <= DEFAULT_HASH_LENGTH {
        base32
    } else {
        base32[..DEFAULT_HASH_LENGTH].to_string()
    }
}

/// Format a hash for display with custom length.
///
/// Like [`format_hash`], but allows specifying the truncation length.
///
/// # Arguments
///
/// * `hash` - The hash to format
/// * `length` - Maximum characters to show (0 means no truncation)
///
/// # Returns
///
/// A formatted string representation of the hash.
pub fn format_hash_with_length(hash: &Hash, length: usize) -> String {
    let base32 = hash.to_base32();
    if length == 0 || base32.len() <= length {
        base32
    } else {
        base32[..length].to_string()
    }
}

/// Format a timestamp for display.
///
/// Converts a UTC timestamp to local time and formats it in a
/// human-readable format.
///
/// # Arguments
///
/// * `timestamp` - The UTC timestamp to format
///
/// # Returns
///
/// A human-readable string representation of the timestamp.
///
/// # Example
///
/// ```rust,ignore
/// let ts = Utc::now();
/// println!("Created: {}", format_timestamp(&ts));
/// // Output: "Created: 2024-01-15 10:30:45"
/// ```
pub fn format_timestamp(timestamp: &DateTime<Utc>) -> String {
    let local: DateTime<Local> = timestamp.with_timezone(&Local);
    local.format("%Y-%m-%d %H:%M:%S").to_string()
}

/// Format a timestamp in a relative format (e.g., "2 hours ago").
///
/// This provides a more conversational representation of time that's
/// easier to understand at a glance.
///
/// # Arguments
///
/// * `timestamp` - The UTC timestamp to format
///
/// # Returns
///
/// A relative time string.
///
/// # Example
///
/// ```rust,ignore
/// let ts = Utc::now() - chrono::Duration::hours(2);
/// println!("{}", format_timestamp_relative(&ts));
/// // Output: "2 hours ago"
/// ```
pub fn format_timestamp_relative(timestamp: &DateTime<Utc>) -> String {
    let now = Utc::now();
    let duration = now.signed_duration_since(*timestamp);

    if duration.num_seconds() < 60 {
        "just now".to_string()
    } else if duration.num_minutes() < 60 {
        let mins = duration.num_minutes();
        if mins == 1 {
            "1 minute ago".to_string()
        } else {
            format!("{} minutes ago", mins)
        }
    } else if duration.num_hours() < 24 {
        let hours = duration.num_hours();
        if hours == 1 {
            "1 hour ago".to_string()
        } else {
            format!("{} hours ago", hours)
        }
    } else if duration.num_days() < 7 {
        let days = duration.num_days();
        if days == 1 {
            "yesterday".to_string()
        } else {
            format!("{} days ago", days)
        }
    } else if duration.num_weeks() < 4 {
        let weeks = duration.num_weeks();
        if weeks == 1 {
            "1 week ago".to_string()
        } else {
            format!("{} weeks ago", weeks)
        }
    } else {
        // For older dates, use absolute format
        format_timestamp(timestamp)
    }
}

/// Format a byte size in human-readable form.
///
/// Automatically selects the appropriate unit (bytes, KiB, MiB, GiB).
///
/// # Arguments
///
/// * `bytes` - The size in bytes
///
/// # Returns
///
/// A formatted string like "1.5 MiB" or "42 bytes".
///
/// # Example
///
/// ```rust,ignore
/// assert_eq!(format_size(1024), "1.0 KiB");
/// assert_eq!(format_size(42), "42 bytes");
/// ```
pub fn format_size(bytes: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * 1024 * 1024;

    if bytes >= GIB {
        format!("{:.1} GiB", bytes as f64 / GIB as f64)
    } else if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{} B", bytes)
    }
}

/// Format a count with singular/plural label.
///
/// # Arguments
///
/// * `count` - The count
/// * `singular` - The singular form of the noun
/// * `plural` - The plural form of the noun
///
/// # Returns
///
/// A formatted string like "1 file" or "3 files".
///
/// # Example
///
/// ```rust,ignore
/// assert_eq!(format_count(1, "file", "files"), "1 file");
/// assert_eq!(format_count(3, "file", "files"), "3 files");
/// ```
pub fn format_count(count: u64, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {}", singular)
    } else {
        format!("{} {}", count, plural)
    }
}

/// Format a count with auto-pluralization (appends 's').
///
/// Convenience wrapper around [`format_count`] for regular English nouns
/// where the plural is just the singular + 's'.
///
/// # Arguments
///
/// * `count` - The count
/// * `singular` - The singular form of the noun (plural = singular + "s")
///
/// # Example
///
/// ```rust,ignore
/// assert_eq!(format_count_auto(1, "change"), "1 change");
/// assert_eq!(format_count_auto(5, "change"), "5 changes");
/// ```
pub fn format_count_auto(count: usize, singular: &str) -> String {
    if count == 1 {
        format!("1 {}", singular)
    } else {
        format!("{} {}s", count, singular)
    }
}

// Tests

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use tempfile::TempDir;

    // -------------------------------------------------------------------------
    // Repository Discovery Tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_find_repository_root_not_found() {
        let temp = TempDir::new().unwrap();

        // On some CI environments (especially Windows), a .atomic directory
        // may exist somewhere above the temp dir in the filesystem hierarchy.
        // Verify the precondition before asserting, and skip gracefully if not met.
        let has_atomic_ancestor = {
            let mut check = temp.path().to_path_buf();
            let mut found = false;
            loop {
                if atomic_repository::has_database(&check.join(DOT_DIR))
                    || check.join(SANDBOX_POINTER).is_file()
                {
                    found = true;
                    break;
                }
                if !check.pop() {
                    break;
                }
            }
            found
        };
        if has_atomic_ancestor {
            // A real .atomic dir exists above the temp dir; this test cannot
            // reliably assert "not found" in this environment — skip it.
            return;
        }

        let result = find_repository_root_from(temp.path());
        assert!(result.is_err());
        assert!(matches!(
            result.unwrap_err(),
            CliError::RepositoryNotFound { .. }
        ));
    }

    #[test]
    fn test_find_repository_root_in_current() {
        let temp = TempDir::new().unwrap();
        let _repo = Repository::init(temp.path()).unwrap();

        let result = find_repository_root_from(temp.path());
        assert!(result.is_ok());
        // Compare canonical paths to handle macOS /private/var vs /var symlinks
        let expected = temp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| temp.path().to_path_buf());
        let actual = result.unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_find_repository_root_in_parent() {
        let temp = TempDir::new().unwrap();
        let _repo = Repository::init(temp.path()).unwrap();

        let subdir = temp.path().join("subdir").join("deep");
        std::fs::create_dir_all(&subdir).unwrap();

        let result = find_repository_root_from(&subdir);
        assert!(result.is_ok());
        // Compare canonical paths to handle macOS /private/var vs /var symlinks
        let expected = temp
            .path()
            .canonicalize()
            .unwrap_or_else(|_| temp.path().to_path_buf());
        let actual = result.unwrap();
        assert_eq!(actual, expected);
    }

    #[test]
    fn test_find_repository_root_skips_config_directory() {
        let temp = TempDir::new().unwrap();
        let _repo = Repository::init(temp.path()).unwrap();
        let subdir = temp.path().join("subdir");
        std::fs::create_dir_all(subdir.join(DOT_DIR)).unwrap();

        let root = find_repository_root_from(&subdir).unwrap();
        assert_eq!(root, temp.path().canonicalize().unwrap());
    }

    #[test]
    fn test_find_repository_root_in_sandbox() {
        let temp = TempDir::new().unwrap();
        std::fs::write(temp.path().join(SANDBOX_POINTER), "pointer").unwrap();
        let subdir = temp.path().join("subdir");
        std::fs::create_dir(&subdir).unwrap();

        let root = find_repository_root_from(&subdir).unwrap();
        assert_eq!(root, temp.path().canonicalize().unwrap());
    }

    // -------------------------------------------------------------------------
    // Hash Formatting Tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_format_hash_truncated() {
        // Create a test hash (32 bytes = 64 base32 chars when encoded)
        let bytes = [0u8; 32];
        let hash = Hash::from_bytes(bytes);

        let formatted = format_hash(&hash, false);
        assert!(formatted.len() <= DEFAULT_HASH_LENGTH);
        assert!(!formatted.ends_with("..."));
    }

    #[test]
    fn test_format_hash_full() {
        let bytes = [0u8; 32];
        let hash = Hash::from_bytes(bytes);

        let formatted = format_hash(&hash, true);
        assert!(!formatted.ends_with("..."));
    }

    #[test]
    fn test_format_hash_with_custom_length() {
        let bytes = [0u8; 32];
        let hash = Hash::from_bytes(bytes);

        let formatted = format_hash_with_length(&hash, 8);
        assert!(formatted.len() <= 11); // 8 + 3 for "..."

        let full = format_hash_with_length(&hash, 0);
        assert!(!full.ends_with("..."));
    }

    // -------------------------------------------------------------------------
    // Timestamp Formatting Tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_format_timestamp() {
        let ts = Utc.with_ymd_and_hms(2024, 1, 15, 10, 30, 45).unwrap();
        let formatted = format_timestamp(&ts);
        assert!(formatted.contains("2024"));
        assert!(formatted.contains("01"));
        assert!(formatted.contains("15"));
    }

    #[test]
    fn test_format_timestamp_relative_just_now() {
        let ts = Utc::now();
        let formatted = format_timestamp_relative(&ts);
        assert_eq!(formatted, "just now");
    }

    #[test]
    fn test_format_timestamp_relative_minutes() {
        let ts = Utc::now() - chrono::Duration::minutes(5);
        let formatted = format_timestamp_relative(&ts);
        assert!(formatted.contains("minutes ago"));
    }

    #[test]
    fn test_format_timestamp_relative_hours() {
        let ts = Utc::now() - chrono::Duration::hours(3);
        let formatted = format_timestamp_relative(&ts);
        assert!(formatted.contains("hours ago"));
    }

    #[test]
    fn test_format_timestamp_relative_yesterday() {
        let ts = Utc::now() - chrono::Duration::days(1);
        let formatted = format_timestamp_relative(&ts);
        assert_eq!(formatted, "yesterday");
    }

    #[test]
    fn test_format_timestamp_relative_days() {
        let ts = Utc::now() - chrono::Duration::days(3);
        let formatted = format_timestamp_relative(&ts);
        assert!(formatted.contains("days ago"));
    }

    #[test]
    fn test_format_timestamp_relative_weeks() {
        let ts = Utc::now() - chrono::Duration::weeks(2);
        let formatted = format_timestamp_relative(&ts);
        assert!(formatted.contains("weeks ago"));
    }

    // -------------------------------------------------------------------------
    // Size Formatting Tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_format_size_bytes() {
        assert_eq!(format_size(0), "0 B");
        assert_eq!(format_size(100), "100 B");
        assert_eq!(format_size(1023), "1023 B");
    }

    #[test]
    fn test_format_size_kib() {
        assert_eq!(format_size(1024), "1.0 KiB");
        assert_eq!(format_size(1536), "1.5 KiB");
    }

    #[test]
    fn test_format_size_mib() {
        assert_eq!(format_size(1024 * 1024), "1.0 MiB");
        assert_eq!(format_size(1024 * 1024 * 5), "5.0 MiB");
    }

    #[test]
    fn test_format_size_gib() {
        assert_eq!(format_size(1024 * 1024 * 1024), "1.0 GiB");
    }

    // -------------------------------------------------------------------------
    // Count Formatting Tests
    // -------------------------------------------------------------------------

    #[test]
    fn test_format_count_singular() {
        assert_eq!(format_count(1, "file", "files"), "1 file");
        assert_eq!(format_count(1, "change", "changes"), "1 change");
    }

    #[test]
    fn test_format_count_plural() {
        assert_eq!(format_count(0, "file", "files"), "0 files");
        assert_eq!(format_count(2, "file", "files"), "2 files");
        assert_eq!(format_count(100, "change", "changes"), "100 changes");
    }

    // -------------------------------------------------------------------------
    // DOT_DIR Constant Test
    // -------------------------------------------------------------------------

    #[test]
    fn test_dot_dir_constant() {
        assert_eq!(DOT_DIR, ".atomic");
    }
}
