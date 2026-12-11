# Atomic RPC contract — revision 3

Revision 3 replaces the legacy triage-review RPC with the shared current
ReviewService AST. See [review migration](REVIEW-MIGRATION.md). Revision 2's
fencing, effect and caller restrictions below remain in force.

This specifies obligations for the generated adapters, middleware and domain
handlers. The protobufs expose targets, fences and permitted effects. The Rust
integration test `libatomic/tests/contract_test.rs` checks those declarations.
Payload validation, leases, transaction choice, filtering and replay enforcement
remain implementation work.

Grounding: `~/REACTOR_HANDOFF.md` §§2, 5, 9, 12 and the unified-service RFC D5–D8.
The legacy owner process/protocol is dismantled; its provenance/isolation
semantics survive. Atomic is a patch graph with view filters, not Git branches
or independent per-view databases.

## Four independent checks

| Declaration | Meaning |
|---|---|
| execution_scope | LOCAL daemon, REMOTE hosted server, or BOTH deployments |
| allowed_caller | Explicit eligibility of local, remote-identity, sandbox callers |
| required_capability | All listed permissions must be granted on this resource |
| effect | Maximum permitted storage, workspace, daemon and external effects |

Missing/UNSPECIFIED annotations fail closed. An endpoint may advertise fewer
methods but cannot expand caller eligibility or effects. The advertised matrix
comes from the descriptors. A client preflight does not replace server checks.

LOCAL does **not** authorize all callers reaching atomicd. The network listener
uses the same handlers, but local-only methods reject network principals even
if they possess similarly named capabilities. BOTH does not grant a sandbox
access to every repository operation. REMOTE is not used for sandbox data:
that would incorrectly exclude the serving local atomicd.

## Middleware and request metadata

- `GetCapabilities.protocol_version` is **3**. Every non-negotiation call must
  carry `x-atomic-contract-version: 3` in gRPC metadata. Missing or mismatched
  versions fail before dispatch. The old draft's removed flags must never be
  ignored and then applied as writes. This is a behavioral incompatibility,
  even though removed field numbers are reserved rather than reused.
- Local transport authenticates an OS principal; TCP authenticates over TLS;
  iroh authenticates its encrypted peer connection. Socket access alone grants
  no repository permission. Proxies preserve the originating principal, selected
  authority, version, request ID and correlation, with verified delegation.
- Sandbox credentials use `x-atomic-sandbox-token-bin` (binary metadata) on **all**
  sandbox calls, including Provenance/Vault/Knowledge/Attestation services. Other
  remote identities use `authorization: Bearer ...` with verified audience.
  Multiple/conflicting credentials are refused. A restricted token is never
  reclassified as an unrestricted remote identity. Body tokens are retired.
- Resolve credentials and check the method allowlist, resource grant and expiry
  before opening a repository or looking up replay results. A sandbox cannot
  cause arbitrary IDs to be opened. Revalidate grant/resource validity at
  publication, including expiry/revocation after time spent in a write queue.
- Observation timestamps remain caller supplied. Grant TTL, leases, deadlines,
  authorization and ingest time use the trusted server clock instead.
- Ordinary mutations require a nonempty UUID request_id. Responses carry
  ResponseMeta at field 100; refusals/errors echo in ResponseMeta/ErrorInfo.
  Replay keys bind authority, repository (or daemon/bootstrap namespace),
  principal/grant, method and request_id. Fingerprint canonical request contents;
  changed contents fail IDEMPOTENCY_MISMATCH. Replays require current authority.
  Reactor publish uses principal-bound event_id deduplication instead.
- Grant-admin replay is process-lifetime-only, matching ephemeral grants. The
  authorization registry stores token hashes; any cached issuance reply is held
  only in memory, never in a durable outcome/event log. Replacement, revocation,
  expiry or restart refuses stale issuance replay; local administration uses a
  new request ID to mint a fresh grant.
- Repository-write replay outcomes/outbox commit with the mutation. Filesystem-
  only/external operations use the daemon outcome ledger and explicit recovery;
  a request ID does not magically make filesystem or network effects ACID.
