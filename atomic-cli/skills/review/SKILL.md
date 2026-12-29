---
name: Review
description: Inspect recorded work, create and fill a CLI-generated review intent, and hand its HTML evidence and checklist to a human for explicit approval.
---

# Review

One source-intent review, supported by read-only evidence inspection. Read installed command help if the
binary's options differ; do not rebuild the workflow in prompts or shell scripts.

View inspection validates included intents and their existing signed review
coverage; it creates no review intent and requires no additional approval.
Use `atomic review publish --source <intent>` for one focused review organized
around that source's original ACs. See `references/review-intent.md` for the
single explicit human approval handoff. Recording remains in the normal workflow.

## Default: local-only semantic audit and metrics

Ordinary review uses `atomic-semantic` and `atomic-audit` against recorded source.
It does not invoke a model, contact an AI provider, start another coding agent or
require credentials. Do not add an AI validation pass to this workflow. All audit
and metric definitions remain available in diagnostic coverage with their actual local evidence;
unsupported, skipped, unavailable and error states are explicit, not passing checks.

```sh
atomic review --json
```

The CLI resolves explicit current-session intent context when available, otherwise
the latest recorded change. It never silently expands the default to a full view.
Explicit selectors are mutually exclusive:

```sh
atomic review --turn <session>:<turn> --json
atomic review --intent <intent> --json
atomic review --change <hash> --json
atomic review --change <hash> --html
atomic review --change <hash> --html --no-open --output review.html
atomic review --view <name> --html
atomic review --view <name> --json
atomic review --from <draft-source> --to <shared-target> --html
atomic review --from <draft-source> --to <shared-target> --json
```

`--view NAME` explicitly audits the current recorded snapshot of that named view,
including inherited/dependency-visible files, once per live path. It never
switches the working copy, reads dirty/staged/untracked files or replays every
historical patch. It is exclusive with change/turn/intent selection and with
change-specific `--findings`/`--risk-profile` inputs. Empty views are valid.
Snapshot reports use `view_snapshot.analysis`; `changes` and `selected_roots`
are empty rather than inventing an authored change. All existing cards remain
available. Source locations use the pinned view-snapshot reference; introduction
is unknown, before values/deltas are not inferred, and HTML shows current snapshot
values. Conformance lists intents explicitly assigned to the named view and their
criteria, independently of change-plan links; this scope context is not inferred
governing-change attribution or acceptance approval. Change-regression risk still
has no baseline in snapshot mode.

`--from SOURCE --to TARGET` compares two complete recorded view states without a
working-copy switch. Both options are required; they conflict with the other
selectors and change-specific finding/risk inputs. From is the proposed source;
To is the destination/base, like a pull request. Measurements use target-before
and source-after. This is not a simulated merge result.
Metrics are extracted independently over each whole supplied corpus and matched
by canonical file inode and qualified subject. The report shows actual numeric
deltas only when both measurements and identities are comparable. Missing data
is unavailable, not an inferred zero. Audit observations are new, existing,
resolved, changed or unknown; changed/unknown are deliberately uncertain rather
than guessed resolutions. Renames use recorded identity, not content similarity.
The v5 `view_comparison.files[*].analysis` units use domain-separated source URIs,
not authored change hashes. All three passes are populated: conformance includes
intents explicitly assigned to the **From/source** view even without a change-plan link,
plus separately identified membership-delta governing context, pinned recorded
criterion declarations and task/file evidence. Current-vault context is labelled
and source/scope-hashed; unrelated and inherited parent-view assignments are not
silently treated as target work. The left navigation groups acceptance criteria
under searchable intent keys/titles and keeps intents without criteria visible.
Author
claims are not independent acceptance judgments. Blast radius uses the shared
semantic selector over the actual named views for changed functions, callers,
direct-call contracts and the local risk model, not intermediate patch replay.
Compiler/type/runtime behavior remains unproven. Every detected contract finding
is numbered and available in JSON and HTML, with no 100-finding display cap.
See `references/review-contract.md` for matching and coverage limits.

The offline viewer embeds Atomic's official wordmark and website palette. It
loads no remote fonts, assets or analytics; asset provenance is in
`src/commands/review/assets/README.md`.

Default terminal output is a location-first three-pass report: anti-slop, intent
conformance, and blast radius / risk. `--json` includes the same `graph.nodes`
and `graph.edges`, numbered `graph.findings` (`F1`, `F2`, ...), criterion
assessments and exact scope. `--details` additionally shows the original worklist
and diffs. Numbers are deterministic within a report, not permanent issue IDs.
Static caller/importer relationships are potential risk context, not automatic
bug findings or proof that tests cover callers.

