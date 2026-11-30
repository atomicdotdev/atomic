# Prepare the generated review intent

Use this workflow when asked to publish or prepare a review for human approval.
An inspection-only request still returns inspection evidence without creating
work. Creating the review is not approval, and filling its checklist is not a
remediation phase.

## 1. Verify the CLI and select the exact scope

Read `atomic review publish --help` and `atomic intent show --help`. Use the
already selected executable consistently. If it lacks review-intent publication
or `--approve`, report the mismatch; do not silently install a binary or change
PATH. Do not create credentials, identities, grants, views or publisher agents.

If the user supplied a review intent, inspect and reuse it:

```sh
atomic intent show <review-id> --json
```

Otherwise, check `atomic intent list --review --json`, then create/open the
review with exactly one of the supported selections:

```sh
atomic review publish --from <source> --to <target> --json
atomic review publish --view <view> --json
atomic review publish --change <hash> --json
```

Use `--findings <file>` only with the supported change selection and real,
exact-scope observations. `--dry-run --json` is a preview, not creation. Never
substitute `atomic intent new`, write a custom review template, or require a
legacy evaluation JSON for this workflow. Do not split a comma-separated view
collection into separately approved scopes; the current CLI takes one view.

## 2. Read the generated work and its retained evidence

Publication JSON identifies `review.intent`, `review.path`, `review.subject`,
`review.report_hash` and `review.linked_intents`. Use the returned path under
`.vault/`; never derive the directory from a human display key. For an existing
review, use `atomic vault list --type intent --prefix intents/ --json` to locate
the actual entry and confirm its canonical identity.

Read the generated Markdown and its one `review-subject` reference. The subject
URN's hash identifies the retained evidence:

```sh
atomic vault show review-workflows/<subject-hash>/subject.md --json
```

Use that retained report, not an arbitrary current rerun, as the checklist's
evidence. Confirm its report hash, source/target context, explicit work links,
pass coverage, criterion assessments, diagnostics and numbered findings. Shared
files and matching view names are not substitutes for explicit `reviews` links.

## 3. Fill only the agent-owned checklist

The CLI generates tasks linked to acceptance criteria. Work through them using
the retained evidence; do not stop after generating the scaffold:

| Generated item | What to record |
| --- | --- |
| Anti-slop | Actual checks/findings, evidence references and unsupported or skipped coverage. |
| Intent conformance | Each referenced work criterion's declared status versus the report's assessment; explain unknown/unmet evidence without rewriting the work intent. |
| Blast radius / risk | Actual scope, affected consumers, risk basis, confidence and limitations; high estimated risk is not a high-severity defect. |
| Criterion assessment | Evidence for that exact referenced criterion and any unresolved conclusion. |
| Limitations | Diagnostics, warnings, unperformed checks and pending work outside the reviewed snapshot. |
| High/critical acceptance | Leave unmet/open for the human. Present the exact finding number, ID and evidence. |
| Human approval | Leave unmet/open for the human. |

For an agent-owned criterion whose stated assessment work has actually been
performed, preserve its generated ID/text and fill all three attributes:

```markdown
:::acceptance-criterion{#<existing-id> status=met verifiedBy="<actual assessor or check>" evidence="<retained report/finding/criterion reference and observed result, including limitations>"}
<Keep the generated criterion text unchanged.>
:::
```

Mark the corresponding existing `:::task` as `status=done`, preserving its ID,
`criteria` mapping and text. Completing an assessment can record an unknown or
unmet implementation result; it does not turn that result into a pass. If the
assessment itself cannot be supported, leave the item incomplete and explain the
blocker. Never bulk-check items just because the CLI ran, fabricate test results,
or replace missing evidence with a generic "reviewed" label.

Edit Markdown with the file-editing tool, then persist and inspect:

```sh
atomic vault sync
atomic intent show <review-id>
atomic intent validate <review-id>
```

An unsigned preparation can still report missing `attributedTo`/`proof`; report
that honestly. Fix any actual structural/evidence errors, but do not manufacture
approval to make validation green. The review stays `in_progress`, linked work
stays `needs-review`, and the reserved human items stay unmet/open. The normal
feature/bug handoff sequence is not the review's completion sequence: do not set
this review to `needs-review`/`done` or use `intent attest` as human approval.

Do not remove or redefine generated checks, change the subject/work links, or
add why, constraint or scope sections. If code or linked revisions changed,
report staleness and use a newly requested publication rather than patching pins
or applying fixes as part of the review.

## 4. Provide the human view and approval handoff

Use the existing HTML command with the same source and target:

```sh
atomic review --from <source> --to <target> --html
```

If opening a browser is inappropriate, return that exact command, or save the
HTML to an artifact path outside candidate files:

```sh
atomic review --from <source> --to <target> --html --no-open --output <artifact-path>/review.html
```

For snapshot/change selections, use the matching `--view <view> --html` or
`--change <hash> --html`; preserve any applicable findings input. Do not invent a
target, widen a change to a whole view, or invent `atomic intent show --html`.
HTML is the code-review evidence view; `atomic intent show <review-id>` is the
human-readable review-intent checklist. A rerun can be newer than retained
evidence, so identify drift rather than claiming they are identical.

End with the review ID/path, linked work, prepared/blocked checklist items,
outstanding high/critical findings, HTML file/link or exact command, and the
human's explicit next action:

```sh
atomic review publish <review-id> --approve --identity <local-identity>
```

`--identity` is optional when the human wants their configured default. Each
outstanding high/critical finding additionally needs its own
`--accept-finding 'F<number>=<human rationale>'`; do not fill or execute those
acceptances for the human. Finding numbers belong to this retained report.
Neither `--yes`, HTML export, agent evidence nor an author attestation supplies
human consent. No automatic approval, insertion, push, add or record occurs.

After explicit human approval, a separately requested local native insertion
consumes that approval by content—not by identical change hashes or an agent
session. Neither review preparation nor native insertion requires an agent work-
start receipt; the authoring skill's receipt gate is for implementation work.
Missing capture links remain labelled provenance limitations, not a reason to
fabricate links or block native content acceptance. Do not create a session,
end a coding chat, issue authority grants or
restructure history to make insertion pass. Paired-view approvals allow unrelated
target changes while checking the reviewed file transitions; metadata-only
changes do not require another review. Actual changed/unapproved content needs
an updated review. Remote/server permissions remain separate.