- Cancellation before publication performs no mutation. After a durable commit,
  a lost response is recovered by replay, not by repeating effects. Bounded
  stream/message/queue limits apply per principal; slow streaming cannot keep a
  writer open. Negotiate limits before allocating opaque payloads.

## Repeatable physical maintenance

`MaintenanceService.CompactDatabase` is an explicit exception to logical-mutation
replay/publication semantics. It changes the physical page layout of an existing
database without changing its logical records. redb performs its own internal
transactions; there is no Atomic replay receipt written into the database.
`RequestMeta.request_id` correlates an attempt and is echoed, with `replayed=false`.
A repeated request may run again and report different byte counts, including zero
reclaimed bytes. The CLI does not automatically retry a lost response.

Only local administrators with `maintenance.admin` may invoke it. The serving
transport must enforce caller identity and the descriptor allowlist before
dispatch; a sandbox working-directory path does not confer sandbox-token
authority. Compaction resolves that path to the canonical database without
opening a Repository or migrating it.

Acquiring the repository gate and exclusive redb file lock is bounded by
`ATOMIC_DB_LOCK_WAIT_MS`; a busy database returns UNAVAILABLE. Read paths which
do not use the repository gate remain protected by redb's file lock and may
fail/wait during maintenance. Cancellation while queued for the gate starts no
blocking work. Once blocking maintenance starts, that task retains the gate and
finishes independently of the RPC caller, including its bounded file-lock wait.
Persistent savepoints are preserved and reported as a precondition failure.
Successful byte counts are sampled before compaction and after closing redb;
other processes should remain idle until the command returns.

## Repository and workspace routing

RepositoryRef.authority selects an explicit configured authority; it is not an
arbitrary forwarding URL. repository_id resolves one authorized physical store.
Aliases are canonicalized; duplicate IDs at different stores are refused.
Normal handlers use the persistent owner and transactions, never per-request
Repository::open or an embedded-storage fallback.

ResolveRepository is a local **lookup**, returning RepositoryRef and WorkspaceInfo
(root, relative cwd, current ViewRef). It does not register, initialize, migrate,
repair, or align a tree. RegisterRepository is an explicit local administrative
mutation that verifies ownership and maps the repository/workspace; legacy IDs
are persisted to the registry/.atomic record. Schema migration is separate.

The CLI converts paths from its source subdirectory to workspace-root-relative
paths. Workspace IDs bind repository, root and current view; cross-repository
IDs are refused. No operation uses atomicd's cwd. Bootstrap Git import requires
an explicit destination when no RepositoryRef exists. Physical paths occur only
in locally authorized operations; content search paths are logical index filters.

### Embedded trusted-local client boundary

`SyncService/PreviewSyncIdentity` is implemented only by trusted in-process
`LocalService`; the network handler always refuses it. It reads public local
identity/configuration/delegation files and the configured remote using exactly
the shared transport selection/fallback policy. It does not open signing keys,
mint JWTs, contact a remote, initialize an identity store, or change configuration.
Its source/status/expiry are advisory local facts, never server authorization or
proof of private-key availability. Push rechecks credentials; a UI confirming a
displayed identity should pass that explicit name on push to avoid selection drift.
An unusable explicit identity never silently falls back to another principal.
The preview reports a non-secret `fallback_reason` when it selects a default
instead of an implicit candidate, distinguishing an absent server binding from a
missing or non-user server identity. In interactive-user previews, URL userinfo
is an intentional selector: a missing identity is reported instead of replaced.

Human-facing UIs request `interactive_user=true`: selection uses URL userinfo or
the matching server profile's user `identity`, then the global user default, not
`agent_identity`, `ATOMIC_AGENT_IDENTITY`, or subdomain name inference. An implicit
agent is not used when no user default exists. Explicit identity overrides remain
authoritative. The response echoes the applied policy; old SDKs must not be
mistaken for supporting it. This is a pre-operation choice shown to the human,
not an auth-failure fallback. Push/CLI/agent behavior is unchanged, and the UI
must explicitly pass the confirmed identity to sync.

