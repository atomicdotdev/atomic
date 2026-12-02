# Human review workflow

Each source intent has one focused review organized around its original
acceptance criteria. Implementation hands off at `needs-review`; review
preparation is not human approval.

## Open and prepare a source review

```sh
atomic intent list --review --json
atomic review publish --source SOURCE_INTENT --dry-run --json
atomic review publish --source SOURCE_INTENT --json
# Optional exact change/observations; recorded governance must match the source:
atomic review publish --source SOURCE_INTENT --change HASH --findings observations.json
```

The generated review has one `reviews` link, one pinned `review-subject`, and one
judgment task per original AC. It does not duplicate the original AC definitions
as review ACs or generate generic pass, limitations, finding or approval tasks.
It contains no why/scope/constraint boilerplate: the source owns its rationale.
An identical open review is reused. A different open review for the same source
must be resolved or iceboxed before generating another; it is never overwritten.

By default, the source intent's assigned recorded view supplies the analysis
snapshot. The explicit source selects the original ACs to judge; it does not
claim agent governance or attribute every file in the view to that source.
Human-authored work therefore needs no fabricated agent session or capture.
Optional `--change` requires unambiguous recorded governance for the named source.

The retained subject at `review-workflows/<subject-hash>/subject.md` binds the
report, source revision, original criteria, declared evidence, audit/metric
observations and structural KG/blast-radius context. Existing analysis supports
the AC judgments rather than creating another checklist. Missing observations
remain limitations; they do not remove an original AC or automatically pass it.

Fill each existing task's typed `::review-card` judgment: `outcome`, `rationale`
and `evidence`. Keep its task ID, criterion link, generated text, evidence bundle
and result digest unchanged. Mark a task `done` only after an evidenced judgment.
Use `unmet` for established failure; incomplete/unknown judgments block approval.
An analyzer running or metric being measured is not a verdict. Never prefill
`approvedBy` or approve on behalf of the human.

```sh
atomic vault sync
atomic intent show REVIEW_ID
atomic intent validate REVIEW_ID
atomic review --view RECORDED_SOURCE_VIEW --html
```

The review stays `in_progress` until approval. A rerun may be newer than retained
evidence; disclose drift rather than claiming equality. HTML export is not consent.

## One explicit human approval

```sh
atomic review publish REVIEW_ID --approve --identity reviewer
# Each outstanding high/critical finding additionally needs its own rationale:
atomic review publish REVIEW_ID --approve --identity reviewer \
  --accept-finding 'F2=Exposure is bounded and the migration is scheduled'
```

The command uses an existing identity and key, never creates credentials or
grants. It signs exact implementation/evidence/review bindings and completes the
review and its one source intent in a database transaction, retaining fresh
completion attestations. Original implementation authorship is preserved and
prior attestations are archived. A signature authenticates a declaration, not
reviewer independence, attention, test execution or defect-free code.

Changed recorded content, changed intent revisions, incomplete/unevidenced
judgments, invalid signatures, missing risk acceptances and unsynced authored
edits fail closed. Generated export headers and equivalent frontmatter formatting
are not authored drift. Exact disk-byte and database leases protect concurrent
edits. Retrying after a retained approval resumes its leased materialization
without creating a second signature or overwriting a third observed value.

Approval does **not** automatically record vault files, insert or push. Normal
recording/hooks own that boundary and cannot silently sweep unrelated notes into
a review-specific change. Local insertion independently verifies applicable
signed content approval and existing coverage for every included source intent.
One source's approval cannot authorize unreviewed neighbors. Approving a different
source changes its lifecycle metadata, not this source's judgments; that alone
does not force a redundant review. Compatible historical transition approvals
still allow unrelated target paths to advance.

## View review is state validation

```sh
atomic review --view draft --json
atomic review --from draft --to dev --html
```

These inspect recorded state and included intents, reusing signed source reviews
through `conformance.approved_reviews`. Empty coverage is explicitly missing or
stale, never inferred from an author's `done` label. Content drift conservatively
invalidates coverage. No spanning review intent, duplicated AC judgment or
additional human approval is generated for a view. Audit/metric and structural
analysis remain available as read-only evidence, not a second review ceremony.

## Historical artifacts

```sh
atomic review publish inspect
```

Old signed subjects, approvals and native decisions retain their original bytes,
signatures and verification rules. They are not converted or re-signed in place.
Multi-intent/view publication and legacy evaluation generation are not routes for
new review work. Remote/server authorization and strict original provenance
checks remain separate from human review consent.
