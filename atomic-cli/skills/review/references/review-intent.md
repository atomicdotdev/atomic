# Prepare one source-intent review

Review work is organized around the source intent's original acceptance criteria.
It is not a remediation phase, generic analysis checklist or view-wide approval.

## Select the source and reuse existing work

Read `atomic review publish --help`. Do not install another binary, create
credentials, grants, views or publisher agents. Check existing review work first:

```sh
atomic intent list --review --json
atomic review publish --source <source-intent> --json
# Explicit change selector and exact-scope findings:
atomic review publish --source <source-intent> --change <hash> --findings <observations.json> --json
# Fresh review after recorded content drift invalidates a prior signed approval:
atomic review publish --source <source-intent> --fresh --json
```

By default, `--source <source-intent>` binds to the source's single unambiguous
recorded governing change on its assigned active view so editor change UIs match
the retained review. When zero, multiple, or ambiguous governing changes exist
(for example human-authored work with no `plan_id`), it falls back explicitly to
the source's assigned recorded view snapshot without inventing agent capture or
change authorship. Optionally select one recorded change with `--source
<source-intent> --change <hash>` and supply exact-scope `--findings <file>`; an
explicit change must always have unambiguous recorded governance for the source
(shared file paths never establish ownership). Only the named source receives
judgments. `--dry-run --json` previews without storing. Never substitute a
handwritten template or legacy evaluation JSON. A source with an existing open
review must reuse it; stale open work must be resolved or iceboxed rather than
silently overwritten.

For a source intent already signed `done`, calling `review publish --source`
(with or without `--change`) returns the matching retained signed review
(exact change-pinned review or signed view-snapshot review whose retained
`members` include that governed change) without erroring or rewriting signed
bytes. If later recorded content drift makes old signed coverage inapplicable,
use `--fresh` to open a new `in_progress` review while keeping all historical
signed reviews, subjects, and approvals immutable; insertion stays fail-closed
until the fresh review is approved, and `--reopen` still refuses verified signed
approvals.

## Judge each original acceptance criterion

Creation returns `review.intent`, `review.path`, `review.subject` and
`review.report_hash`. Read the returned file under `.vault/` and its retained
`review-workflows/<subject-hash>/subject.md`; do not infer paths from display keys.

Each original acceptance criterion has exactly one judgment task. Its pinned
evidence bundle includes original evidence anchors, applicable audit/metric
observations, and the report's structural KG and blast-radius context. These are
supporting evidence, not separate judgments or checklists. Missing observations
and unsupported analysis remain limitations; they neither remove an AC nor pass it.

Keep task IDs, original criterion links, text and result pins unchanged:

```markdown
:::task{#<existing-task-id> status=done criteria=urn:atomic:ac:<original-criterion>}
<Keep the generated criterion and pinned evidence unchanged.>
::review-card{intent=urn:atomic:intent:<source> criterion=urn:atomic:ac:<original-criterion> card=<retained-evidence-bundle> result=<retained-result-digest> outcome=met rationale="Why the evidence establishes this original criterion, including analysis limitations" evidence="Exact retained evidence inspected"}
:::
```

Use `unmet` for established failure; leave incomplete/unknown judgments pending.
Never bulk-pass because a tool ran, invent test results or prefill `approvedBy`.
Do not run reviewed code during evidence export or apply implementation fixes as
part of review. Edit with the file-editing tool, then inspect the persisted work:

```sh
atomic vault sync
atomic intent show <review-id>
atomic intent validate <review-id>
```

Missing `attributedTo`/`proof` on an unsigned draft is not human approval. The
review stays `in_progress` and the source stays `needs-review` until the human
acts. Do not use `intent attest` or manually change statuses to supply consent.

## One explicit human approval

Present the review ID/path, source intent, criterion judgments, limitations,
outstanding high/critical findings and the evidence viewer command:

```sh
atomic review --view <recorded-source-view> --html
atomic review publish <review-id> --approve --identity <local-identity>
```

The identity is optional when the human selects their configured default. Each
outstanding high/critical finding also needs
`--accept-finding 'F<number>=<human rationale>'`. Do not supply those acceptances
or execute approval for the human. Numbers are local to the retained report.

Approval signs the exact implementation/evidence/review bindings and completes
the review and its one source intent atomically. It preserves implementation
authorship, archives prior attestations and retains signature, freshness and
filesystem/database lease checks. Retrying reuses the retained signature.
Recording uses the normal workflow/hooks; approval does not automatically record
unrelated vault edits, insert or push.

## Views validate state; they do not create review work

`atomic review --view <view>` and `atomic review --from <source> --to <target>`
inspect recorded state, included intents and `conformance.approved_reviews`.
Coverage reuses retained signed source-intent judgments. Missing/stale coverage
is explicit, and recorded content drift conservatively invalidates coverage.
No spanning review intent, duplicate AC judgment or additional human approval
is generated for a view. HTML/JSON export is never consent.

Historical signed subjects, approvals and decisions remain inspectable through
`atomic review publish inspect`. They are not converted or re-signed in place,
and their old multi-intent/evaluation workflows are not available for new generation.
