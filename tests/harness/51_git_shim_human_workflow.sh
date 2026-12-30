#!/usr/bin/env bash
# 51_git_shim_human_workflow.sh — End-to-end human Git shim workflow.
#
# Documents and verifies the daily human developer workflow on a plain Git
# repository using only local disposable repos and a local bare remote:
#   1. One-command setup: `atomic git shim enable` (auto-imports, installs
#      hooks, provisions managed signing key, anchors, persists baseline).
#   2. Status visibility: `atomic status` and `atomic git shim status`.
#   3. Feature draft PR lifecycle: create draft, edit/rename/symlink, record
#      with readable Git commit messages, `atomic git shim branch <name>`,
#      push to bare remote, iterate with follow-up record + idempotent branch.
#   4. Remote merge & sync: `atomic git shim switch main`, `git pull --ff-only`,
#      `atomic git shim sync` (reconcile alias), verify.
#   5. Everyday Git mutations: direct commit, amend, branch + binary + dir move,
#      shim switch round-trip, --no-ff merge, rebase, stash/pop.
#   6. Bindings & receiving boundary: `binding publish` (managed key),
#      `binding queue --remote origin` with pre-push hook installed, and
#      `verify-receive` accepting valid projections while refusing stacked
#      unprojected commits and forged trailers.
#   7. Clean rollback: `atomic git shim disable` removes hooks and status line.

HARNESS_DIR="$(cd "$(dirname "$0")" && pwd)"
source "$HARNESS_DIR/helpers.sh"
source "$HARNESS_DIR/shim_helpers.sh"
require_git

WORK_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/atomic-shim-human-workflow-XXXXXX")"
_HARNESS_TMPDIRS+=("$WORK_ROOT")
export HOME="$WORK_ROOT/home"
export ATOMIC_CONFIG_DIR="$WORK_ROOT/config"
export ATOMIC_HOME="$WORK_ROOT/config"
export ATOMIC_SERVICE=local
export ATOMIC_NONINTERACTIVE=1
export NO_COLOR=1
export GIT_CONFIG_GLOBAL=/dev/null
export GIT_CONFIG_NOSYSTEM=1
export GIT_TERMINAL_PROMPT=0
unset ATOMIC_RPC ATOMIC_DAEMON_SOCKET
mkdir -p "$HOME" "$ATOMIC_CONFIG_DIR"

ORIGIN="$WORK_ROOT/origin.git"
SEED="$WORK_ROOT/seed"
DEV="$WORK_ROOT/dev"

begin_section "1. Plain Git clone -> one-command atomic git shim enable"
require_success "init bare origin" git init -q --bare -b main "$ORIGIN"
require_success "init seed repo" git init -q -b main "$SEED"
cd "$SEED"
git config user.name "Alice"
git config user.email "alice@example.invalid"
mkdir -p src scripts
printf '# Human Workflow Demo\n' > README.md
printf 'pub fn greet() -> &'\''static str { "hi" }\n' > src/lib.rs
printf '#!/bin/sh\necho ok\n' > scripts/check.sh
chmod +x scripts/check.sh
ln -s README.md DOCS.md
require_success "stage seed" git add .
require_success "commit seed" git commit -qm "feat: initial layout"
require_success "add origin to seed" git remote add origin "$ORIGIN"
require_success "push seed main" git push -q -u origin main

require_success "clone plain Git repo" git clone -q "$ORIGIN" "$DEV"
cd "$DEV"
git config user.name "Dev"
git config user.email "dev@example.invalid"

require_success "one-command enable from plain Git checkout" atomic git shim enable
assert_file_exists "managed signing key created outside repo" "$ATOMIC_CONFIG_DIR/shim-binding.key"
assert_output_contains "atomic status surfaces shim sync" "Git shim: synchronized (refs/heads/main)" atomic status
assert_output_contains "shim status reports synchronized" "synchronized" atomic git shim status
assert_output_not_contains "shim status is persisted immediately" "unpersisted" atomic git shim status
shim_clean "after enable"