The terminal groups concerns by recorded file/region with audit/metric card IDs.
The HTML opens on Summary for report-wide counts, comparison direction/file
states, all-card/coverage tables, conformance context and risk estimates. The
Anti-slop, Conformance and Blast radius tabs start with selected evidence rather
than repeating that overview above every file. Summary links open the relevant
review/card details; returning to a pass retains its selected region. This is a
presentation separation, not a filter or finding limit.
`--html` opens an offline workbench with source, card inspection and separate
anti-slop/conformance/blast-radius tabs. It uses the same scope and finding numbers;
it does not run a different audit or grant approval. HTML artifacts contain source
and evidence, so keep sensitive reports private. `--no-open` supports headless export.

For an evidenced criterion failure, add an explicit `acceptance_criteria` entry
to the common finding: `criterion` (exact ID), `assessment: unmet`, and
`rationale` connecting the evidence to that criterion. Use `unknown` when the
evidence cannot establish failure. File/task overlap is only a related-criterion
hint. Never infer that every criterion of a touched file is unmet.

To render substantive observations in the same graph, supply a JSON file via
`atomic review --change <same-hash> --findings <file> [--json]`. The envelope is
`schema: atomic.review-findings.v1`, the exact `scope` copied from `graph.scope`,
and `findings: [{pass, finding}]`. Pass values are `anti_slop`,
`intent_conformance`, and `blast_radius_risk`; `finding` uses the common contract
below. Only link criteria of the change's unambiguous governing intent. Scope,
intent-source hashes, recorded coordinates and evidence are validated; stale or
foreign judgments are refused. Input is limited to 1 MiB / 500 findings.

An unmet review assessment links back to its numbered findings but does not
rewrite the source intent's declaration, invalidate its signature, or become
signed independent approval. Intent conformance remains pending/partial until
substantive findings are supplied; author `met` labels are not review verdicts.

Use the returned exact roots, dependency context, diffs, criteria and pending-state
diagnostics as the local review result. Source inspection does not prove tests pass;
do not execute reviewed code or tests as part of HTML export.
Report real findings and verification under their actual authorship and observed
scope. Reuse existing work/review evidence; do not create coordination intents or
claim the author's in-session observations are independent approval. Unfinished
or unrecorded work remains pending, not a reviewed snapshot.

Include a structural and anti-slop pass. `changes[].analysis` contains the
versioned `atomic.review-analysis.v1` contract, check coverage, and candidate
findings from `atomic-audit` using existing `atomic-semantic` parsers. Audit cards,
metric definitions and advisory policies live in the `atomic-audit` crate; a
catalog entry is not proof that its metric was measured. Use
`changes[].analysis.metrics` for actual values,
recorded-side locations, conventions and deltas; inspect `metric_diagnostics`
and `metric_comparison_scope`. Unknown/not-applicable is not zero, and changed-file
clone counts are not repository-wide duplication scores. Metric observations do
not themselves prove slop or an unmet criterion. Use the same finding structure
for local review observations: see [the review contract](references/review-contract.md).
Paths with an exact `.vault` component are evidence, not application code: exclude
them from code audits, metrics, clone comparisons and static blast-radius parsing.
Retain their diffs, governing intent/criterion context and publication evidence
checks. A vault-only selection has no applicable code passes; do not substitute
an earlier code change or scan the project to fill an empty result.
Every finding must include `analyzer`, exact recorded `change`, `summary`,
`locations` (`path`, `side`: before/after, 1-based inclusive `start_line`/`end_line`),
`requirement_or_rule` (`id`, `explanation`), supporting `evidence` (`kind`,
`reference`, `observation`), `introduced_by_change` (`status`: yes/no/unknown,
`rationale`), `severity` (info/low/medium/high/critical), `confidence`
(low/medium/high), and `proposed_correction`. Evidence kinds are source, diff,
test, command, or reference. Report analyzer/rule versions and coverage gaps.
The linked reference is repository-shipped detail; these required fields remain
self-contained when only this skill file is installed.
An AST match needs contextual judgment; do not infer requirement failure,
authorship, or introduction solely from its presence. Skipped/error checks are
not clean results. No new parser dependency or credentials are required.
The registered local checks cover the audit cards' supported semantic patterns.
Keep their language/pattern limitations visible. Report observed constructs and
consequences, not speculation about AI authorship; do not manufacture findings.

## Local review workflow

1. Resolve the exact recorded `--change`, `--intent` or `--turn` selection. Use
   `--json` for the machine-readable report or `--html` for the offline viewer.