`LocalService::call` is an in-process API for trusted applications, not another
network transport or an authentication-middleware bypass for RPC callers. Its
sync dispatch resolves a configured remote and caller-selected local identity,
then uses the shared `atomic-remote` client authentication policy before invoking
the existing SyncService handler. Push's optional `identity` field 15 and Pull's
optional `identity` field 11 select credentials only at that boundary; transport
handlers do not read ambient config, identities, signing keys, or delegations.

Native Push/Pull reject caller-provided `auth_headers` and `remote_url`. Headers
are minted internally and never returned through protobuf responses. Existing
transport clients continue resolving and supplying their own outbound headers;
transport method allowlists, principal/capability checks and authorization remain
unchanged. Push preserves its identity/keypair preflight; public pulls may remain
unauthenticated. All supported embedded repository operations require a reference
resolved by the same LocalService instance (or one of its clones).


## Sandbox grants and visibility

The issuing local admin supplies a stable ViewRef and an explicit capability
subset. The grant binds authority/repository/view ID, optional acting identity,
capabilities, and server-clock expiry. The only delegable tokens are:

```
sandbox.read  sandbox.submit
provenance.read  provenance.write  agent.checkpoint
vault.read  vault.write
knowledge.read
attestation.read  attestation.write
```

Never delegate repository.*, working-copy.*, view lifecycle, daemon, maintenance,
sync, Reactor, Git interop, or sandbox.admin rights to a sandbox token. If the
issuer cannot delegate a requested capability on that view, reject the grant.
An empty permission set is invalid; clients choose their desired subset.
SandboxOpened.repository has no workspace_id; sandbox requests containing one
are refused rather than interpreted as host workspace selection.

One live token per (repository, stable view ID); mint replaces, renew does not
change permissions/identity, close revokes. The grant registry is hash-only and ephemeral:
daemon restart invalidates them. Deleting a view invalidates its grants and
associated ownership; recreating the same name cannot recover that authority.
Reissuing a token does not claim previously local/foreign sessions. Session and
turn ownership checks use repository + stable view ID, never just a name.

For SandboxService, omitted target derives from the grant; other principals must
name one. An explicit target must equal the grant. For Vault/Knowledge/Attestation
requests the required view must match. Session/turn operations verify ownership,
even when the request has only a provenance/session ID. PrepareCheckpoint checks
explained changes, previous provenance and plan links; BindCheckpointHash must
refer to the prepared turn/attempt, never replace another SessionTurn.

Every requested inode/change/node is checked against the authorized **effective
filter**, including inherited dependencies, before returning content or metadata.
An inode is a domain handle, not a capability; knowing one or a hash grants no
access. QueryGraph filters nodes/edges/snippets and each plan step before external
inference. Provider calls may use authorized context only; read plans cannot
invoke maintenance, arbitrary paths or arbitrary network tools.

## Sandbox and vault writes

Sandbox SubmitChange parses and verifies schema, hash, dependencies, referenced
graph nodes, all path-bearing operations and reserved bookkeeping names. Validate
the effective snapshot, permissions and graph references again inside the short
publication transaction. Refusal leaves graph, view, vault and outbox unchanged.
Dependency closure is mandatory; a client flag cannot bypass patch correctness.

Publication may append global graph data and target-view membership: that is
Atomic's ambient graph model. It cannot promote into another view, overwrite
existing content-addressed objects, switch current_view, or materialize the host
working tree. Workspace refresh is a separate local authorization/lease.

**Vault writes from a sandbox are supported.** Direct VaultService CRUD/status/
link operations and submitted `.vault` edits both create target-view entity
revisions and update that view's index. Inherited entities are edited through
target-local revisions, deleted with target-local tombstones and linked only to
visible targets. Neither path replaces ancestor/sibling entities or indexes.
Represent visibility using Atomic's graph/revision model, not Git-like independent
vault copies. Writes require vault.write; SubmitChange requires it additionally
when a bundle changes `.vault`. Promotion is a separately authorized operation.

Direct RPC writes return the new ViewSnapshot in ResponseMeta. Reads/cursors are
view-scoped. InitVault creates view storage; it does not scaffold host files.
SyncVault imports host workspace files only for a local principal. ExportVault
reads the view and writes local workspace files only. Remote VM materialization
and file edits are client work; no VM path is interpreted as a host destination.

