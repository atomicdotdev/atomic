# Complete review API for Node and editor hosts

The CLI and bindings share `libatomic::review::workflow`; the protobuf handler
and `LocalService::call` expose the same operations. No CLI process, daemon,
JavaScript signing implementation or second review pipeline is required.
The contract changes are additive to revision 3. Consumers must regenerate their
codecs from the **new runtime's** `FILE_DESCRIPTOR_SET` / `descriptor()`.

## Operation inventory

All methods are under `/atomic.ReviewService/` and require an explicit resolved
repository reference. Reads require `review.read`.

| Method | CLI equivalent | Result |
| --- | --- | --- |
| `GenerateReview` | `review --json` with any existing selector | `atomic.review.report.v1` AST |
| `RenderReview` | `review [selectors] [--details|--html]` | text or self-contained offline HTML |
| `PrepareSourceReview` | `review publish --source ID [--change H] [--fresh] --dry-run --json` | pinned subject, template, subject reference/report hash, optional `existing_review` |
| `FindSourceReviews` | shared retained-review lookup for `(source, optional change)` | `atomic.review.lookup.v1` (matches exact change reviews and signed view-snapshot reviews covering that change) |
| `OpenReview` | storing the prepared source review (or reusing an existing signed/open review) | `atomic.review.open.v1` |
| `GetReview` | reading the generated review intent and retained subject | `atomic.review.detail.v1`, current source hash, subject reference |
| `ApproveReview` | `review publish REVIEW --approve --identity NAME` | `atomic.review.approval-result.v1` |
| `InspectReviews` | `review publish inspect` | `atomic.review.inventory.v1` |
| `CancelReviewJob` | `review publish --cancel UUID` | `atomic.review.legacy-job.v1` |

`PrepareSourceReview` accepts `source_intent`, optional `change`, optional
findings JSON **bytes** (1 MiB; requires a change), and optional `fresh`
(default `false`). When `change` is omitted and the source has a single
unambiguous recorded governing change on its assigned active view, it binds to
that change; otherwise it falls back to the source's assigned recorded view
snapshot without fabricating change authorship. An explicit `change` always
requires unambiguous matching governance. For a signed-done source with
`fresh: false`, `PrepareSourceReview` returns the matching retained review's
immutable subject plus `existing_review` (`atomic.review.retained.v1`) rather
than failing "already done"; forwarding that subject to `OpenReview` returns
the retained signed review with zero mutations. When later content drift makes
old signed coverage inapplicable, pass `fresh: true` to prepare and open a new
review while retaining all prior signed artifacts unchanged. `FindSourceReviews`
exposes the same shared lookup rules (matching exact change-pinned reviews and
verified signed view-snapshot reviews whose `members` contain the governed
change, together with `signature_verified` and `currently_applicable`).
`OpenReview` takes the exact returned subject, not a new set of selectors, so
the persisted review cannot silently differ from the preview. Unsupported
schemas, duplicate-key JSON and documents above 256 MiB fail explicitly.

Rendering accepts the existing selection model, not an arbitrary caller-authored
AST. HTML source reads, escaping, and freshness checks stay in Rust. The nested
selection may omit its repository; a supplied reference must match the outer
one. `format` must explicitly select text or HTML. The host owns file saving,
browser opening, VS Code webview CSP and navigation. No output filename or host
input path is accepted by these methods. Existing selector, findings/risk bounds,
explicit session-context and analysis limitations remain unchanged.

## Trusted-local mutations and exact retries

`OpenReview`, `ApproveReview` and `CancelReviewJob` are **LOCAL-only**. They require
`review.write` and `working-copy.write`; legacy credential retirement also
requires `identity.admin`. No sandbox or remote identity is entitled to use a
server's signing keys or materialize its vault files. Transports must enforce the
descriptor caller/scope/capability annotations. The handlers additionally reject
bearer/sandbox credential metadata rather than upgrading it to local authority.
`LocalService` is for an already trusted local application, not an authorization
layer for untrusted webviews, plugins, sandboxes or network clients. The embedded
dispatcher stamps a private in-process request context for these mutations;
bare tonic/network requests are refused even when they omit authentication
headers. A header cannot manufacture local signing authority. Rust hosts can
use the typed workflow APIs or trusted `LocalService` directly.

