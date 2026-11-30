# Human review workflow

Implementation and review are separate work items. Features and bugs hand off in
`needs-review`; publishing creates an `in_progress` review intent with explicit
links to the work it covers. It does not claim that a human has reviewed it.

## Open a review

```sh
atomic review publish --view draft
# Or compare the candidate with its destination:
atomic review publish --from draft --to dev
# Or review one recorded change, optionally including scoped observations:
atomic review publish --change HASH --findings observations.json
```

`--dry-run --json` previews the retained subject and generated Markdown without
creating a review. Ordinary publication needs no evaluation JSON or signing key.
Work links come from the report's intent context, never from file-name overlap.
Linked work must be ready for review; unrelated completed work is not completed
again. An identical open review is reused rather than duplicated.

The generated `.vault/intents/<uid>/intent.md` uses the directive template in
`atomic-repository/vault/templates/review.md`. It contains:

- A `review-subject` reference to the exact retained report and source context.
- One or more `reviews` references to features/bugs and their pinned revisions.
- Evidence tasks and acceptance criteria for the three review passes, the work's
  criteria, and diagnostics/limitations.
- Additional approval items for outstanding high/critical findings.
- An explicit human approval item.

There is no `why`, constraint, or scope boilerplate. Each linked work intent owns
its own rationale. The complete JSON evidence remains in the vault at
`review-workflows/<subject-hash>/subject.md`; priority findings are only a filter,
not a replacement for that report.

## Prepare the evidence

The inspecting agent fills the review's evidence criteria with `status=met`,
`verifiedBy`, and `evidence`, and marks the corresponding tasks `status=done`.
Keep the generated check definitions and work links intact. Record unknown or
unavailable coverage honestly; do not claim checks were run when they were not.

```sh
atomic vault sync
atomic intent show REVIEW_ID
```

Sync compares the authored body and frontmatter, not generated export headers
such as `content_hash`, `created_at` and `updated_at`. A successful sync does not
need to rewrite those headers on disk. Approval uses that same synchronized-
content check; stale generated timestamps or equivalent frontmatter formatting
are not unsynced edits. Actual authored edits still require sync, and approval
retains exact observed disk-byte leases to avoid overwriting newer external work.

Human approval and finding-acceptance items remain for the approval action.
Editing a checkbox, assigning an identity, or running an analyzer is not approval.

## Open the human review

The preparing agent should return the review ID, linked work, completed or
blocked evidence items, and any high/critical findings requiring acceptance.
Use the existing HTML review with the same source and target:

```sh
atomic review --from draft --to dev --html
```

Or save the HTML without opening a browser:

```sh
atomic review --from draft --to dev --html --no-open --output <artifact-path>/review.html
```

For a snapshot or change, preserve its `--view` or `--change` selector instead.
Use `atomic intent show REVIEW_ID` for the review intent's checklist. The agent
can generate the HTML or supply the exact command for the human to run. Export
artifacts outside candidate files, and identify any drift from the retained
report; opening HTML does not approve the review.

## Approve explicitly

```sh
atomic review publish REVIEW_ID --approve
atomic review publish REVIEW_ID --approve --identity reviewer
```

Approval always names exactly one review intent. The command uses an existing
default local identity or the exact identity selected with `--identity`; it does
not create credentials, grant trust, or alter the configured default.

Every outstanding high/critical finding requires an additional, specific risk
acceptance, including a nonempty rationale:

```sh
atomic review publish REVIEW_ID --approve --identity reviewer \
  --accept-finding 'F2=Exposure is bounded and the migration is scheduled'
```

Repeat `--accept-finding` for each required finding. Finding numbers are local to
the pinned report. Wildcards and blanket `--yes` risk acceptance are not allowed.
Acceptance does not erase a finding, reduce its severity, or assert it was fixed.
High estimated risk is distinct from a confirmed high-severity finding.

The approval assigns the review to the selected identity and retains a signed
decision. The review and all linked work advance to `done` in one database
transaction, with fresh completion attestations. Original implementation
attestations remain in immutable history; work authorship is preserved.

Changed reviewed content, changed linked intent revisions, incomplete review
evidence, invalid signatures, missing acceptances, and unsynced editor changes
reject approval without partial database completion. Recording only the selected
review's lifecycle or changing history structure without changing content does
not recursively require review of the review itself.
If the process stops after the database commit, repeating the same approval
resumes its leased disk effects; newer external edits are never intentionally
replaced by retained old bytes.

```sh
atomic review publish inspect
```

Inspection includes the retained, signature-verified approval documents. A signed
approval authenticates the identity's declaration—not attention, understanding,
independence, or defect-free code. Publication and approval do not insert or push.

## Insert the approved content

```sh
atomic insert view <source> --to <target>
```

For local native insertion, the explicit signed human approval is sufficient.
There is no agent-session, session-end attestation, signer-allowlist, delegation,
or separate authority-grant prerequisite. Native insertion verifies the approval's
signature, project and approved content, then retains its hash in operation
evidence and reports `Approved content verified`.

Paired-view approvals record the reviewed file transitions: paths, bytes, kinds
and modes. Insertion checks the actual prospective result, not change IDs, view
Merkles, source labels or agent-capture structure. Review/vault metadata and
equivalent re-recordings do not invalidate approval. Unrelated target files can
advance; changes to reviewed paths or incomplete/unapproved results require a
new content review. Do not amend or restructure history just to satisfy a review
scope check.

Existing approvals and snapshot-only reviews retain their full application-
content identity and remain usable without rewriting old evidence. `.vault`
lifecycle files are not application content. Draft insertion remains local.
Plain native VCS use without a published review workflow does not require
creating one or creating an agent session. Once a native review workflow is
published, shared insertion checks for approved content; pending review or a
content mismatch produces a direct review/content error, not capture-policy
instructions.

Explicit legacy evaluation and retrospective signing routes remain compatibility
tools with their own policy. Strict original-capture verification and remote/
server authorization are separate boundaries; a native approval is not presented
as an original session attestation and does not grant remote permissions.