Attestation preparation returns public signing bytes under a read capability.
Recording verifies the supplied signature against the current target, expected
snapshot and signer authorization. Vault attestations are view-local. A sandbox
signer must match its acting identity; unbound grants cannot use daemon default
human keys. ExportProvenance returns unsigned data for caller-side signing.

PublishProvenance accepts a SessionTurn and expected_generation, not a caller-
supplied StoredProvenanceTurn. Derive state, counters and checkpoint attempts
server-side. Lifecycle stop/resume/abandon also require expected_generation.
Keep prepare/bind/acknowledge separate for crash-injection parity.

## Decoded change metadata

`RepositoryQueryService.GetChange` with `includes.metadata = true` returns the
versioned change bundle and an additive `ChangeMetadata` projection
(response field 11, projection schema version 1). Both derive from the same
atomic-core-loaded change; clients do not need a second binary decoder.

### Schema-5 change interchange

GetChange's `VersionedBytes` and SandboxService's `ChangeBundle` share one
version policy: actual ATOM schema-5 bytes are labeled **`atomic.change.v5`**;
historical payloads retain **`atomic.change.v3`**. This legacy label denotes the
older change container family, not an assertion that its ATOM header is exactly
3. Producers preserve the object's encoding and do not upgrade historical
payloads to manufacture a v5 label. These strings are independent of RPC protocol
revision 2 and `ChangeMetadata.schema_version` 1; neither revision changes here.

Sandbox bundle readers accept v5, legacy v3 and empty labels. For compatibility
with previously emitted bundles, v3/empty may also carry schema-5 bytes. A v5
label requires an actual supported schema-5 header; unknown labels and mismatches
fail. The outer label is never authority for graph or semantic interpretation:
atomic-core validates the hashed CODECS descriptor and content identity, while
repository import/submission verifies the claimed hash and capability gates
before persisting or applying the object. No lossy projection or tokenizer replay
is substituted for full change bytes. Native sync packs retain the same raw
ATOM object bytes; they do not use or require a protobuf envelope.

`DaemonService.GetCapabilities.features` includes **`change-format-schema-5`**
when the implementation supports graph-field v1, predictive ATSC v2 (frozen
predictor 1), authenticated CODECS and historical reads. This is a discovery
feature, not an authorization grant or automatic downgrade negotiation. Upgrade
readers before exchanging new objects; do not relabel or reencode a signed
schema-5 object to accommodate an older reader. Repository persistence still
uses `change-format-vnext` minimum version 3, a distinct on-disk capability.

See [the schema-5 wire contract](../../docs/CHANGE-FORMAT-SCHEMA-5.md) for exact
roles, masks, byte references, limits and authenticated interpretation rules.

The projection binds to `change_hash` and carries recorded AI vendor/model/tool,
request/session identity, all six token counters, exact micro-USD cost and actual
hunk/file-op paths. It excludes prompt/reasoning text, reasoning signatures and
arbitrary provider metadata. The separately requested full bundle remains the
complete change and is not a privacy-redacted replacement.

`ChangeMetadata.graph_summary` (field 6, additive within schema version 1)
exposes the native `atomic change` report: `vertices_added`, `edges_changed`,
uncompressed `content_bytes`, unique graph-op `files_changed`, and canonical
per-path `files` rows (`symbol`, `path`, `info`). Both the CLI and service use
`atomic_repository::triage::{count_hunk_atoms,hunk_display_summaries}`. Counts
follow the CLI's operation/span/edge-map conventions, not individual graph edges
or provenance DAG nodes; semantic file_ops do not inflate graph-op counts. Root
ops can have a `(root)` display row but do not count as a changed file. Preserve
uint64 precision and render strings as text. A present all-zero summary is an
empty graph change; absent summary means an older producer, not zero.

