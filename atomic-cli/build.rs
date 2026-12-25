use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Files that can end up in the binary. Docs, tests and CI cannot, so changing
/// them neither rebuilds the CLI nor makes it `-dirty`. A change to one of
/// these mostly costs nothing extra: it rebuilds the CLI anyway.
const BUILD_INPUTS: &[&str] = &[
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain.toml",
    "atomic-*/**",
    "libatomic/**",
    // The CLI does not depend on this crate.
    ":(exclude)atomic-wasm/**",
    ":(exclude,glob)*/README.md",
    ":(exclude,glob)*/examples/**",
    ":(exclude,glob)**/tests/**",
    ":(exclude,glob)**/tests.rs",
    ":(exclude,glob)**/*_test.rs",
    ":(exclude,glob)**/*_tests.rs",
];

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        // A build must not lock or rewrite the index, as `git status` may.
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout).ok()
}

fn short_commit(commit: &str) -> Option<&str> {
    let commit = commit.trim();
    (commit.len() >= 12 && commit.len() <= 64 && commit.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| &commit[..12])
}

/// Run a NUL-separated listing over [`BUILD_INPUTS`].
fn list_inputs(root: &Path, args: &[&str]) -> Vec<String> {
    let args: Vec<&str> = args
        .iter()
        .chain(&["-z", "--"])
        .chain(BUILD_INPUTS)
        .copied()
        .collect();
    git(root, &args)
        .unwrap_or_default()
        .split('\0')
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect()
}

/// Watch a path, or its closest existing parent: Cargo reruns the script every
/// time for a missing path, while the parent changes when the path comes back.
fn watch(path: &Path) {
    if let Some(path) = path.ancestors().find(|path| path.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}

/// Watch whatever changes when this worktree's HEAD moves to another commit.
fn watch_head(root: &Path) {
    // --git-path resolves shared refs and worktree-local files correctly.
    let git_path = |name| {
        git(root, &["rev-parse", "--git-path", name])
            .map(|path| root.join(path.trim()))
            .filter(|path| path.exists())
    };
    // HEAD's reflog belongs to this worktree and grows on every move, whether
    // the branch is loose or packed.
    if let Some(reflog) = git_path("logs/HEAD") {
        watch(&reflog);
        return;
    }
    // Without a reflog file, watch the refs themselves. They are shared, so
    // another branch or worktree moving also reruns the script.
    for name in ["HEAD", "packed-refs", "refs/heads", "reftable"] {
        if let Some(path) = git_path(name) {
            watch(&path);
        }
    }
}

/// Watch the build inputs, and report whether any differs from HEAD.
fn watch_inputs(root: &Path) -> bool {
    for file in list_inputs(root, &["ls-files"]) {
        watch(&root.join(file));
    }
    let changes = list_inputs(
        root,
        &[
            "status",
            "--porcelain",
            "--untracked-files=no",
            "--no-renames",
        ],
    );
    // A staged deletion is no longer in `ls-files`, but undoing it must be
    // noticed. Each entry is two status letters, a space and the path.
    for file in changes.iter().filter_map(|entry| entry.get(3..)) {
        watch(&root.join(file));
    }
    !changes.is_empty()
}

fn main() {
    // libgit2 1.8 (libgit2-sys 0.17.0+1.8.1) references Advapi32 symbols
    // (GetNamedSecurityInfoW, RegOpenKeyExW, RegQueryValueExW, RegCloseKey)
    // but its build script never links Advapi32 on MSVC. Emitted from this
    // crate's own build script so every binary and test binary of this
    // crate resolves them (a wrapper crate's flags are dropped from the
    // link graph when nothing references it).
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        println!("cargo:rustc-link-lib=advapi32");
    }

    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=ATOMIC_BUILD_CHANNEL");
    println!("cargo:rerun-if-env-changed=ATOMIC_BUILD_COMMIT");

    let version = env::var("CARGO_PKG_VERSION").expect("Cargo supplies the package version");
    let channel = env::var("ATOMIC_BUILD_CHANNEL").unwrap_or_else(|_| "dev".to_string());
    match channel.as_str() {
        "release" => {
            println!("cargo:rustc-env=ATOMIC_CLI_VERSION={version}");
            return;
        }
        "dev" => {}
        _ => panic!("ATOMIC_BUILD_CHANNEL must be 'dev' or 'release'"),
    }

    let manifest_dir = PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let root = git(&manifest_dir, &["rev-parse", "--show-toplevel"])
        .map(|path| PathBuf::from(path.trim()));
    let mut dirty = false;
    if let Some(root) = &root {
        watch_head(root);
        dirty = watch_inputs(root);
    }

    let commit = match env::var("ATOMIC_BUILD_COMMIT") {
        Ok(commit) => {
            let short = short_commit(&commit)
                .expect("ATOMIC_BUILD_COMMIT must contain a 12 to 64 character hexadecimal commit");
            short.to_string()
        }
        Err(_) => root
            .as_deref()
            .and_then(|root| git(root, &["rev-parse", "--verify", "HEAD"]))
            .and_then(|commit| short_commit(&commit).map(str::to_owned))
            .unwrap_or_else(|| "unknown".to_string()),
    };
    let dirty = if dirty { "-dirty" } else { "" };
    println!("cargo:rustc-env=ATOMIC_CLI_VERSION={version} (dev {commit}{dirty})");
}