Every mutation requires `RequestMeta.request_id`, a canonical UUID v4. Retain the
same complete request, including optional observation time, when retrying. The
service persists request fingerprints and outcome receipts in the repository,
scoped to the local working root and method. Exact repeats return the original
outcome with `ResponseMeta.replayed`; different inputs under the same ID fail
with `IDEMPOTENCY_MISMATCH` (`AlreadyExists`). Prepared receipts resume the pinned
domain operation if a response was lost after mutation. A replayed result is a
historical outcome, not a fresh assertion that the working copy is unchanged.
The per-repository serialization guard belongs to the blocking task, so caller
cancellation cannot release it while work is still running.

Approval requires all of:

- The exact `review_intent`.
- An explicit existing local `identity` name (the CLI may resolve its configured
  default before calling the shared API; the RPC never silently selects one).
- `expected_subject` and `expected_review_source_hash` from `GetReview` after
  judgment authoring/sync. A changed review is refused, not silently approved.
- `confirm: true`, supplied only by an explicit human action.
- The exact map of required finding-specific `accepted_findings`, with nonempty
  rationales. Neither HTML, a stored identity nor an analyzer result is consent.

Judgment authoring remains the existing vault intent editing/sync operation;
`GetReview` exposes its stored Markdown, node and revision rather than introducing
a second editor document format. Private keys and passphrases never cross the
binding; Rust loads the selected identity from the existing local store. Locked
or unavailable keys fail normally. Source signature verification, original AC
links, subject freshness, additional finding acceptance, immutable approval
history and filesystem/database leases remain enforced. Approval never records,
inserts or pushes. Legacy cancellation verifies the signed ownership document
before revoking a delegation/retiring its owned key, and cannot resume a job.

## nodeatomic integration

`nodeatomic` already exports the raw `call` dispatcher. Its current
`scripts/generate-proto.mjs` explicitly allowlists message names, and its
`AtomicRepository.generateReview` only wraps generation. Merely replacing the
runtime or rerunning that unchanged allowlist will **not** add the other methods.
The consumer must add the new request/response messages to that list (and thin
repository wrappers), or derive this service's message closure from the runtime
descriptor instead:

```js
const review = root.lookupService('atomic.ReviewService');
for (const method of review.methodsArray) {
  method.resolve();
  visit(method.resolvedRequestType);
  visit(method.resolvedResponseType);
}
```

After generating matching codecs, a thin Node wrapper can prepare/open without
reconstructing the authority-bearing JSON through JavaScript numbers:

```ts
const prepared = proto.PrepareSourceReviewResponse.decode(await call(
  '/atomic.ReviewService/PrepareSourceReview',
  proto.PrepareSourceReviewRequest.encode({ repository, sourceIntent }).finish(),
));
const openRequest = {
  repository,
  meta: { requestId: crypto.randomUUID() },
  subject: prepared.subject, // forward the original schema-tagged bytes unchanged
};
const opened = proto.OpenReviewResponse.decode(await call(
  '/atomic.ReviewService/OpenReview',
  proto.OpenReviewRequest.encode(openRequest).finish(),
));
```

Use `GetReview` to populate the AC-oriented editor and retain the returned
revision pins for a human-triggered approval. Parse JSON losslessly where 64-bit
values matter for display; never parse/stringify a subject as an authority-token
transport. Keep `VersionedBytes` intact. Use `RenderReview` for existing offline
HTML or the AST for native VS Code trees/diagnostics/webviews. Do not rerun generic
pass checklists or create a spanning view approval: existing view conformance
already reports signed source-intent coverage.

This producer change does not edit nodeatomic/Catalyst source, replace a loaded
runtime or build an editor UI. Those consumers must load a newly built/released
Node-enabled runtime and update their generated message surface.

## Verification

The producer's `review_workflow_service_test` covers embedded read/mutation
parity, exact pins, retries, explicit confirmation and legacy cleanup. The Node
smoke test loads a real addon and obtains all codecs from its runtime descriptor:

```sh
cargo build -p libatomic --features node
ATOMIC_REVIEW_NODE_ADDON="$PWD/target/debug/liblibatomic.dylib" \
ATOMIC_REVIEW_NODE_PACKAGE="$HOME/Projects/nodeatomic/package.json" \
  cargo test -p libatomic --test review_workflow_service_test \
  node_descriptor_client_consumes_the_complete_review_surface -- --ignored
```

Use the platform's actual Cargo library filename on Linux/Windows. The command
does not install/overwrite a runtime or modify the consumer checkout. Full review
inspection explicitly enables the same historical SHACL policy engine as the
CLI, including in standalone/Node builds; libatomic declares Rust **1.98** rather
than depending on accidental CLI feature unification.
