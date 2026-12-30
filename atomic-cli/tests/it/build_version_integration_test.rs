//! Exercise the real build script through Cargo, including cached rebuilds and
//! the changes that must not cause one.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// A repository laid out like this one: a crate the script counts as a build
/// input, beside files that never reach the binary.
struct Fixture {
    dir: TempDir,
    source: PathBuf,
    target: PathBuf,
}

fn stdout(output: Output) -> String {
    assert!(
        output.status.success(),
        "command failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_string()
}

fn git(dir: &Path, args: &[&str]) -> String {
    stdout(
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Atomic Build Test",
                "-c",
                "user.email=build-test@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap(),
    )
}

impl Fixture {
    fn new(repository: bool) -> Self {
        let dir = TempDir::new().unwrap();
        let source = dir.path().join("source");
        let target = dir.path().join("target");
        let package = source.join("atomic-cli");
        fs::create_dir_all(package.join("src")).unwrap();
        fs::create_dir_all(package.join("tests")).unwrap();
        fs::write(
            package.join("Cargo.toml"),
            "[package]\nname = \"version-fixture\"\nversion = \"0.19.1\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(package.join("build.rs"), include_str!("../../build.rs")).unwrap();
        fs::write(
            package.join("src/main.rs"),
            "fn main() { println!(\"{}\", env!(\"ATOMIC_CLI_VERSION\")); }\n",
        )
        .unwrap();
        fs::write(package.join("tracked.txt"), "original\n").unwrap();
        fs::write(package.join("src/tests.rs"), "// unit tests\n").unwrap();
        fs::write(package.join("tests/it.rs"), "// integration tests\n").unwrap();
        fs::write(source.join("README.md"), "original\n").unwrap();
        if repository {
            git(&source, &["init", "--initial-branch=dev"]);
            git(&source, &["add", "."]);
            git(&source, &["commit", "-m", "Initial source"]);
        }
        Self {
            dir,
            source,
            target,
        }
    }

    fn cargo_run(&self, source: &Path, channel: Option<&str>, commit: Option<&str>) -> Output {
        let mut command = Command::new(env!("CARGO"));
        command
            .args(["run", "--offline", "--manifest-path"])
            .arg(source.join("atomic-cli/Cargo.toml"))
            .arg("--target-dir")
            .arg(&self.target)
            .env_remove("ATOMIC_BUILD_CHANNEL")
            .env_remove("ATOMIC_BUILD_COMMIT");
        if let Some(channel) = channel {
            command.env("ATOMIC_BUILD_CHANNEL", channel);
        }
        if let Some(commit) = commit {
            command.env("ATOMIC_BUILD_COMMIT", commit);
        }
        command.output().unwrap()
    }

    fn build(&self, source: &Path, channel: Option<&str>, commit: Option<&str>) -> String {
        stdout(self.cargo_run(source, channel, commit))
    }

    /// Build again after `change`, which must leave the last build current.
    fn assert_not_rebuilt(&self, source: &Path, version: &str, change: &str) {
        let output = self.cargo_run(source, None, None);
        let progress = String::from_utf8_lossy(&output.stderr).into_owned();
        assert!(
            !progress.contains("Compiling"),
            "{change} rebuilt the binary:\n{progress}"
        );
        assert_eq!(stdout(output), version, "after {change}");
    }

    fn expected(source: &Path) -> String {
        let commit = git(source, &["rev-parse", "HEAD"]);
        format!("0.19.1 (dev {})", &commit[..12])
    }
}

#[test]
fn cached_build_tracks_edits_and_commits_including_packed_refs() {
    let fixture = Fixture::new(true);
    let source = &fixture.source;
    let initial = Fixture::expected(source);
    assert_eq!(fixture.build(source, None, None), initial);

    fs::write(source.join("untracked.txt"), "not part of the build\n").unwrap();
    assert_eq!(fixture.build(source, None, None), initial);

    fs::write(source.join("atomic-cli/tracked.txt"), "modified\n").unwrap();
    let dirty = initial.replace(')', "-dirty)");
    assert_eq!(fixture.build(source, None, None), dirty);
    fs::write(source.join("atomic-cli/tracked.txt"), "original\n").unwrap();
    assert_eq!(fixture.build(source, None, None), initial);
    fs::write(source.join("atomic-cli/tracked.txt"), "modified again\n").unwrap();
    assert_eq!(fixture.build(source, None, None), dirty);
    git(source, &["add", "atomic-cli/tracked.txt"]);
    assert_eq!(fixture.build(source, None, None), dirty);

    git(source, &["commit", "-m", "Modify tracked source"]);
    assert_eq!(fixture.build(source, None, None), Fixture::expected(source));

    git(source, &["pack-refs", "--all", "--prune"]);
    assert_eq!(fixture.build(source, None, None), Fixture::expected(source));
    git(
        source,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "Move HEAD without source edits",
        ],
    );
    let expected = Fixture::expected(source);
    assert_ne!(expected, initial);
    assert_eq!(fixture.build(source, None, None), expected);

    // The resulting artifact keeps its identity away from the checkout, even
    // when the run-time environment asks for a different channel.
    let binary = fixture
        .target
        .join("debug")
        .join(format!("version-fixture{}", std::env::consts::EXE_SUFFIX));
    assert_eq!(
        stdout(
            Command::new(binary)
                .current_dir(fixture.dir.path())
                .env("ATOMIC_BUILD_CHANNEL", "release")
                .output()
                .unwrap()
        ),
        expected
    );
}

#[test]
fn changes_that_cannot_reach_the_binary_do_not_rebuild_it() {
    let fixture = Fixture::new(true);
    let source = &fixture.source;
    let version = Fixture::expected(source);
    assert_eq!(fixture.build(source, None, None), version);
    fixture.assert_not_rebuilt(source, &version, "no change");

    fs::write(source.join("README.md"), "modified\n").unwrap();
    fixture.assert_not_rebuilt(source, &version, "a README edit");
    git(source, &["add", "README.md"]);
    fixture.assert_not_rebuilt(source, &version, "staging a file");

    for test in ["src/tests.rs", "tests/it.rs"] {
        fs::write(source.join("atomic-cli").join(test), "// modified\n").unwrap();
        fixture.assert_not_rebuilt(source, &version, test);
    }

    // Git refreshes the index here because the files above changed.
    git(source, &["status"]);
    fixture.assert_not_rebuilt(source, &version, "git status");

    let worktree = fixture.dir.path().join("worktree");
    let worktree = worktree.to_str().unwrap();
    git(source, &["worktree", "add", "-b", "other", worktree]);
    git(
        Path::new(worktree),
        &["commit", "--allow-empty", "-m", "Move another branch"],
    );
    fixture.assert_not_rebuilt(source, &version, "a commit in another worktree");
}

#[test]
fn a_deleted_input_is_dirty_until_it_is_restored() {
    let fixture = Fixture::new(true);
    let source = &fixture.source;
    let clean = Fixture::expected(source);
    let dirty = clean.replace(')', "-dirty)");
    assert_eq!(fixture.build(source, None, None), clean);

    fs::remove_file(source.join("atomic-cli/tracked.txt")).unwrap();
    assert_eq!(fixture.build(source, None, None), dirty);
    fixture.assert_not_rebuilt(source, &dirty, "a file staying deleted");
    git(source, &["restore", "atomic-cli/tracked.txt"]);
    assert_eq!(fixture.build(source, None, None), clean);

    git(source, &["rm", "--quiet", "atomic-cli/tracked.txt"]);
    assert_eq!(fixture.build(source, None, None), dirty);
    git(
        source,
        &[
            "restore",
            "--staged",
            "--worktree",
            "atomic-cli/tracked.txt",
        ],
    );
    assert_eq!(fixture.build(source, None, None), clean);
}

#[test]
fn commits_are_noticed_without_a_reflog() {
    let fixture = Fixture::new(false);
    let source = &fixture.source;
    git(source, &["init", "--initial-branch=dev"]);
    git(source, &["config", "core.logAllRefUpdates", "false"]);
    git(source, &["add", "."]);
    git(source, &["commit", "-m", "Initial source"]);
    let initial = Fixture::expected(source);
    assert_eq!(fixture.build(source, None, None), initial);
    fixture.assert_not_rebuilt(source, &initial, "no change");

    git(source, &["commit", "--allow-empty", "-m", "Move HEAD"]);
    let expected = Fixture::expected(source);
    assert_ne!(expected, initial);
    assert_eq!(fixture.build(source, None, None), expected);
}

#[test]
fn detached_worktree_refreshes_its_own_head() {
    let fixture = Fixture::new(true);
    let worktree = fixture.dir.path().join("worktree");
    git(
        &fixture.source,
        &[
            "worktree",
            "add",
            "--detach",
            worktree.to_str().unwrap(),
            "HEAD",
        ],
    );
    let initial = Fixture::expected(&worktree);
    assert_eq!(fixture.build(&worktree, None, None), initial);

    git(
        &fixture.source,
        &["commit", "--allow-empty", "-m", "Next source commit"],
    );
    let next = git(&fixture.source, &["rev-parse", "HEAD"]);
    git(&worktree, &["checkout", "--detach", &next]);
    let expected = Fixture::expected(&worktree);
    assert_ne!(expected, initial);
    assert_eq!(fixture.build(&worktree, None, None), expected);
}

#[test]
fn archive_builds_and_channel_changes_refresh_the_version() {
    let fixture = Fixture::new(false);
    let source = &fixture.source;
    assert_eq!(fixture.build(source, None, None), "0.19.1 (dev unknown)");
    assert_eq!(
        fixture.build(
            source,
            Some("dev"),
            Some("0123456789abcdef0123456789abcdef01234567")
        ),
        "0.19.1 (dev 0123456789ab)"
    );
    assert_eq!(fixture.build(source, Some("release"), None), "0.19.1");
    assert_eq!(fixture.build(source, None, None), "0.19.1 (dev unknown)");
}