2. Inspect the audit and metric card coverage, measured values, source spans and
   recorded before/after evidence. The viewer's all-cards tables include cards
   with no findings or no applicable measurements; nothing is silently passed.
3. Preserve the CLI-assigned finding numbers and selected roots. Keep criterion
   declarations distinct from local evidence and explicitly supplied observations;
   missing criteria or unsupported semantic checks remain pending/blocked.
4. Do not invoke a model or another agent, add an AI assessment, mutate candidate
   source, run reviewed tests or expand dependency references into reviewed roots.

`--findings` remains an optional import of explicitly supplied observations with
local scope/coordinate validation, not an automatic AI review. The publication
command below is a separate, explicitly selected workflow, not part of HTML export.

## Review-only budget and stop rule

### Risk summary and caller investigation

Use `graph.risk` for rating, confidence, coverage and numbered findings, and
`graph.risk.impact` for recorded changed functions, before/after callers, outgoing
callees, availability/access/arity checks and gaps. Review reuses the existing
semantic parser registry and recorded syntext search: changed entities first,
candidate references second, shared AST context/binding checks third. It does not
parse unrelated files until the budget expires or join global simple names.
Qualified targets, lexical owners, receivers and imports remain available in
shared semantic facts. `statically_bound_direct_call` edges retain binding evidence;
`surviving_reference_to_removed_function` preserves a removed declaration's callers.
Concrete call-contract incompatibilities become automatic numbered risk findings.
Unresolved dynamic/type/cross-crate bindings are not guessed. Normal cfg/attributes
and macros retain source context; configuration-dependent evidence is labeled.
Do not equate scoped static compatibility with implementation correctness or low
overall risk. Inspect relevant unresolved consumers using recorded imports,
visibility, receiver/type context and contracts; discard common-name collisions.
`graph.risk.model` uses researched dimensions and explicit Atomic thresholds to
estimate review risk from breadth, production-consumer exposure and contract churn.
High estimated risk can coexist with zero confirmed defects. Inspect triggered rule
IDs and facts; do not turn rule triggers into F-number findings or criterion failures.
Missing bindings reduce confidence, not measured exposure; unresolved expressions
never count as callers. Test/support changes are not runtime test coverage.
A caller alone is not a bug: a finding
must explain the changed behavior/contract, affected consumer, consequence and
supporting source/diff/test evidence. Stop with an explicit gap when resolution
needs unbounded work.

The scope-pinned `--findings` envelope optionally accepts `risk_assessment` with
`rating` (unknown/low/medium/high), `confidence` (low/medium/high), `coverage`
(complete/partial/unavailable), `rationale`, common-contract `evidence`, and
`limitations` (a string array). Low requires evidenced, complete selected-scope
inspection, not an empty findings list. Partial/unavailable coverage needs explicit
limitations. An evidenced Medium/High estimate does not require an invented defect;
the assessment cannot downgrade known risk findings. The default versioned rubric
and optional `--risk-profile <JSON>` are documented in `atomic-audit/RISK.md`.
These remain report-local judgments, not compiler proof or signed approval.
Human terminal review animates “Thinking...” during recorded analysis; JSON and
pipes stay clean. This indicates actual bounded analysis, not a model invocation.

A review request authorizes diagnosis, not remediation. Identify what is missing,
sloppy or risky, present numbered evidence-backed findings, then stop. Proposed
corrections are recommendations only; do not implement them, rewrite criteria,
create remediation intents, refactor code or repair the environment without a
separate explicit request.

Keep investigation proportional: reuse the CLI scope/evidence, inspect changed
code and the most relevant requirements/callers, and run only focused checks
needed to substantiate a finding. Do not launch full-workspace suites, repeated
builds, exhaustive dependency scans or debugging loops to make failures pass.
A failing check is evidence to report, not an instruction to fix it. If further
certainty needs substantial work, report the risk, confidence and coverage gap
instead. Stop after the three bounded passes (or explicit blockers), with a
concise graph/findings summary and observed verification. No automatic fix phase.

## Prepare a review intent for human approval

A view argument alone remains a local snapshot audit. When asked to publish or
prepare work for human review, **create and fill the review intent**, rather than
stopping at a report or an unfilled scaffold. Follow the complete
[review-intent workflow](references/review-intent.md), using the existing CLI:

```sh
atomic review publish --source <source-intent> --json
atomic review publish --source <source-intent> --change <hash> --findings <observations.json> --json
# If recorded content drifted after a prior signed approval:
atomic review publish --source <source-intent> --fresh --json
```