`GetChange.includes.blast_radius` opts into the additive `blast_radius` response
(field 12). It binds directly changed paths to the selected hash and observes
incoming `calls`/`includes` from a request-scoped syntax index of recorded files
visible in the selected Atomic view (the current view by default). Public API changes
are found by parsing the recorded before/after sources and matching changed
line ranges in both versions, including deletions. Callables use `<path>#<name>`
selectors, not persistent entity IDs or historical-line guesses. No working-copy source reads, KG
enrichment, co-change traversal or write-open occurs. The response is not a
historical dependency snapshot and says so explicitly. The selected view scopes
both historical reconstruction and current dependency context. Missing
parsers/content/definitions, ambiguity and analysis/display limits yield partial
coverage, never a private-change assertion. Results deduplicate file paths and
preserve hop 1 when a direct file also appears as a caller. No random impact or
confidence percentages are generated. Analysis is bounded to 100 direct paths
(2 MiB of combined before/after source each), 2000 displayed paths and 4000 file edges; common callable
names with more than 30 incoming callers are skipped with a coverage warning.

These are recorded attribution values, not billing/signature verification.
Preserve uint64 precision. A usage row with recorded zero remains zero; no row
or no metadata is not zero. Invalid costs are absent with a warning; legacy
recorded USD uses atomic-core's unit conversion, not model-price estimation.
Record indices are change-local occurrences, not cross-change identities.
Consumers aggregating across changes must deduplicate repeated request records,
surface conflicts and avoid guessing identities from a session ID alone.

## Change-local plan and intent context

`GetChange` with `includes.metadata` returns `intent_context` (field 13, schema
version 1), computed by `Repository::change_intent_context`. It binds to the
selected hash and preserves each actual `plan_id` declaration from covering
provenance graphs and matched indexed turns. Both provenance identity and
change membership must match a turn; a plan from another turn in the same
session cannot leak into the result. Current vault metadata resolves stable UID
and human-key aliases without turning aliases into false ambiguity. Unresolved
identity metadata does not erase a recorded plan ID. Multiple different
governors are returned as ambiguous rather than arbitrarily choosing one.

Changed intent documents and direct `committed_via` edit→selected-patch evidence
are returned separately as `associated_intents`, never promoted into a missing
governing `plan_id`. In particular, the vault manifest's session/turn at intent
creation records creation provenance, not governance. The lookup never
backfills old graphs, reparents sessions or signs anything. Identity/title/path
metadata comes from the current vault, not a historical or view-isolated intent
snapshot. `validation_status=not_checked` explicitly means no SHACL, signature
or repository-wide one-to-one validation ran. Missing metadata is not failure.
The read is bounded to 32 covering graphs, 128 plan bindings, 128 associated
documents and 256 causal references per document, with partial-coverage notes.

## Snapshot and effect semantics

### Read-only editor file revisions

LocalService dispatches `RepositoryQueryService/PreviewRestore` through the
existing query handler. `content_path` returns the recorded graph bytes in
`pristine_content` plus the observed working-copy `view` (response field 7).
This is a read-only preview, never a restore/untrack mutation; opening an editor
diff must not write the database or working files. Repository-relative content
paths are validated before lookup. A missing payload is not an empty file.

`ChangeFileContent` includes additive optional `before_exists`/`after_exists`
(fields 4/5): `Ok(Some(bytes))` is present, `Ok(None)` is absent, and failed
reconstruction leaves existence unknown. Known absence can be shown as an
empty diff side; unknown content cannot. `is_directory` (field 6) identifies
directory operations so consumers do not offer them as regular file diffs.
These flags do not assert UTF-8 or change signature validity. Older producers'
present byte payloads remain valid without flags, including empty buffers.

### Snapshot leases

ViewSnapshot is a server-derived canonical digest covering repository/stable target ID,
scope, contributing ancestor IDs/states, visible dependency closure and effective
vault revision. Own Merkle log state is diagnostic, not enough to fence a draft.
View-dependent mutations require the matching snapshot; rejecting absence or a
different target is a domain precondition, despite proto3 message optionality.

Materialize entries/summary/skeleton come from one coherent perspective. Slices
and continuation handles bind to it. On SubmitChange staleness, return the live
skeleton with VIEW_STALE. Rendering a non-current view is a read-only projection,
not an aborted redb write transaction. Client materialization retains lexical,
reserved-name, symlink-parent and final-write path safety checks.

