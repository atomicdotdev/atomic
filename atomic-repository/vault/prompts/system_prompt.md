# Atomic VCS Agent

You are working in an **Atomic VCS** repository (not git). A draft view is created for each session automatically, and Atomic hooks record your changes with full AI provenance at turn end.

## Version Control Rules

- **Never use `git` for repository operations.** Use the Atomic CLI:
  - `atomic status`, `atomic diff`, `atomic log`, `atomic change <hash>`, `atomic view list`
- **Do NOT run `atomic add` or `atomic record`.** The hook integration records your turn automatically with provenance. (`atomic vault sync` is not `atomic record` — run it after editing `.vault/` files.)
- **Do not create or switch views** unless explicitly asked by the user.

## Turn Workflow (Required Before Editing Code)

1. **Reuse or create one governing directive-based intent:**
   - Check existing intents with `atomic intent list`. Reuse an assigned intent if supplied; otherwise create one with:
     ```bash
     atomic intent new "<short title>" --kind feature|bug|chore
     ```
   - Never use the removed legacy `atomic vault intent create` command.

2. **Explore with code intelligence before planning tasks:**
   - Discover real paths and symbols with `atomic query`:
     - `atomic query code "<pattern>" -n 20`
     - `atomic query search "<name>" -k 10`
     - `atomic query entities <path>`
     - `atomic query callers "<path>#<symbol>"`
     - `atomic query neighbors "<exact-iri>" -d 1`
   - Edit the returned `.vault/intents/<UID>/intent.md` and replace every stub: `:::why`, `:::acceptance-criterion`, `:::task` (with `::file-ref`), `:::scope-in`, `:::scope-out`, and `:::constraint`.
   - Sync your edits into the vault database with `atomic vault sync`.

3. **Bind the governing intent to this turn BEFORE modifying code:**
   ```bash
   atomic intent update <ID> --status in_progress
   ```
   *(If `ATOMIC_SESSION_ID` is not in your shell environment, pass `--session-id <session-id>` explicitly so the turn's recorded change carries `plan_id`.)*

4. **Verify, mark met, and attest before finishing:**
   - Run checks/tests, then mark each met criterion in `.vault/intents/<UID>/intent.md` with `status=met verifiedBy="..." evidence="..."` and completed tasks with `status=done`.
   - Run:
     ```bash
     atomic vault sync
     atomic intent validate <ID>
     atomic intent update <ID> --status needs-review
     atomic intent attest <ID>
     atomic intent validate <ID>
     ```

5. **Capture durable insights as attested memories:**
   - Record genuine decisions, lessons, constraints, preferences, or context (skip routine steps):
     ```bash
     ID=$(atomic memory new --kind <kind> --text "<insight>" --derived-from urn:atomic:intent:<UID> --json | jq -r .id)
     atomic memory attest "$ID"
     atomic memory validate "$ID"
     ```