begin_section "2. Draft PR workflow, readable commits, and PR iteration"
require_success "create feature draft" atomic view create feat-greeting --draft --parent main --switch
assert_failure "draft detaches HEAD" git symbolic-ref -q HEAD

printf 'pub fn shout() -> &'\''static str { "HI!" }\n' >> src/lib.rs
mv scripts/check.sh scripts/verify.sh
printf 'pub const VER: &str = "1";\n' > src/ver.rs
require_success "track new file" atomic add src/ver.rs
require_success "record feature edit + rename" atomic record -am "feat: add shout helper and rename verify script"

assert_output_contains "projected commit carries readable message" "feat: add shout helper and rename verify script" git log -1 --format=%s
assert_output_contains "projected commit carries Atomic-Changes trailer" "Atomic-Changes:" git log -1 --format=%B
assert_success "executable mode preserved in Git" bash -c 'git ls-tree HEAD scripts/verify.sh | grep -q "^100755 "'
assert_success "symlink preserved in Git" bash -c 'git ls-tree HEAD DOCS.md | grep -q "^120000 "'
shim_clean "draft turn 1"

require_success "create local Git branch for current draft without naming view" atomic git shim branch pr/greeting
assert_success "local PR branch created" git show-ref --verify --quiet refs/heads/pr/greeting
require_success "push PR branch to origin" git push -q -u origin pr/greeting

# Follow-up change on the same draft advances the local PR branch automatically
printf '/// Version constant\n' >> src/ver.rs
require_success "record PR feedback commit" atomic record -am "docs: document version constant"
require_success "idempotent re-branch with no flags" atomic git shim branch
require_success "explicit --view flag accepted by branch" atomic git shim branch --view feat-greeting
assert_output_contains "PR branch includes both readable commits" "docs: document version constant" git log -1 --format=%s pr/greeting
require_success "push updated PR branch" git push -q origin pr/greeting

begin_section "3. Remote merge, switch back to main, pull, and atomic git shim sync"
cd "$SEED"
require_success "fetch PR branch on remote sim" git fetch -q origin pr/greeting:pr/greeting
require_success "fast-forward merge PR into main" git merge --ff-only -q pr/greeting
printf 'Teammate follow-up.\n' >> README.md
require_success "teammate commit" git commit -qam "docs: teammate note"
require_success "push merged main" git push -q origin main

cd "$DEV"
require_success "shim switch back to main" atomic git shim switch main
require_success "pull fast-forward main" git pull -q --ff-only origin main
assert_output_contains "status detects git-ahead" "git-ahead" atomic git shim status
require_success "sync alias imports remote commits" atomic git shim sync
assert_output_contains "atomic status synchronized after sync" "Git shim: synchronized (refs/heads/main)" atomic status
shim_clean "synced main"

begin_section "4. Git-side daily mutations (commit, amend, branch, binary, dir move, merge, rebase, stash)"
printf 'Direct git edit.\n' >> README.md
require_success "direct git commit" git commit -qam "docs: direct git edit"
require_success "sync direct commit" atomic git shim sync
shim_clean "after direct commit"

printf 'Amended note.\n' >> README.md
require_success "git amend" git commit -qa --amend -m "docs: direct git edit (amended)"
require_success "sync amended commit" atomic git shim sync
shim_clean "after amend"

require_success "create git feature branch" git checkout -qb git-feat
require_success "adopt new branch" atomic git shim sync
python3 -c 'open("assets.bin", "wb").write(bytes(range(256)))'
require_success "move scripts dir" git mv scripts tools
require_success "stage binary + dir move" git add assets.bin
require_success "commit binary + dir move" git commit -qm "feat: binary blob and move scripts -> tools"
require_success "sync git-feat" atomic git shim sync
shim_clean "git-feat"