When `--change` is omitted, `--source` binds automatically to the source's
single unambiguous recorded governing change on its assigned active view so
change-level UIs match the retained review, and falls back explicitly to the
source's recorded view snapshot when zero, multiple, or ambiguous governing
changes exist (preserving human-authored work with no fabricated `plan_id`).
For a source that is already signed `done`, calling `review publish --source`
(with or without `--change`) inspects and returns the matching retained signed
review (including a signed view-snapshot review whose `members` cover that
governed change) without rewriting history. If later recorded content drift
makes prior signed coverage inapplicable, start a new review with `--fresh`;
old signed reviews, subjects, and approvals remain immutable and `--reopen`
remains strictly for unsigned `done` recovery.

Use the returned `review.intent`, `review.path`, `review.subject` and
`review.report_hash`. Reuse an explicitly supplied review intent; do not create a
feature/bug intent, hand-author the review scaffold, or duplicate review work.
The generated review stays `in_progress`; linked work stays `needs-review` (or
retains its prior signed `done` revision during a `--fresh` post-drift review
until the new approval lands).

Read the retained report and the generated Markdown, then fill the agent-owned
criterion tasks with actual judgments, rationale and evidence, and mark
tasks `status=done` only after assessment. The `::review-card` leaf identifies
the original work criterion, its evidence bundle and result digest. Set `outcome=met`
only when its retained evidence supports that exact criterion, with nonempty
`rationale` and `evidence`; use `unmet` for an evidenced failure. Do not turn a
completed audit or measured metric into an automatic met judgment. Preserve generated IDs, definitions,
`reviews` links and pinned subject. Do not add `why`, constraint or scope
sections. Do not convert unknown coverage into passing implementation claims.
Leave human approval and high/critical acceptance to the human command. Persist edits
with `atomic vault sync`, then inspect with `atomic intent show <review-intent-id>`.

Every original AC remains a review obligation even when machine observations are
unavailable. Exact criterion evidence anchors select supporting observations;
task-file overlap alone is not a link. Missing baselines do not invent deltas,
and audit execution is not a passing verdict. Full omission reasons remain in
the retained subject's `criterion_review.diagnostics`, not a second checklist.

Draft cards have no human approval. `publish <id> --approve` signs the exact
criterion/task/card-result judgments; prefilled approvals and incomplete or
unevidenced judgments refuse. All original AC judgments must be complete and
evidenced before the human can complete the source intent. Historical signed
reviews keep their original surface; do not rewrite them in place.

### Human-readable handoff

Generate the existing HTML review for the same source/target, or provide its exact
command so the human can open it:

```sh
atomic review --view <recorded-source-view> --html
```

For a saved HTML file without opening a browser:

```sh
atomic review --view <recorded-source-view> --html --no-open --output <artifact-path>/review.html
```

Use `atomic intent show <review-intent-id>` for the review intent's human-readable
checklist. For a snapshot or change, use the matching `atomic review --view <view>
--html` or `atomic review --change <hash> --html` selector instead of inventing a
destination. Keep HTML/export artifacts outside candidate files. HTML generation
does not grant approval; if source context changes, do not present a regenerated
report as the original pinned evidence.

Finish by returning the review ID/path, linked work, evidence completed or
blocked, high/critical items needing acceptance, the HTML path or command, and
the exact human approval command:

```sh
atomic review publish <review-intent-id> --approve --identity <local-identity>
```

Only when needed, show one `--accept-finding 'F<number>=<human rationale>'` per
outstanding high/critical finding. The human supplies the rationale; the agent
must not accept it for them. Omitting `--identity` uses the configured default.
Do not run approval, mark human criteria met, or mark the review/linked work done
as part of preparing this handoff. A generic review request is not authorization
to approve on the human's behalf. No extra agent/model phase is started.

Old signed evaluation artifacts remain inspectable, but their generation routes
are not the new review workflow. Recording follows normal hooks, not an extra
publication orchestration. Local native insertion consumes the
explicit signed approval of content without an agent session, session-end proof,
allowlist or separate authority grant. Re-recording and vault metadata do not
invalidate content approval. Changed content needs review, not history repair.
Remote/server authorization and strict original-capture verification remain
separate; review approval does not itself insert, push or grant remote access.

Never change work-intent criteria to hide code shortcomings, silently weaken
policy, or treat a signature as proof that tests ran or code is defect-free.
Publication remains separate from insertion and push. Normal agent hooks own
recording actual code/provenance; no extra agent phase belongs in this skill.
