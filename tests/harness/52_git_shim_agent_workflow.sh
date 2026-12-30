#!/usr/bin/env bash
# 52_git_shim_agent_workflow.sh — End-to-end AI agent + Git shim workflow.
#
# Documents and verifies the complete agent-driven development lifecycle on a
# Git repository using local disposable repos and a local bare remote:
#   1. Host identity + explicit `atomic git shim enable` (auto-imports,
#      installs hooks, trusts host identity DID in `[git.trust] signers`,
#      creates managed binding key, anchors, persists baseline).
#   2. Agent Session 1 (OpenCode hooks): multi-turn edits auto-recorded onto
#      a session draft view with readable Git projection commit messages.
#   3. Local PR branch: `atomic git shim branch <name>` without specifying the
#      random draft name (optional `--view`); follow-up turns advance the
#      branch; `atomic git shim branch` with no flags is idempotent.
#   4. Local-review-first push gate: mid-session `git push` BEFORE
#      `session-end` is refused by `pre-push` (`no same-session attestation`).
#   5. Verified push after `session-end`: `session-end` signs the DID
#      attestation and `git push -u origin <branch>` passes `pre-push` cleanly
#      without `--no-verify` or manual `.atomic/config.toml` editing.
#   6. Post-merge Git muscle memory -> Agent Session 2: plain
#      `git checkout main && git pull --ff-only` followed by `session-start`
#      auto-reconciles cleanly and verifies all 11 shim layers.
#   7. Safety gate: an active `.git/index.lock` + uncommitted edit refuses
#      `session-start` closed without altering user bytes or views.

HARNESS_DIR="$(cd "$(dirname "$0")" && pwd)"
source "$HARNESS_DIR/helpers.sh"
source "$HARNESS_DIR/shim_helpers.sh"
require_git

WORK_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/atomic-shim-agent-workflow-XXXXXX")"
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

agent_hook() {
    local verb="$1" payload="$2"
    printf '%s' "$payload" | "$ATOMIC_BIN" agent hooks opencode "$verb" --foreground
}

begin_section "1. Host Atomic identity + explicit one-command shim enable"
require_success "create default host identity" atomic identity new --email dev@example.invalid --set-default dev

require_success "init bare origin" git init -q --bare -b main "$ORIGIN"
require_success "init seed repo" git init -q -b main "$SEED"
cd "$SEED"
git config user.name "Team"
git config user.email "team@example.invalid"
mkdir -p src
printf 'pub fn add(a: i32, b: i32) -> i32 { a + b }\n' > src/lib.rs
require_success "stage seed" git add .
require_success "commit seed" git commit -qm "feat: initial math lib"
require_success "add origin" git remote add origin "$ORIGIN"
require_success "push seed main" git push -q -u origin main

require_success "clone plain Git repo" git clone -q "$ORIGIN" "$DEV"
cd "$DEV"
git config user.name "Dev"
git config user.email "dev@example.invalid"

require_capture "explicit one-command shim enable" atomic git shim enable
if [[ "$COMMAND_OUTPUT" == *"Trusted local identity 'dev'"* ]]; then
    _pass "enable enrolled host identity DID in [git.trust] signers"
else
    _fail "enable enrolled host identity DID in [git.trust] signers" "$COMMAND_OUTPUT"
fi
shim_clean "baseline after enable"

begin_section "2. Agent Session 1: multi-turn auto-record + readable PR publication"
require_success "session-start ses-1" agent_hook session-start '{"session_id":"ses-1"}'
require_success "turn 1 prompt" agent_hook user-prompt '{"session_id":"ses-1","prompt":"Add multiply helper"}'
printf 'pub fn mul(a: i32, b: i32) -> i32 { a * b }\n' >> src/lib.rs
require_success "turn 1 stop" agent_hook stop '{"session_id":"ses-1"}'
shim_clean "after agent turn 1"

require_success "create local PR branch for current agent draft without naming view" atomic git shim branch pr/math-helpers
assert_success "PR branch created" git show-ref --verify --quiet refs/heads/pr/math-helpers

require_success "turn 2 prompt" agent_hook user-prompt '{"session_id":"ses-1","prompt":"Add square helper"}'
printf 'pub fn square(x: i32) -> i32 { mul(x, x) }\n' >> src/lib.rs
require_success "turn 2 stop" agent_hook stop '{"session_id":"ses-1"}'
shim_clean "after agent turn 2"

require_success "idempotent branch with no args" atomic git shim branch
assert_output_contains "PR log has turn 1 message" "Add multiply helper" git log --format=%s main..pr/math-helpers
assert_output_contains "PR log has turn 2 message" "Add square helper" git log --format=%s main..pr/math-helpers
assert_output_not_contains "PR log omits generic placeholder" "Atomic record projection" git log --format=%s main..pr/math-helpers

begin_section "3. Local-review-first push gate: mid-session refused, post-session passes"
assert_failure "mid-session git push refused before session-end" git push -u origin pr/math-helpers

require_success "session-end mints DID-signed attestation" agent_hook session-end '{"session_id":"ses-1"}'
require_success "post-session git push passes pre-push without --no-verify" git push -u origin pr/math-helpers
assert_success "PR branch landed on origin" bash -c "git ls-remote --heads origin pr/math-helpers | grep -q refs/heads/pr/math-helpers"

begin_section "4. Remote PR merge -> plain git checkout/pull -> Agent Session 2 auto-reconciles"
cd "$SEED"
require_success "fetch PR branch on remote sim" git fetch -q origin pr/math-helpers:pr/math-helpers
require_success "merge PR into main" git merge --ff-only -q pr/math-helpers
require_success "push merged main" git push -q origin main

cd "$DEV"
require_success "plain git checkout main" git checkout -q main
require_success "plain git pull --ff-only" git pull -q --ff-only origin main

require_success "session-start ses-2 auto-reconciles clean main" agent_hook session-start '{"session_id":"ses-2"}'
require_success "ses-2 prompt" agent_hook user-prompt '{"session_id":"ses-2","prompt":"Add cube helper"}'
printf 'pub fn cube(x: i32) -> i32 { mul(x, square(x)) }\n' >> src/lib.rs
require_success "ses-2 stop" agent_hook stop '{"session_id":"ses-2"}'
assert_output_contains "ses-2 projected readable commit" "Add cube helper" git log -1 --format=%s
shim_clean "after session 2"

begin_section "5. Fail-closed safety gate: locked/dirty Git state refuses session-start"
BEFORE_HEAD="$(git rev-parse HEAD)"
printf 'uncommitted user work\n' >> src/lib.rs
printf 'lock\n' > .git/index.lock
assert_failure "session-start refuses active git index.lock" agent_hook session-start '{"session_id":"ses-blocked"}'
rm -f .git/index.lock
assert_output_contains "HEAD untouched after refused session-start" "$BEFORE_HEAD" git rev-parse HEAD
if grep -q 'uncommitted user work' src/lib.rs; then
    _pass "user uncommitted bytes preserved after refused session-start"
else
    _fail "user uncommitted bytes preserved after refused session-start" "bytes lost"
fi

print_summary