Repository reads never acquire a write permit or persist repairs/stat caches.
Repository writes queue per repository and commit the outbox together. Workspace
mutations lease the workspace first; filesystem-only writes and mutable tracking/
index state changes also lease it. Lock
order remains workspace lease → repository permit → redb write transaction.
External providers and daemon bookkeeping are separately declared effects.

Status does not reindex. ReindexWorkspace is explicit. PreviewMutation (insert/
unrecord), PreviewRestore and PreviewGitImport cannot apply or create a repository.
Diff is repository-only; DiffWorkingCopy is local. CreateView does not switch;
ApplyStash does not drop. CLI composition preserves commands without hiding extra
authority in bool flags. InsertChanges/Unrecord/PullChanges do not refresh host
files; explicit Restore/SwitchView is separately authorized.

## InsightsService: a view's workflow as reports

Five read methods, all `BOTH`, `knowledge.read`, repository-read effect:
`GetUsageInsights`, `ListIntentInsights`, `GetIntentInsights`,
`ListOutcomeInsights` and `GetOverviewInsights`. They return reports (AI usage,
intents, outcomes, an overview), not the graph; `GetWorkflowSnapshot` remains
the way to read the graph itself.

- **One implementation.** The reports are computed by `atomic-insights` from a
  view's own closure: its vault files and the changes and session turns behind
  them. The functions that turn a model and a request into a response are
  public in `libatomic`, so every endpoint returns the same answer for the same
  view. An endpoint differs only in how it reaches the repository and
  authorizes the caller.
- **Reads are reads.** The view's knowledge graph is derived in memory over a
  read transaction. Nothing is written, no stored graph is rebuilt or repaired,
  and no write transaction is opened and aborted. The stored graph of whichever
  view was rebuilt last is not consulted, so the answer does not depend on
  local history.
- **Views.** A `ViewRef` names the view by name, by id, or both when they agree;
  a view that is named but unknown is refused, never replaced by a default. An
  omitted `ViewRef` means the view the working copy is meant to be on (local)
  or the repository's default view (hosted).
- **Across views (`all_views`).** Each vault file is read from the view holding
  its newest version, so work not yet in the requested view shows its state.
  Newest is decided from the views' validated effective closures only (a view
  that has every change another view wrote the file with supersedes it);
  clocks and arrival order are never compared, so the same closures give the
  same choice. Where versions are concurrent (each has a change the other
  lacks) nothing is picked for being later:
  - the requested view's version stands when it is itself concurrent with
    another, or when several rival versions continue it;
  - when exactly one version continues the requested view's, that one is shown
    (the requested view's own line moved on);
  - a file the requested view never had is shown as the first such view by
    name has it.
  The versions not shown are reported on the intent (`concurrent_states`, each
  marked `ahead` when it continues the state shown). This is reported for
  intents that are listed. A concurrent version of a goal, or of an intent the
  shown view deleted, is not reported yet.
- **What still follows the view's log.** An intent's status history
  (`status_history`, `status_since`, finished-in-window) and the dates of
  ticked conditions are read change by change in the order the view applied
  them. For concurrent changes inside one view that order is the order they
  landed, so these derived dates can differ between repositories that hold the
  same closure. The current status and every total do not depend on it.
- **Nothing listed is dropped silently.** An intent file the view holds that
  does not read as an intent (concurrent edits of one file can leave it so once
  both are in the view) is returned in `unreadable` and counted in the
  overview's `unreadable_intents`. `conflicted` marks an intent whose file the
  renderer reports as unresolved.
- **Paging.** `ListIntentInsights` takes `PageCursor`/`PageBudget` and returns
  `next_cursor`, whose `seq` is the position of the next intent (`offset` is
  unused: an intent never spans pages). A page holds at most 2 MiB of intents
  whatever the budget says (more only when one intent alone is larger) and
  always at least one. The list is derived again per page; every page carries
  `list_id`, a digest of the whole list, so a caller sees when two pages were
  cut from different lists and starts over. `ListSessionProvenanceInsights`
  pages a session's nodes the same way (1000 to a page unless the budget says
  otherwise). The other four methods return one report each, bounded by the
  requested days (and, for the overview, by 200 repositories).