require_success "switch back to main" atomic git shim switch main
assert_file_not_exists "binary absent on main" assets.bin
assert_file_exists "scripts dir restored on main" scripts/verify.sh
require_success "switch to git-feat" atomic git shim switch git-feat
assert_file_exists "binary restored on git-feat" assets.bin
assert_success "executable bit restored after switch" test -x tools/verify.sh

require_success "switch to main for --no-ff merge" atomic git shim switch main
printf 'Pre-merge note.\n' >> README.md
require_success "commit on main before merge" git commit -qam "docs: pre-merge note"
require_success "sync pre-merge commit" atomic git shim sync
require_success "no-ff merge git-feat" git merge --no-ff -q git-feat -m "Merge branch 'git-feat' into main"
require_success "sync merge commit" atomic git shim sync
shim_clean "after merge"

require_success "create rebase branch from HEAD~1" git checkout -qb rebase-topic HEAD~1
printf 'pub fn topic() -> u32 { 42 }\n' > src/topic.rs
require_success "stage topic" git add src/topic.rs
require_success "commit topic" git commit -qm "feat: topic helper"
require_success "sync rebase-topic" atomic git shim sync
require_success "rebase onto main" git rebase -q main
require_success "sync rebased branch" atomic git shim sync
shim_clean "after rebase"

printf '// wip\n' >> src/topic.rs
require_success "git stash push" git stash push -q -m "wip"
require_success "verify clean after stash" atomic git shim verify
require_success "git stash pop" git stash pop -q
require_success "restore stashed edit" git checkout -- src/topic.rs
require_success "switch back to main" atomic git shim switch main
shim_clean "after stash round-trip"

begin_section "5. Bindings (managed key + pre-push active) and verify-receive enforcement"
printf '/// Final doc\n' >> src/ver.rs
require_success "record projected commit for binding" atomic record -am "docs: final doc on main"
P_NEW="$(git rev-parse refs/heads/main)"

require_success "binding publish using managed key (zero flags)" atomic git shim binding publish
require_success "push main" git push -q origin main
require_success "binding queue --remote origin with pre-push hook installed" atomic git shim binding queue --remote origin
require_success "binding queue retry is idempotent" atomic git shim binding queue --remote origin

ZERO="0000000000000000000000000000000000000000"
assert_success "verify-receive accepts verified projection" bash -c "printf '%s %s refs/heads/main\n' '$ZERO' '$P_NEW' | '$ATOMIC_BIN' git shim verify-receive"

BLOB="$(printf 'UNPROJECTED PAYLOAD\n' | git hash-object -w --stdin)"
MOD_TREE="$(git ls-tree "$P_NEW" | sed "s/[0-9a-f]\{40\}\tREADME.md/${BLOB}\tREADME.md/" | git mktree)"
SPOOFED="$(git commit-tree "$MOD_TREE" -p "$P_NEW" -m "unprojected stacked commit")"
P_MSG="$(git log -1 --format=%B "$P_NEW")"
FORGED="$(git commit-tree "$MOD_TREE" -p "$P_NEW" -m "$P_MSG")"

assert_failure "verify-receive refuses unprojected commit stacked on projection" bash -c "printf '%s %s refs/heads/main\n' '$P_NEW' '$SPOOFED' | '$ATOMIC_BIN' git shim verify-receive"
assert_failure "verify-receive refuses forged trailers over modified tree" bash -c "printf '%s %s refs/heads/main\n' '$P_NEW' '$FORGED' | '$ATOMIC_BIN' git shim verify-receive"
assert_success "verify-receive honors explicit --unprotected prefix" bash -c "printf '%s %s refs/heads/sandbox/exp\n' '$ZERO' '$SPOOFED' | '$ATOMIC_BIN' git shim verify-receive --unprotected refs/heads/sandbox/"

begin_section "6. Clean rollback with atomic git shim disable"
require_success "disable shim" atomic git shim disable
assert_output_not_contains "atomic status drops Git shim line after disable" "Git shim:" atomic status
assert_file_not_exists "pre-push hook uninstalled" .git/hooks/pre-push

print_summary
