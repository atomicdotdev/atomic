# Review service migration

The complete CLI workflow is now available alongside generation. See
[REVIEW-API.md](REVIEW-API.md) for rendering, source preparation/open/get, explicit
local approval, historical inspection, cleanup, Node integration and retry fences.

`ReviewService.GenerateReview` **replaces** `TriageService.GenerateTriageReview`.
The old RPC and report messages are removed, not retained as parallel endpoints.
The active protocol revision is **3**; update bindings and transport negotiation
alongside the RPC migration. The revision-2 enum value remains addressable for
historical descriptors, but is not the current protocol version.
`TriageService.ListTriageCandidates` is unchanged.

The generator and typed AST now live in `libatomic::review`, extracted from
`atomic-cli/src/commands/review`. `ReviewRequest` and `ReviewReport` are the
shared Rust models. The CLI no longer owns a separate analysis implementation.
Pure terminal/HTML projections moved with the AST; argument parsing, progress,
file loading, browser opening and actual output remain CLI responsibilities.

## Callers

- Invoke `/atomic.ReviewService/GenerateReview` through tonic or
  `LocalService::call` (also used by embedded Node bindings).
- Request the `review.read` capability instead of `triage.read` for this method.
- Supply exactly one of `change`, `intent`, `turn`, `view`, or the `from_view` /
  `to_view` pair. Both view-pair fields are required together.
- With no selector, the existing explicit-context / unambiguous repository
  lifecycle-manifest / latest-change resolution applies. Forward
  invocation-owned `session_id` explicitly; the handler does
  not read its process's agent session environment.
- Send optional findings and risk-profile **JSON bytes**, never host file paths.
  Limits remain 1 MiB and 64 KiB respectively; scope/schema validation remains
  part of the shared generator. Empty documents are not treated as absent.
- Decode `report.payload` as `libatomic::review::ReviewReport` JSON when the
  envelope schema is `atomic.review.report.v1`. The report contains the current
  selection, recorded changes, analysis/metrics, conformance, risk, findings and
  graph; it is not the former triage walkthrough model. Honor its embedded
  `schema_version` and preserve source verification pins when forwarding it.

Generation is read-only and never signs, approves, inserts or pushes. It uses
the repository registry, existing operation gate and read-only repository open.

## CLI migration

Use `atomic review --from SOURCE --to TARGET [--json|--html]`.
The old `triage review [SOURCE] --into TARGET` spelling is a thin alias; its
default view-pair resolution is retained. `--walkthrough` maps to `--details`.
The old dashboard/walkthrough JSON and signed-export format are retired.
`--attest` and `--identity` on that alias now fail with guidance to use explicit
`atomic review publish` preparation/approval; they never silently sign a
different document.

External reactor/server and UI repositories must regenerate the descriptor /
bindings, register `ReviewImpl` under `ReviewService`, and migrate to this AST.