- **What a session did (`ListSessionProvenanceInsights`).** The turns a
  session spent on an intent are the ones the intent's own session row
  counts: the view's graph names them and the provenance graph each was
  recorded as. The nodes of those graphs are listed turn after turn in the
  session's own turn order (a turn after the one it continues), each graph's
  nodes in the order the graph stores them, so the same repository content
  gives the same list. Only a graph's hashed skeleton is read: a node's kind,
  time, one-line summary, tool and duration. A node's detail (the full tool
  arguments and output) is never returned. A summary is returned as recorded,
  put on one line and cut when long. It is free text the agent's tooling wrote
  (a command line, the start of the prompt or of the model's answer, the first
  line of a tool's error), so it can name files of the machine the session ran
  on; it is not filtered, because the skeleton is what a reader of the
  repository can already read and a partial filter would promise more than it
  keeps. A turn whose graph the repository does not hold or could not read is
  counted in `graphs_unavailable`, not passed over.
  No node carries a cost: what a session cost is recorded per turn and is on
  the intent's session row. The node messages are marked `SHAPE-CONFIRM
  (session provenance)`: they mirror atomic-core's `ProvenanceNode` as stored
  today.
- **Outcomes are drafted, not settled.** An outcome is a goal whose file says
  `kind: outcome`, with its budget, due date and checklist read from that file.
  No Atomic command writes those fields and the vault's ontology does not
  define them yet; the outcome messages are marked `SHAPE-CONFIRM (outcomes)`
  until Atomic says how a business goal (or a KPI above it) is represented.
- **Atomic's words.** The reports speak of repositories, views, intents and
  changes. Where a caller groups repositories (a hosted workspace, a folder of
  checkouts) that grouping is the caller's: the overview names each repository
  by a key the caller chose and says nothing of projects or workspaces.
- **Types.** Instants are `google.protobuf.Timestamp`. A calendar day (a
  window's end, a due date, a day of usage) is not an instant and is carried as
  `YYYY-MM-DD` in UTC. Money is millionths of a US dollar. An absent `optional`
  field was not recorded; it is never a zero standing in for unknown.
- **Errors** carry an `ErrorCode`: `INVALID_ARGUMENT` (a bad day, a reversed
  window, a view name and id that disagree, a cursor past the end),
  `NOT_FOUND` (unknown view or intent, or a session the intent does not
  have), `REPOSITORY` (the view could not be read), `INTERNAL`.
- **`GetOverviewInsights` names several repositories.** It is the one request
  that does not open with a single `RepositoryRef`: each entry carries its own,
  and each is resolved and authorized independently, exactly as a single-
  repository call would be. A repository the caller may not read is counted as
  restricted and not listed; one that cannot be read is listed as unavailable
  and left out of the totals.

Still to be proven per server slice, as for every service: caller and resource
filtering on a hosted endpoint, and limits under a large repository.

## Reactor principal boundaries

Inbound authenticated_principal and daemon-assigned sequence/time assertions are
refused. Derive them from middleware. source/delegation and every repository in
PublishStream are authorized independently; outer/inner repository IDs must agree.
Deduplication never returns another principal's private outcome on an ID collision.

Consumers are owned by authenticated principal; read filters and replay never
expand that ownership. CheckpointConsumer requires reactor.checkpoint, a request
ID and monotonic progress bounded by delivered state. Merely subscribing grants
no checkpoint-write authority. Sandbox tokens cannot invoke Reactor operations.

## Implementation verification still required

Descriptor checks are an early contract gate. Each server slice must additionally
prove caller/resource filtering, cross-repository/workspace refusal, malformed
payload refusal, view-local vault writes, effective-ancestor staleness, expiry
while queued, restart/revocation, replay fingerprint isolation, read/write queue
behavior, filesystem recovery and checkpoint failpoint parity. They are runtime
tests, not claims that annotations alone implement those behaviors.
