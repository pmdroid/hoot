# Install Hoot

Hoot runs as one process for one Slack workspace. You need PostgreSQL, a browser-accessible HTTPS origin, and permission to install an internal Slack app. Choose a public internal channel whose readers may see the same provider summaries. You can connect OpenRouter and your first data source after the first login.

## 1. Get the executable

Use the release executable for your platform, or build from the repository with stable Rust, a C toolchain, Make, Bun 1.3, Node.js 22.12 or later and npm. Install system CA certificates for outbound HTTPS.

```sh
make bootstrap
make check
cargo build --release --locked
./target/release/hoot --version
```

The executable includes the React dashboard, these guides, and SQLx migrations. Copy `target/release/hoot` to a directory on the service user's `PATH`. The host running Hoot needs no Bun or Node.js installation, web assets, source checkout or Rust toolchain.

## 2. Prepare PostgreSQL

Use a dedicated database and separate migration and service roles. In a fresh cluster a database administrator can run the following in `psql`. The password prompts keep credentials out of command history. For managed PostgreSQL, use the equivalent roles and URLs from your provider.

```postgresql
CREATE ROLE hoot_migrator LOGIN;
CREATE ROLE hoot_app LOGIN;
\password hoot_migrator
\password hoot_app
CREATE DATABASE hoot OWNER hoot_migrator;
```

Inject `MIGRATION_DATABASE_URL` for the migration command alone. For example, the URL without a password would be `postgresql://hoot_migrator@localhost/hoot`. Configure verified TLS for network connections. Run `hoot migrate`. A second run should report that migrations are current.

Connect to the **hoot** database as the schema owner and grant runtime access. Repeat the grants after migrations introduce new tables.

```sql
GRANT CONNECT ON DATABASE hoot TO hoot_app;
GRANT USAGE ON SCHEMA public TO hoot_app;
GRANT SELECT ON _sqlx_migrations TO hoot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON workspace, dashboard_owner,
    dashboard_admin, dashboard_login, dashboard_session, connection_credentials,
    queue_threads, queue_inbox, queue_runs, thread_wakes, thread_turns, handoff_selections, handoff_destinations, channel_settings, channel_invitations, plugin_credentials, channel_grants,
    plugin_settings, plugin_setup_candidates, plugin_setup_reads,
    visual_artifacts, plugin_oauth_state, plugin_oauth_clients, plugin_grants, plugin_write_receipts,
    note_scopes, note_files, note_revisions, note_deletions, note_operations, note_maintenance, channel_action_policy, channel_action_runs, mcp_context TO hoot_app;
GRANT SELECT ON channel_workspace TO hoot_app;
GRANT SELECT,INSERT,UPDATE,DELETE ON plugin_workers TO hoot_app;
GRANT SELECT,INSERT ON plugin_provenance,plugin_notices TO hoot_app;
GRANT SELECT,INSERT,UPDATE ON plugin_checks TO hoot_app;
GRANT SELECT,INSERT,DELETE ON plugin_reviews TO hoot_app;
GRANT SELECT, INSERT ON plugin_versions, plugin_history, plugin_pins TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON plugin_installations TO hoot_app;
GRANT INSERT ON audit_log TO hoot_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO hoot_app;
```

Migration 0015 adds the plugin_credentials table. Reapply the grants above before serving traffic. Existing grants stay in connection_credentials.

### Upgrading to the runtime registry

Apply migration 0026 and the runtime grants above before starting Hoot. Drain
older workers before the first upgrade so they cannot bypass registry checks.
Start one replica first to seed the bundled defaults and pin existing queued
work. Other replicas can then start against the same database. All replicas
must have identical embedded planners while those plugins use legacy host
outputs. Drain workers before upgrading. A reviewed replacement starts a
new epoch, so queued work cannot use the replacement under an old approval.
Disabled installations stay disabled and removed plugins stay removed.

A single restart can skip releases. For each plugin, `src/registry/upgrades.json`
pins the exact compiled SHA-256 digest in `current` and lists every reviewed
predecessor in `from`. Only reviewed embedded installations published by Hoot
qualify. Third-party archives have a separate approval flow.

If startup reports an unapproved embedded upgrade, the registry transaction
rolls back. Check the plugin ID and both digests against the release, verify
the build toolchain (including Bun 1.3.14), and keep running the previous
binary until the upgrade has been reviewed. Never edit database pins by hand.

When changing a bundled plugin, run
`cargo test --locked --all-features --lib embedded_upgrade_targets`.
Review the planner, setup, skills, credentials and tool permissions for
all supported predecessors. Move the previous `current` into `from`, retain
the older entries and set `current` to the new compiled digest shown by the
test. For new plugins, start with an empty `from` list. Changes requiring
broader grants need a separate authorization migration before approval.
CI verifies the built digests, previous upgrade paths and PostgreSQL fixtures.

For the Sentry migration from the initial registry release, drain all workers
before starting the new binary. The first replica records the new embedded
revision and preserves channel grants, saved credentials and installation
state. Work pinned to the previous Sentry revision loses access to that
plugin. Submit a fresh request after the upgrade if needed.

The GitHub upgrade preserves installation state, saved credentials and channel
approvals. Jobs pinned to the previous release lose access and need a new
request.

Use **hoot plugins** on a trusted administration host with the service
configuration. It reads one JSON change from standard input and prints the
committed installation revision. Inspect the current state with
`SELECT plugin_id, revision, state, digest FROM plugin_installations`
and check previous digests in `plugin_history`. Use expected revision zero
for a new plugin. Concurrent changes with the same revision cannot both win.

For example, after independently reviewing the SDK queue example and its
publisher, replace the digest and actor below and run
`hoot plugins < change.json`.

```json
{
  "action": "install",
  "plugin": "queue",
  "actor": "operator",
  "expected": 0,
  "publisher": "sdk-fixture",
  "file": "plugin.hoot",
  "reviewed_digest": "<reviewed SHA-256>",
  "approval": {
    "version": 1,
    "plugins": {
      "queue": {
        "origins": ["https://api.queue.example"],
        "operations": {"alerts": "read", "items": "read"},
        "credential": {"kind": "api_key", "headers": ["X-Api-Key"]}
      }
    }
  }
}
```

Review the code and publisher before pinning the isolated planner. An install without a
reviewed digest stays disabled and cannot be enabled. Use a new release
with **update** for a reviewed replacement. Updates require the same
fields as installs. Review destinations, operations, setup, capability
changes and any publisher change before supplying the pin. The approval
ceiling follows the broker approval format. Existing channel grants remain
necessary. A plugin cannot grant itself access by declaring a tool.

For **disable**, **enable** or **remove**, send only action, plugin, actor
and expected. Removal keeps a tombstone, encrypted settings and history.
Use **enable** to restore a reviewed release. For **rollback**, also set
target to a previously installed digest. Supply reviewed_digest equal to
target when the publisher or permissions differ. Incompatible saved setup
fields prevent activation. History and pinned versions are retained.
Replicas reconcile on notification and every 30 seconds. Access checks
read PostgreSQL even when the listener is disconnected.

To revert the schema, stop every replica and back up the registry first.
The rollback script drops version history and job pins. An older binary
will use its bundled defaults again, including previously disabled ones.

### Upgrading to channel grants

Migration 0016 adds the channel_grants table. Each row grants one channel read or write access to one plugin connection, limited to a resource such as a Sentry project or Datadog site. Access checks, tool offers, credential loads and audit entries use these rows. Hoot no longer checks provider columns or pending-source lists.

- The migration backfills grants from the existing provider settings of every channel. Approved sources stay approved, pending sources stay pending, and no channel gains access. OAuth grants, refresh tokens, GitHub installations, environment fallbacks and active channels are unchanged. Nobody needs to reconnect.
- Settings still save to the existing columns. Database triggers rebuild the matching grants in the same transaction, so a replica on the previous build and one on the new build always see the same access.
- Each queued run keeps the grants it was admitted with. A revoked, changed or newly approved grant stops a run that is already queued rather than widening it. Runs that were queued during the upgrade adopt their channel's current approved grants.
- A grant for a new plugin starts unapproved and needs no migration.

Reapply the database grants above, which now include channel_grants, before serving traffic. The service role runs the triggers, so it needs write access to the table. To roll back, stop every replica of the newer build. Then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0016_connection_grants.sql) with `psql -1` as the migration role before you start the older binary. Settings stayed in the existing columns, so no access is lost.

### Upgrading to the Sentry fixed-channel capability

Migration 0019 adds the `sentry_fixed` capability to the Sentry grant of every channel fixed to one project and environment. All-project grants keep `sentry_all`. The two capabilities choose between the fixed-channel and the explicit-project issue lookup, and no channel gains access. Queued runs get the same capability, so they continue after the upgrade. To roll back, stop every replica of the newer build and roll back 0020 first if it is installed. Then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0019_sentry_fixed_capability.sql) with `psql -1` as the migration role, before the 0016 script if you roll back that far.

### Upgrading to inline visuals

Migration 0020 adds the visual_artifacts table. Each row is one version of a requested mockup or diagram, with the request, HTML and PNG encrypted under the installation key. Rows expire with their queue run after 24 hours. Earlier versions stay until then. The migration changes no existing table, and queued runs are unaffected.

Reapply the database grants above, which now include visual_artifacts, before serving traffic. Reinstall the Slack app with the optional `files:write` and `im:write` scopes described in the [Slack guide](slack.md) to post images and send **Download HTML** files. Without them, Hoot explains that the scope is missing. To roll back, stop every replica of the newer build, then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0020_visuals.sql) with `psql -1` as the migration role before you start the older binary. Images already posted in Slack stay, but their buttons stop working.

### Upgrading to the plugin access broker

Migration 0021 adds three tables for plugins that declare their network access and credentials in `access.ts`: single-use OAuth state (`plugin_oauth_state`, stored only as a SHA-256 digest), encrypted OAuth grants (`plugin_grants`) and write receipts (`plugin_write_receipts`). It changes no existing table. Linear and GitHub OAuth callbacks, refresh tokens, GitHub App installations, channel grants and environment fallbacks keep working, and nobody needs to reconnect.

Reapply the database grants above, which now include the three tables, before serving traffic. To roll back, stop every replica of the newer build and run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0021_plugin_broker.sql) with `psql -1` as the migration role. Bundled providers do not use these tables yet, so no access is lost. Receipts with status `started` or `uncertain` describe writes whose outcome is unknown. Review them before you drop the table.

### Upgrading note storage

Migration 0025 records opaque note IDs and revisions with queued answers so another worker can recheck them before posting. Existing queue grants apply. Drain pending deliveries and stop all replicas before running the rollback script in `migrations/rollback/0025_recall.sql`.

Note publication locks the mutable installation row. The documented `SELECT, INSERT` privileges on `plugin_pins` are sufficient. After upgrading all workers, if you granted a column-level workaround solely for this issue, run `REVOKE UPDATE (run_id) ON plugin_pins FROM hoot_app;` as the grantor. Check `notes.save` and `notes.learn` for the error variant when troubleshooting. See [Slack notes setup](slack.md) for optional DM access.

Migration 0023 adds encrypted Markdown files, privacy purge markers and work receipts. Migration 0042 extends notes with keyed path lookups, immutable revision rows, soft-delete tombstones and replayable operation receipts. Migration 0045 adds content-free per-path forget markers and a replica-safe maintenance lease. Migration 0046 adds per-scope consolidation leases, trigger state and encrypted contributing revision IDs. Apply it with `hoot migrate`, then repeat the runtime grants above, which include `note_maintenance`. Without that grant the replica cannot take the maintenance lease, so expired notes are never cleaned up. To repair an instance that is already migrated, connect to the Hoot database as the schema owner (`hoot_migrator`) or another role allowed to grant on the table, and run:

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON note_maintenance TO hoot_app;
```

If your runtime role has a different name, use that name instead of `hoot_app` here and in every grant above. The grant is idempotent, so running it again is safe. It takes effect without recreating the database or restarting Hoot, and the next scheduled maintenance pass acquires the lease. Existing envelopes remain readable and `notes` rebuilds path keys idempotently without overwriting collisions. Keep the installation key and key ID with your backups. Changing the key without migrating the notes makes them inaccessible. The migrations leave Slack, queue and temporary history retention unchanged.

Default note quotas allow 16 KiB documents, 256-byte titles, 64 files per scope, 64 restrictions per note and 128 revisions; override with `HOOT_NOTE_MAX_BYTES`, `HOOT_NOTE_MAX_TITLE_BYTES`, `HOOT_NOTE_MAX_FILES`, `HOOT_NOTE_MAX_SOURCES`, `HOOT_NOTE_MAX_REVISIONS` and `HOOT_NOTE_RETENTION_DAYS`. New durable notes persist until explicitly forgotten by default (`HOOT_NOTE_RETENTION_DAYS=0`); set 1–3650 to cap new writes. Updates keep a legacy note's recorded expiry, and expired rows are never revived. Ordinary history is bounded by the revision quota; explicit forget atomically hides the file and every revision, invalidates the index/cache and leaves a content-free provenance marker so old queued or retained-turn work cannot republish the topic. A newly authored request can recreate it. Forgetting a channel note requires its current author or a Hoot admin; DM notes require the owner. Scheduled cleanup runs every minute under a database lease and retries retained forgotten ciphertext after a failure or restart. `memory_delete` remains a soft delete with `purge=true` failing closed; use Slack forget for irreversible removal. Writes over quota fail without truncating bodies or earlier revisions. Hoot exposes one logical `MEMORY.md` per channel and one private `MEMORY.md` per verified DM sender in the workspace. PostgreSQL stores encrypted sections independently, retaining each section's own sources, grants, expiry, and revision history. Existing channel note rows become sections without moving or rewriting their ciphertext. Tools read and update sections by ID, not file path. Model input gets only bounded relevant sections. Thread summaries are separate.

**Private DM cutover.** Newly saved sections use the verified user's canonical workspace scope. Existing private rows from the same verified DM address remain readable, editable and forgettable under their original key. A legacy row written under a different DM address is not implicitly discovered from the new address; keep its ciphertext and never guess an owner mapping. This rollout does not require new schema or grants. An older binary cannot see newer canonical DM sections, so keep the database and key intact if reverting.

Backups and WAL retain older copies until their own expiry or rotation; forget cannot erase them instantly. Restore into an isolated database, run Hoot cleanup so recorded deadlines and tombstones purge restored rows, and replay any post-backup forget markers before serving traffic.

To roll back, stop every newer replica and run [the 0046 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0046_memory_consolidation.sql), then [the 0045 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0045_memory_retention.sql), then [the 0044 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0044_memory_index.sql), then [the 0042 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0042_memory_tree.sql), then [the 0023 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0023_notes.sql), with `psql -1` as the migration role. This deletes all notes, revisions, the index cache, forget markers and work receipts.

### Read-only dashboard memory

After migration 0023, any signed-in workspace member can browse notes for active shared channels where Slack verifies both the member and Hoot. Each request checks live grants and all inherited restrictions. Owners and admins have the same limits. DMs are excluded. If results disappear, check Slack membership, channel activation, grant revisions and expiry. A failed membership check hides that channel. No dashboard action can change retention or restore a revision.

Open **Memory** in the dashboard or follow the Memory link after signing in without a dashboard role. Hoot updates notes in the background. Search by title, path or text, then narrow the results by Slack channel ID and topic. The summary counts all matches. Each page groups up to ten files by topic. Clear filters to see all available choices again.

Open a file to see its channel, dates and retained Slack messages. Choose a date under **Revision history** to read an earlier version, then **Current version** to return. A shared `/?memory=<id>` address (optionally with `&revision=<id>`) still requires access. The reader clears content when the tab is hidden and checks access again on focus and every minute while open. If a link becomes unavailable, return to **All notes** to refresh the list.

Keep access logs, analytics and proxy traces free of query strings, cookies and response bodies for `/api/memory` and its subpaths. Preserve `Cache-Control: no-store`. Hoot searches decrypted, authorized files in memory and keeps no search index on disk.

- `GET /api/memory` accepts a literal case-insensitive `q` of up to 256 bytes, exact `channel` (Slack ID) and `topic` (directory name), zero-based `offset` and `limit` from 1 to 100 (default 25). Counts and last update cover all matches before pagination. Newest updates come first, with file ID breaking ties.
- `GET /api/memory/{id}` returns the current file, its channel scope and permitted revision IDs. Use `GET /api/memory/{id}/revisions/{revision}` for a previous version. Use returned IDs verbatim. Missing and inaccessible records both return 404.
- Pair each `source_message_ts` value with the returned channel ID. References disappear when the corresponding admitted run expires. Unverified Markdown links and labels are withheld. Render Markdown with HTML and automatic linking disabled.

See the [synthetic Memory responses](https://github.com/pmdroid/hoot/blob/main/tests/fixtures/memory.json) for page, file, revision, empty and missing results.

### Automatic learning after Slack delivery

Apply migration 0024 before upgrading the workers. It adds a pending flag and partial index to queue_runs. Existing delivered runs are skipped. Every replica starts one independent consumer. A confirmed response or verified Slack echo queues the admitted channel turn. No approval, command or extra Slack post is involved.

After delivery, Hoot considers the current exchange, the root and up to 128 prior retained exchanges from the same channel, thread and grant snapshot within 24 hours. On follow-ups it also attempts a bounded Slack thread read (three seconds) for human messages between exchanges. It skips live history after a thread forget. Missing Slack replies do not block learning from retained exchanges. The extractor receives up to 6,144 bytes of screened statements, prioritizing the current exchange, root and recent replies. Each excerpt is at most 384 bytes. Long threads can have gaps.

Delivered Hoot answers can contribute concrete fixes and causes, such as “Connection pool exhaustion caused checkout timeouts.” Hoot excludes raw tool output, summaries, recalled answers, approvals, DMs, credentials, private content, instructions and speculation. Each prompt line carries an evidence ID and existing files list their revisions. Rig offers one required internal submit function with no executable tools. Proposals contain a safe path, source evidence IDs, optional target revision and complete Markdown. Hoot validates shared content and checks each statement against only its referenced visible evidence and the newest correction. Unsupported guesses, unverified fix claims, raw dumps, private input and cross-chunk evidence are dropped. Replacing an existing file requires its current revision; equal Markdown is unchanged and repeated direct saves add no revision.

Long threads are chunked by evidence IDs with the newest chunk preserved and a conservative cost ceiling allowing at most two chunks per job. Hoot uses google/gemini-2.5-flash-lite by default or a valid HOOT_LEARNING_MODEL configured on every replica. Routes must support tools and required tool choice, deny data collection, charge no fixed fee and charge at most $0.20/M input and $0.80/M output tokens. Output is capped at 256 tokens; responses over $0.0019, missing usage, refusals, truncation and malformed submissions are discarded. The call expires after six seconds and the whole job after twenty. The worker rechecks membership, scope, grants, installations, original input, lease, latest revision and forget fences before commit. Raw source turns keep their existing retention; authorized distilled files follow the durable note retention setting rather than the source turn deadline. Natural turn expiry keeps only the encrypted file and minimal provenance, while explicit forget or revoked access invalidates it. Inspect notes.claim, notes.learn and notes.extract for fixed outcomes, reasons and content-free metrics. Original Slack delivery stays confirmed on failure; provider failures do not retry or double bill. Read-only wakes create no learning job. Background consolidation uses one Rig merge proposal per leased scope after `HOOT_CONSOLIDATION_THRESHOLD` changes or `HOOT_CONSOLIDATION_INTERVAL_SECS`; set `HOOT_CONSOLIDATION_ENABLED=false` to disable, and bound files, cost and time with `HOOT_CONSOLIDATION_MAX_FILES`, `HOOT_CONSOLIDATION_BUDGET_MICROS` and `HOOT_CONSOLIDATION_TIMEOUT_SECS`. It archives superseded files only with a validated atomic publication, merges preserve all source restrictions and speakers/environments, contributors are stored encrypted and `notes.consolidate` reports content-free metrics. Maintenance revisions do not reschedule another pass.

To roll back, stop newer replicas and run [the learning rollback](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0024_learning.sql) with `psql -1` as the migration role. This drops pending work and keeps existing notes.

### Memory rollout, recovery and observability

**Upgrade from existing notes.** Back up PostgreSQL and separately secure `HOOT_ENCRYPTION_KEY` and `HOOT_ENCRYPTION_KEY_ID`. Apply the additive memory migrations 0023–0046 with `hoot migrate`, repeat the grants above (including `note_maintenance`), and keep the same key on every replica. Existing encrypted notes remain readable; `notes` rebuild safely backfills keyed paths and revision rows without overwriting collisions, and legacy rows keep their recorded expiry and old visibility. Workspace memory remains an explicit admin opt-in.

**Mixed-version order.** Exercise legacy readers first: before enabling new writes, let replicas on the previous release read pre-upgrade notes and verify the dashboard and a lookup. The schema is additive for old rows, but new envelopes, path keys, tombstones, leases and requester-scoped history are not understood by older workers. Drain pending questions and approvals (`Pause Hoot` and wait for leases to clear, normally 30 seconds plus cleanup) before enabling new memory writes, then upgrade all workers together. If a release note requires draining for a specific migration, drain before starting new writers. Older Slack workers can discard requester-scoped turns during cleanup, so keep memory-writing workers on one release.

**Feature toggles and budgets.** `HOOT_CONSOLIDATION_ENABLED=false` disables background consolidation; pause Hoot or one channel to stop new answers, learning and writes. `HOOT_NOTE_RETENTION_DAYS=0` keeps new notes until forgotten; 1–3650 caps new writes without shortening legacy deadlines. Quota variables in the previous section bound size, files, sources and revisions. Learning uses `HOOT_LEARNING_MODEL` with a 256-token output cap, six-second call timeout, 20-second job limit, two chunks and a conservative cost ceiling; `HOOT_CONSOLIDATION_THRESHOLD`, `HOOT_CONSOLIDATION_INTERVAL_SECS`, `HOOT_CONSOLIDATION_MAX_FILES`, `HOOT_CONSOLIDATION_BUDGET_MICROS` (micro-USD per pass) and `HOOT_CONSOLIDATION_TIMEOUT_SECS` bound merges. Recall respects `HOOT_CONTEXT_SYSTEM_TOKENS`, `HOOT_CONTEXT_INDEX_TOKENS`, `HOOT_CONTEXT_DETAIL_TOKENS` and `HOOT_CONTEXT_HISTORY_TOKENS` (and their `HOOT_SYSTEM_TOKENS`, `HOOT_MEMORY_*` and `HOOT_HISTORY_TOKENS` aliases) and scales them to the selected model context. Keep aggregate spend bounded with the [OpenRouter key limit](openrouter.md). No embedding or vector provider is required; lexical recall is the baseline, and an optional semantic provider failure must not block rollout or ordinary note writes.

**Optional semantic recall.** Off by default (`HOOT_SEMANTIC_ENABLED=false`); set `HOOT_SEMANTIC_ENABLED=true` only after accepting that up to 4 KiB of each authorized non-DM channel note and the current query are sent to the configured embedding model through the shared OpenRouter key and Rig route. Tune `HOOT_EMBEDDING_MODEL` (default `openai/text-embedding-3-small`), `HOOT_EMBEDDING_DIMENSIONS` (1536), `HOOT_SEMANTIC_TIMEOUT_MS` (750) and `HOOT_SEMANTIC_BACKFILL_LIMIT` (8). Vectors are sensitive derived data isolated by audience scope, revision, model and dimensions; PostgreSQL stores no plaintext search copy. Install pgvector, apply [the optional DDL](https://github.com/pmdroid/hoot/blob/main/migrations/optional/0047_memory_semantic.sql) as the schema owner, then `GRANT SELECT, INSERT, UPDATE, DELETE ON memory_vectors TO hoot_app;`. It is not part of `hoot migrate` or default bootstrap. Disabled cleanup purges `memory_vectors` without touching notes; [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0047_memory_semantic.sql) drops only vectors. Semantic failures, timeouts and stale revisions fall back to lexical order; `memory.semantic` logs counts and latency only. To compare retrieval, use one labeled query-to-expected-path fixture set and identical seeded database, model and dimensions: run lexical and semantic passes, then report recall@3 (expected path in the top three detail matches) and median retrieval latency (`elapsed_ms` p50) for each with counts.

**Expiry, privacy and backups.** Expired notes and revisions become unreadable before cleanup deletes ciphertext; cleanup runs every minute under a database lease and retries safely after failure or restart. Explicit forget hides the file and history immediately, retains only content-free path markers to fence replayed old turns, and retries ciphertext deletion. Paths, titles, bodies and provenance stay in authenticated encrypted envelopes; logs and metrics carry counts, bytes, durations and fixed reasons, never note text. Personal DM notes never appear in the dashboard, shared prompts or another account. Keep access logs and analytics free of `/api/memory` query strings and response bodies. Database backups and WAL retain old ciphertext until their own expiry or rotation; forget cannot erase them instantly. Restore into an isolated database, run cleanup, and replay post-backup forget markers before serving traffic. Keep the encryption key and key ID out of database backups; changing or losing the key without a migration/re-encryption makes notes unreadable.

**Rollback without data loss.** Disable new writes (`Pause Hoot`, set `HOOT_CONSOLIDATION_ENABLED=false`), drain queued deliveries, active leases and pending learning/consolidation, and preserve a copy of the database and key. Verify rollback on a disposable copy first. Rolling back migrations 0046, 0045, 0044 and 0042 removes only the newer memory extensions; existing note files and all pre-upgrade workspace, channel, grant, thread and queue records remain. Migration 0023 rollback deletes all notes, revisions, indexes, markers and receipts, so export or retain a copy of any new content under the matching key before running it and restore only into a compatible deployment. To revert only the binary, keep the newer schema and restore the previous image; an older image that refuses later migrations needs the drained, backed-up rollback path above.

**Troubleshooting memory failures.** Use the reference in the user reply and inspect fixed events without reading content:

| Event | Fixed outcome or reason | What to check |
| --- | --- | --- |
| `notes.rewrite` | `accepted` or `rejected` with a fixed reason such as `literal`, `slug`, `privacy`, `new_word`, `no_overlap`, `correction`, `timeout`, `model_unavailable` or `extraction` | A rejected proposal falls back to screened text. Check `notes.save` for the commit outcome. |
| `agent.resume` | `resumed` or `unavailable` with a fixed reason such as `missing_checkpoint`, `model_changed`, `tool_mismatch`, `invalid_call`, `missing_evidence`, `decode` or `timeout` | A continuation failure can happen after a successful write. Check the write receipt before retrying any action. |
| `notes.save` | `saved`; `rejected` with `too_long`, `too_short`, `private_content`, `action_word`, `unsupported_characters`, `invalid_link`, `invalid_encoding`, `not_a_request`; `failed` with `conflict`, `access_denied`, `storage_failed` | Note wording cannot contain actions, credentials or private data. Conflict means the file/revision changed or quotas are full; access means membership, activation, grant or installation changed. Storage failed means PostgreSQL or grants unavailable; no saved receipt was sent. |
| `memory.tool` | `memory_write`/`edit`/`move`/`delete` rejected or conflict with `access_denied`, `read_only`, `not_found`, `revision_conflict`, `conflict`, `invalid_*`, `storage_unavailable`, `purge_unavailable` | Confirm the channel grant, live membership and current revision. `purge_unavailable` is intentional: `memory_delete` is soft delete; use Slack forget for removal. A storage failure returns unavailable and never a committed receipt. |
| `notes.learn` / `notes.claim` | `published`, `unchanged`, `skipped`, `denied` (`access`), `failed` (`conflict`, `invalid`, `provider`), `timeout` (`deadline`), `claim.failed` (`Storage`) | Check the original delivered reply is intact, then grants, installation pins, lease expiry, revision conflicts and database connectivity. Provider failures do not retry or double bill. |
| `notes.extract` | `ok`, `failed` (`transport`, `too_many`, timeout) or `stopped` (`cost_ceiling`) | Check `HOOT_LEARNING_MODEL` price/route, output limits and budget. Malformed or over-budget submissions are discarded without a note. |
| `notes.consolidate` | `published`, `skipped` (`budget`, disabled), `timeout` (`deadline`), `failed` (`denied`, `conflict`, `invalid`, `provider`) | Check `HOOT_CONSOLIDATION_*`, lease contention, revision conflicts and model route. Maintenance revisions do not reschedule another pass. |
| `notes.cleanup` / `notes.lease` | `retry` / `release_failed` | Check PostgreSQL grants and the note-maintenance lease; cleanup resumes safely. `42501`/`database_permission` means reapply the documented grants. |

**Content-free metrics.** Record and monitor without user text: writes from `notes.save`, `notes.learn`, `notes.extract`, `notes.consolidate` and `memory.tool`; index freshness from `notes.index` (`published`/`stale`, `count`) and `SELECT count(*) FILTER (WHERE index_sealed IS NULL), max(index_generation-consolidated_generation), max(clock_timestamp()-consolidated_at) FROM note_scopes;`; recall costs from `memory.recall` (`count`, `bytes`), `model.usage` (`input`, `output`, `cost`, `estimated`) and `model.call` request/call counters; retries from `provider.retry`, `queue.retry`, `notes.cleanup` and `notes.lease`; and purge lag from `SELECT count(*), coalesce(max(clock_timestamp()-d.forgotten_at), interval '0') FROM note_deletions d WHERE d.forgotten_at IS NOT NULL AND (EXISTS (SELECT 1 FROM note_files f WHERE f.scope=d.scope AND f.id=d.file_id) OR EXISTS (SELECT 1 FROM note_revisions r WHERE r.scope=d.scope AND r.file_id=d.file_id));`. Never select `path_key`, `sealed` or raw note rows for dashboards or metrics. A failed optional semantic/embedding call is recorded as a warning only and leaves lexical recall and baseline memory running.

### Upgrading app credentials

1. Back up PostgreSQL and separately secure the original HOOT_ENCRYPTION_KEY and HOOT_ENCRYPTION_KEY_ID. Retain the existing environment and key mounts. Keep request bodies out of proxy logs.
2. Migrate and start Hoot. Verify an existing Linear lookup and GitHub repository listing without reconnecting. Keep the registered callback URLs unchanged.
3. Optionally save the same client ID and secret or GitHub App details in **Apps**. Each saved form takes precedence over its environment settings as a unit. Changes take effect without a restart. Hoot never displays saved values. A matching client ID cannot prove that a replacement secret is valid. Verify refresh before retiring the old secret.
4. Disconnect before switching identities or deleting credentials used by a grant. Disconnecting removes the grant separately from the saved app configuration.

For rollback, restore matching environment values and mounts before reverting the binary. Keep the database and current refresh tokens intact. An older binary cannot use dashboard-only client settings. If it rejects the newer migration, use a compatible build or restore the coordinated backup. Restoring stale refresh tokens can require reauthorization.

Migration 0014 preserves your existing channel and reply mode. Reapply the grants above after migrating and add the two [Slack membership events](slack.md).

Remove `MIGRATION_DATABASE_URL` from the runtime environment. Hoot rejects it on `check` and `serve`. Keep `DATABASE_URL` pointed at the same database using `hoot_app`.

## 3. Configure the service

The repository's `.env.example` lists every variable. Inject values into the Hoot process through your service manager. Hoot reads the environment at startup and does not load dotenv files.

| Runtime variable | What to set |
| --- | --- |
| `GITHUB_APP_SLUG`, `GITHUB_APP_ID`, `GITHUB_APP_OWNER`, `GITHUB_APP_PRIVATE_KEY_FILE` | Optional fallback for [GitHub App installation](github.md). Supply all four together. |
| `GITHUB_CLIENT_ID` and `GITHUB_CLIENT_SECRET` | Optional pair for [GitHub App OAuth](github.md). Register `/auth/github/callback` on the public origin. |
| `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` | Optional pair for the [Linear OAuth app](linear.md). Register `/auth/linear/callback` on the public Hoot origin. |
| `DATABASE_URL` | Runtime PostgreSQL connection, for example `postgresql://hoot_app@localhost/hoot` with credentials supplied securely. |
| `HOOT_PUBLIC_URL` | HTTPS origin only, such as `https://hoot.example.com`. Include the port if nonstandard. |
| `HOOT_BIND` | Default `127.0.0.1:3000` for a reverse proxy on the same host. |
| `HOOT_TLS_CERT` and `HOOT_TLS_KEY` | For direct HTTPS, supply both PEM paths and set the bind address and port. For a loopback HTTPS proxy, leave both unset. |
| `HOOT_ENCRYPTION_KEY` | Base64 encoding of 32 random bytes. Generate once with `openssl rand -base64 32` in a private terminal. |
| `HOOT_ENCRYPTION_KEY_ID` | A stable label such as `v1` for that specific encryption key. |
| `HOOT_LOG` | Optional. Default `info`. See section 6, Read the logs. |
| `HOOT_INSTANCE` | Optional replica name shown in every log line. Default `<hostname>-<pid>`. |

Store the encryption key and its ID in a secret manager, separately from database backups. Every restart must use the same key and ID to decrypt saved credentials. Restrict access to the service environment, database and backups.

If a reverse proxy terminates HTTPS, forward requests to the loopback address, preserve the browser's `Origin` and cookies, and pass through the Slack callback query. Disable logging of request bodies, callback queries and credentials. The service needs outbound TLS to Slack, OpenRouter and Sentry.

## 4. Connect the workspace

1. Follow [Set up Slack](slack.md) for the app, scopes, redirect URL and all eight `SLACK_` variables. The bot token, app-level token and sign-in client secret serve different purposes.
2. Run `hoot check`. It checks database migrations, the Slack bot and saved credentials. A fresh Socket Mode installation also checks the Socket Mode handshake. A passed check still requires a browser login to verify the redirect and sign-in credentials.
3. Start one instance with `hoot serve`. Open `HOOT_PUBLIC_URL`. Choose **Sign in with Slack** as an active Slack workspace owner or admin and confirm **Claim ownership**. Hoot starts paused.
4. In **Apps**, [set up OpenRouter](openrouter.md) and at least one data source. Choose an installed plugin or a bundled app such as [GitHub](github.md), [Sentry](sentry.md), [Linear](linear.md) or [Datadog](datadog.md). Allow outbound HTTPS to the connected services, including `github.com` and `api.github.com` for GitHub, `api.linear.app` for Linear and the selected regional API site for Datadog. Tests expire after five minutes or a restart. Saving a key does not activate replies.
5. Invite Hoot to each channel. Open the setup link or **Activation → Add channel**, verify the channel and select its sources. Select **Activate Hoot**. OpenRouter can charge for setup probes and answers.

Under **Share with this channel**, installed plugins start at **Not shared**.
Choose **Read only** or, for plugins with write tools, **Read and write**.
Authorize OAuth writes in Apps first. You can activate a channel with installed
plugins alone. For an active channel, select **Review**, change the plugin
access and save. This starts fresh thread context and expires pending replies
and proposals in that channel.

## 5. Verify and operate

Use `@Hoot sentry 30m`, `@Hoot linear ENG-42` with a real issue key, or `@Hoot datadog` for a connected source in the selected channel. Check for an addressed reply under that message. Have a teammate ask a follow-up in the same thread. Each thread has its own context. Shared replies are visible to everyone who can read channel history. Avoid posting credentials or private data.

**Pause Hoot** stops questions and blocks pending answers everywhere. **Pause this channel** affects one channel. Setup links can still be sent on invitation. It cannot recall posts already sent to Slack. A model change applies to new questions. Replacing a credential or changing the source requires another activation. Changing startup environment variables requires restarting the process.

| Symptom | What to check |
| --- | --- |
| Migration or permission error | Compare the database names in both URLs. Run migrations with the migration role, apply grants in the correct database and verify the binary matches the schema. |
| Service refuses to start | Check missing variables, both TLS paths or a loopback bind, key length and key ID. Ensure the migration URL is absent. |
| Login fails or the channel is missing | Check [Slack setup](slack.md), the callback origin, app invitation and bot scopes. |
| Provider test fails | Follow the troubleshooting steps for [OpenRouter](openrouter.md) or [Sentry](sentry.md). Failed replacements keep the previous configuration. |

## 6. Read the logs

Hoot writes one line per event to standard output. systemd stores it in the journal. Under systemd, Hoot omits its own timestamp and colour codes, because journald adds a timestamp. The first line after a start shows the effective settings:

```text
INFO hoot{instance=hoot-1}: Hoot starting event="startup" outcome="starting" command="serve" version="0.1.0" log_filter=hoot=info
```

**Settings.** `HOOT_LOG` sets the level for Hoot's own events: `off`, `error`, `warn`, `info` (default), `debug` or `trace`. To raise one area only, use a list such as `hoot::slack=debug` or `info,hoot::queue=debug`. Hoot rejects any target outside `hoot`, including `RUST_LOG`-style crate targets, because library diagnostics can contain model-supplied data. An invalid value keeps the default and logs `event="startup.log_filter"`. Debug adds skipped Slack event types and settled echo receipts. Every level uses the same approved fields. Restart Hoot after changing a variable.

**Fields.** Every line has a stable `event` name and a short message. Lines can also carry these fields:

| Field | Meaning |
| --- | --- |
| `instance` | The replica, from `HOOT_INSTANCE` or `<hostname>-<pid>`. |
| `run_id` | The queue job UUID. It is the same on every attempt, retry and replica. |
| `event_ref`, `channel`, `ts` | The Slack event ID, channel ID and message timestamp of an incoming message. |
| `stage`, `attempt` | The queue stage (`read`, `send` or `reconcile`) and its attempt number. |
| `outcome`, `reason` | What happened and why, as fixed values listed below. |
| `cause`, `code` | Hoot's own guidance, and a Slack error code, HTTP status, SQLSTATE or migration version. |
| `elapsed_ms`, `delay_ms` | Duration of the step, and the wait before a retry or reconnect. |
| `reply_mode`, `mention`, `operation` | The channel's reply mode, whether Hoot was mentioned and the denied operation. |
| `chars`, `bytes`, `truncated`, `status`, `count`, `suppressed` | Reply length, injected memory bytes, Slack truncation, HTTP status, a count and repeats hidden by rate limiting. |

Logs never contain message text, answers, prompts, model output, credentials, headers, URLs, SQL parameters or error text from other libraries. Slack user IDs are omitted. Tool, model, provider and connection events are listed below under Tools, models and providers.

**Lifecycle.** Each request produces these events, in order:

| Event | Outcomes and reasons |
| --- | --- |
| `slack.ack` | Acknowledgement time in `elapsed_ms` by `transport` and HTTP `status` when applicable. |
| `slack.reaction` | The worker reports `added`, `already_reacted` or `failed` for the owl reaction. |
| `slack.socket` | `connected`, `disconnected` (`refresh_requested`, `slack_warning`, `closed`), `failed` with `attempt` and `delay_ms`, `recovered`, `waiting` (`workspace_not_claimed`). |
| `slack.admission` | `enqueued` with the new `run_id` (`mention`, `follow_up`, `ambient`, `button`). `ignored`: `channel_not_active`, `mentions_only`, `not_in_thread`, `thread_inactive`, `duplicate`, `policy_denied`, `other_workspace`. `failed`: Slack redelivers the event. |
| `queue.claim` | `claimed` by a worker. A failed claim names the database `reason`. |
| `run.smart` | Smart mode: `engage`, `clarify` or `silent` (`smart_declined`, `smart_unavailable`, `smart_timeout`). |
| `policy.deny` | The `operation` or `reason` (`audience_unverified`) that stopped the run. |
| `run.read` | `answered` with `chars`, or `cancelled` with a `reason`. |
| `run.investigate` | `failed` or `partial` with a fixed reason listed below. Failure replies end with `Reference: <first 8 characters of run_id>`. |
| `run.confirm` | `confirmed`, `cancelled` or `ignored` for a proposal button or command. |
| `slack.reply` | `sent`, `retry` (`rate_limited`), `rejected` (`slack_error` with Slack's `code`, `reply_too_long`, `stale_installation`) or `uncertain`. A truncated reply has `reason="truncated"`. |
| `slack.receipt` | The reply was `confirmed` by the API `response` or the Slack `echo`. |
| `queue.retry` | `scheduled` with `delay_ms`, or `waiting` for a Slack receipt. Hoot never posts the same reply twice. |
| `queue.lease`, `run.interrupted` | A worker stopped after a lost claim or changed scope (`lease_or_scope_lost`), a deadline (`lease_deadline`), or a database failure (`renew_database`, `renew_timeout`). |
| `run.finish` | Terminal state: `sent`, `silent`, `cancelled`, `failed`, `exhausted`, `unconfirmed` or `expired` (after 24 hours). |
| `startup`, `startup.migrate`, `shutdown` | Process start, migration result, listening address and failures with `reason` and `cause`. |

Repeated failures in background loops (`slack.socket`, `queue.claim`, `queue.cleanup`, `slack.invitation`) are logged once a minute at most, with the number of `suppressed` repeats.

**Worker recovery.** PostgreSQL grants a 30-second lease. Workers renew every 10 seconds during long calls. Each attempt has an eight-minute ceiling and ends earlier if the job expires. The [OpenRouter limits](openrouter.md) can shorten an attempt. Restart after changing them. Invalid combinations prevent startup. On shutdown workers stop taking new jobs and have up to eight seconds to finish active work.

If renewal takes longer than five seconds or fails, check PostgreSQL connectivity and lock contention. After a crash another worker can claim eligible work when the last lease expires. Hoot records delivery uncertainty before contacting Slack. Leave those runs in `reconcile` so a verified echo can confirm the post. Never reset a consumed confirmation or resend an uncertain action.

**Follow and isolate.** Replace `hoot` with your unit name.

```sh
# Follow live output, or only warnings and errors
journalctl -u hoot -f -o cat
journalctl -u hoot -f -o cat --grep '^ ?(WARN|ERROR) '

# Startup and migration problems since the last boot
journalctl -u hoot -b --grep 'event="startup'

# Every terminal state in the last hour that was not a sent reply
journalctl -u hoot --since -1h -o cat --grep 'event="run.finish"' | grep -v 'outcome="sent"'
```

**Example: a question got no reply.** The Slack link to the message ends in `/archives/C0123ABCD/p1765771810123456`. Its timestamp is `1765771810.123456`. Find the admission decision:

```sh
journalctl -u hoot --since today -o cat --grep 'ts="1765771810.123456"'
```

```text
INFO hoot{instance=hoot-1}: Slack message not queued event="slack.admission" outcome="ignored" reason="mentions_only" reply_mode="mentions" mention=false event_ref="Ev0A1B2C3D" channel="C0123ABCD" ts="1765771810.123456" elapsed_ms=4
```

The channel answers only mentions. If the line says `enqueued`, copy its `run_id` and isolate the run across every replica:

```sh
journalctl -u hoot --since today -o cat --grep 'run_id=6f1c2a9e-4b7d-4c1e-9a55-0d3e8f2b7c41'
```

```text
INFO hoot{instance=hoot-1}: Slack message queued event="slack.admission" outcome="enqueued" run_id=6f1c2a9e-4b7d-4c1e-9a55-0d3e8f2b7c41 reason="follow_up" reply_mode="smart" ...
INFO hoot{instance=hoot-2}:run{run_id=6f1c2a9e-4b7d-4c1e-9a55-0d3e8f2b7c41 stage=read attempt=1}: run claimed event="queue.claim" outcome="claimed"
INFO hoot{instance=hoot-2}:run{run_id=6f1c2a9e-4b7d-4c1e-9a55-0d3e8f2b7c41 stage=read attempt=1}: Smart mode stays silent event="run.smart" outcome="silent" reason="smart_declined" elapsed_ms=812
INFO hoot{instance=hoot-2}:run{run_id=6f1c2a9e-4b7d-4c1e-9a55-0d3e8f2b7c41 stage=read attempt=1}: run finished event="run.finish" outcome="silent" reason="smart_declined" elapsed_ms=1490
```

Smart mode decided the message did not need an answer. Mention Hoot to get a reply.

**Example: a reply says something went wrong.** A failure reply ends with a reference such as `Reference: 1f3a9c2e`. It is the start of the run ID:

```sh
journalctl -u hoot --since -1d -o cat --grep 'run_id=1f3a9c2e'
```

```text
WARN hoot{instance=hoot-1}:run{run_id=1f3a9c2e-... stage=read attempt=1}: investigation failed event="run.investigate" outcome="failed" reason="incomplete_reply"
WARN hoot{instance=hoot-1}:run{run_id=1f3a9c2e-... stage=send attempt=1}: Slack reply not cleanly posted event="slack.reply" outcome="retry" reason="rate_limited" code="ratelimited" status=200 truncated=false chars=96 elapsed_ms=143
INFO hoot{instance=hoot-1}:run{run_id=1f3a9c2e-... stage=send attempt=1}: run scheduled for another attempt event="queue.retry" outcome="scheduled" reason="slack_rate_limited" delay_ms=2000 elapsed_ms=150
INFO hoot{instance=hoot-2}:run{run_id=1f3a9c2e-... stage=send attempt=2}: Slack reply posted event="slack.reply" outcome="sent" reason="ok" status=200 chars=96 elapsed_ms=120
```

Read the `run.investigate` reason before changing settings.

| Reason | What to check |
| --- | --- |
| `missing_context`, `invalid_arguments` | Clarify the intended app, action or resource. Check that the channel has access to the requested tool. Check `model.call` for validation failures and `agent.budget` for exhausted repairs. |
| `repeated_call` | A duplicate request was stopped. Check earlier tool outcomes before asking for another operation. |
| `renderer_failed` | Use the text diagram. Check renderer availability before requesting another image. |
| `deadline`, `call_limit`, `cost_limit`, `context_limit` | Narrow the investigation. Hoot can use remaining time and budget for a final answer with tools disabled. |
| `incomplete_reply` | The reply failed completion checks. Check the finish reason and try a shorter question. |
| `access_denied`, `connection_missing` | Check permissions or connect the missing app. If channel authorization changes, expect cancellation without a reply. |
| `provider_failed` | Check the affected operation in `tool.call`. Other reads can still provide evidence. |
| `empty_result` | A successful lookup returned zero items. Check filters and time bounds. An empty page alone cannot establish service health. |
| `upstream_unavailable` | The answer service reported a temporary failure. Check retry events and try later. |
| `model_configuration` | The configured model identifier failed validation. Check the model in **Apps**. |
| `investigation_failed` | No more specific cause was confirmed. Use the run reference to inspect preceding events. |

A `slack.reply` with `outcome="rejected"` names Slack's error code, for example `not_in_channel` or `missing_scope`. Fix the Slack app or channel. Hoot does not retry a rejected reply.

### Tools, models and providers

Inside a run, the agent, the bundled plugins and the provider clients log the steps below. They share the `run{run_id=…}` span, so the same `journalctl --grep 'run_id=…'` shows them. They use these extra fields: `provider`, `plugin`, `tool`, `tools`, `model`, `turn`, `tools_offered`, `tool_calls`, `rounds`, `finish`, `empty`, `partial`, `replayable`, `decision`, `limit`, `used`, `max`, `requests`, `requests_left`, `calls_left`, `invalid_calls`, `corrections`, `skill`, `gates`, `unavailable`, `hint` and the token `input`, `output` and `cost`. Tool names are registered names, never text from the model. A failure adds a fixed `hint` with the next step.

| Event | What it shows |
| --- | --- |
| `agent.scope` | Capabilities of the channel's approved grants, such as `datadog:datadog,linear:linear,linear:writer`. A missing capability explains a missing tool. |
| `agent.tools` | Tools offered to the model, or `outcome="none"` with `text_only_route`, `explicit_lookup` or `evidence_preloaded`. |
| `model.call` | Each model attempt: `turn`, `attempt`, `tool_calls`, `finish`, and the budgets left after it: `requests_left` model requests and `calls_left` tool calls. A rejected attempt adds a reason. A local limit is `tool_budget` (too many tool calls), `call_budget` (too many model requests), `token_budget` or `cost_budget`. A reply that stopped early is `truncated_reply` (`finish="length"`), `filtered_reply` or `incomplete_reply`, never a call limit. A refused call is `invalid_arguments`, `unknown_tool`, `repeated_call` or `malformed_call`. `invalid_arguments` adds a fixed `cause`: `malformed_json`, `not_object`, `schema`, or for HTML mockups `unsupported_tag`, `oversize`, `unbalanced`, `unsupported_attribute`, `unsafe_style`, `too_deep`, `empty` or `no_markup`. Errors use `model_error` or `model_temporary`. |
| `agent.budget` | A local limit was reached: `limit` (`tool_calls`, `model_requests`, `input_tokens`, `output_tokens` or `cost` in hundredths of a cent), `used`, `max`, the `requests` and `tool_calls` so far, and `outcome="synthesizing"` or `outcome="stopped"`. |
| `model.synthesis` | Hoot stops tool use. The event records the reason, completed batches and remaining requests and calls. |
| `tool.rejected`, `tool.correction` | A call Rig refused (`unknown_tool`, `disallowed_tool`, `invalid_arguments`) with the run's `invalid_calls`, and `outcome="corrected"` when the next model reply was accepted, with the run's `corrections`. |
| `model.usage` | Token counts and cost of an accepted model reply. |
| `model.output` | The output allowance before a model request: `output`, the binding `limit` and the serialized estimate in `bytes`. The estimate is not a provider token count. |
| `tool.call` | Each executed tool with `elapsed_ms` and one outcome: `ok`, `empty` with `count=0`, `partial`, `drafted`, `unavailable` or `error`. |
| `tool.denied` | The check that refused a call: `credential`, `audience`, `scope_changed`, `gate_revoked` or `invalid_arguments`. A channel policy denial is `policy.deny` with `reason="tool_scope"`. |
| `provider.request` | One line per provider operation after retries, with `count`, `empty` and `partial` on success. Failures give `status` and a reason such as `timeout`, `connect`, `rate_limited`, `upstream_unavailable`, `unauthorized`, `http_rejected`, `graphql_errors`, `graphql_partial`, `write_rejected` or `too_large`. `replayable=false` marks writes and token exchanges, which are never retried. A successful write with `replayable=false` is a confirmed write. |
| `provider.retry` | `decision="retry"` with `delay_ms`, or `decision="give_up"` with `limit="attempts"` or `limit="retry_after"`. |
| `plugin.run` | A failed bundled plugin step with `plugin` and `plugin_exception`, `plugin_timeout`, `plugin_output` or `plugin_contract`. |
| `agent.run` | The final outcome with `tools_offered`, `tool_calls`, `rounds`, `requests`, `invalid_calls` and `corrections`. Reasons include `answered_with_tools`, `model_chose_no_tools`, `no_tools_offered`, `access_revoked`, `provider_failed`, `missing_connection`, `model_temporary` and `model_error`. For rejected replies, `cause` identifies the validation check. See `run.investigate` for the reason delivered to Slack. |
| `skill.load` | Reserved for plugin skills: the trusted `plugin` and `skill` IDs, a `revision` digest prefix, `outcome` (`offered`, `loaded`, `repeated`, `rejected`) with a fixed `reason`, and the `chars` of loaded Markdown. Never its text. |
| `connection.test`, `connection.retest`, `credential.save`, `oauth.callback`, `oauth.refresh` | Apps setup steps, outside any run. Failures report `rejected`, `forbidden`, `stale`, `missing`, `client_missing`, `refresh_failed` or `error`. |

An empty result is only reported when the provider answered successfully. An error never carries `count` or `empty`.

```sh
# Runs stopped by a local limit or a refused model reply
journalctl -u hoot --since today -o cat --grep 'event="(agent.budget|tool.correction)"|reason="(limit_reached|invalid_call|incomplete_reply)"'

# Empty results and runs where the model skipped the offered tools
journalctl -u hoot --since today -o cat --grep 'outcome="empty"|model_chose_no_tools'

# Provider timeouts and rate limits
journalctl -u hoot --since today -o cat --grep 'event="provider.request".*reason="(timeout|rate_limited)"'

# Failed connection tests and token refreshes
journalctl -u hoot --since today -o cat --grep 'event="(connection|oauth|credential)\.[a-z]+" outcome="error"'
```

**Example: Linear returned no projects.** The model was offered `linear_list_projects`, called it, and Linear answered with an empty list:

```text
INFO hoot{instance=hoot-1}:run{run_id=8f0c2b6e-… stage=read attempt=1}:agent: tools offered to the model event="agent.tools" outcome="offered" count=24 tools=…,linear_list_projects,…
INFO hoot{instance=hoot-1}:run{run_id=8f0c2b6e-… stage=read attempt=1}:agent: model call event="model.call" model="google/flash" turn=1 attempt=1 outcome="ok" tools_offered=24 tool_calls=1 finish="tool_calls" elapsed_ms=812
INFO hoot{instance=hoot-1}:run{run_id=8f0c2b6e-… stage=read attempt=1}:agent: provider request event="provider.request" provider="linear" operation="projects" outcome="empty" count=0 empty=true partial=false replayable=true elapsed_ms=143
INFO hoot{instance=hoot-1}:run{run_id=8f0c2b6e-… stage=read attempt=1}:agent: tool call event="tool.call" tool="linear_list_projects" turn=1 outcome="empty" count=0 empty=true partial=false elapsed_ms=151
INFO hoot{instance=hoot-1}:run{run_id=8f0c2b6e-… stage=read attempt=1}:agent: investigation finished event="agent.run" model="google/flash" outcome="answered" reason="answered_with_tools" tools_offered=24 tool_calls=1 rounds=2 unavailable=0 elapsed_ms=2210
```

Hoot skips the entire batch if an offered tool has invalid arguments. It can ask for corrections twice per run within the existing request, time and cost limits. Each skipped call still consumes a call slot. The model receives fixed hints paired with the original call IDs and must use fresh IDs. A later `tool.correction` means the model returned an acceptable reply. Check `tool.call` to see which operations actually ran. After two unsuccessful repairs, `model.synthesis` reports `repair_limit` and Hoot asks for a text answer with tools disabled.

Hoot uses existing evidence for identical reads and checks current access before sending it. Reused IDs and repeated draft attempts stop tool use. A correction cannot approve a draft. Authorization and provider failures never trigger argument repair.

If instead `agent.run` shows `reason="model_chose_no_tools"`, the model answered without calling the tool. `model.call outcome="rejected" reason="invalid_arguments" tool="linear_list_projects"` means Hoot refused the arguments before anything ran. `reason="graphql_errors"` or `reason="unauthorized" status=401` on `provider.request` means Linear refused the request.

**Example: a Datadog search timed out.**

```text
INFO …:agent: retrying temporary provider failure event="provider.retry" provider="datadog" operation="request" attempt=1 decision="retry" reason="timeout" delay_ms=298
INFO …:agent: retrying temporary provider failure event="provider.retry" provider="datadog" operation="request" attempt=2 decision="retry" reason="timeout" delay_ms=442
WARN …:agent: giving up on temporary provider failure event="provider.retry" provider="datadog" operation="request" attempt=3 decision="give_up" reason="timeout" limit="attempts"
WARN …:agent: provider request event="provider.request" provider="datadog" operation="logs" outcome="error" reason="timeout" replayable=true elapsed_ms=37011 hint="provider slow or unavailable, retry later"
WARN …:agent: tool call event="tool.call" tool="datadog_search_logs" turn=1 outcome="unavailable" reason="provider_failed" elapsed_ms=37020
```

**Example: the model failed.** Temporary failures are retried, then the run ends:

```text
WARN …:agent: model call event="model.call" model="google/flash" turn=1 attempt=1 outcome="error" reason="model_temporary" tools_offered=24 elapsed_ms=30012
INFO …:agent: retrying temporary provider failure event="provider.retry" provider="openrouter" operation="chat" attempt=1 decision="retry" reason="upstream_unavailable" delay_ms=240
WARN …:agent: giving up on temporary provider failure event="provider.retry" provider="openrouter" operation="chat" attempt=3 decision="give_up" reason="upstream_unavailable" limit="attempts"
WARN …:agent: investigation finished event="agent.run" model="google/flash" outcome="failed" reason="model_temporary" tools_offered=24 tool_calls=0 rounds=1 elapsed_ms=91530
```

**Example of a batch exceeding the call limit**

After five calls the model requested two more. Hoot skipped both and used the earlier results to answer with tools disabled.

```text
WARN …:agent: model call event="model.call" model="google/flash" turn=4 attempt=1 outcome="rejected" reason="tool_budget" tools_offered=24 tool_calls=2 finish="tool_calls" requests_left=3 calls_left=0 elapsed_ms=2140
WARN …:agent: investigation budget reached event="agent.budget" limit="tool_calls" used=7 max=6 outcome="synthesizing" requests=4 tool_calls=5
INFO …:agent: ending investigation event="model.synthesis" reason="tool_budget" requests_left=3 calls_left=1 turn=3
INFO …:agent: investigation finished event="agent.run" model="google/flash" outcome="answered" reason="answered_with_tools" tools_offered=24 tool_calls=5 rounds=5 requests=5 invalid_calls=0 corrections=0 elapsed_ms=9820
```

A reply cut off by the output token limit shows `reason="truncated_reply" finish="length"` instead, and no `agent.budget` line. A mockup refused for a tag outside the allowed list shows `reason="invalid_arguments" cause="unsupported_tag" tool="artifact_create_html"`. One refused for length shows `cause="oversize"`.

## Slack handoff storage

Apply migration 0027 and reapply the table grants above before deploying. All replicas need access to both handoff tables. Selections and random destination references expire after five minutes. Rows contain Slack identifiers, a selected permalink or a message fingerprint, and are deleted with the source run. They contain no destination transcript.

To remove the tables, stop newer replicas and run [the handoff rollback](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0027_handoff.sql) with `psql -1` as the migration role. Outstanding references will stop working.

### Approved handoff delivery

Apply migration 0028 before enabling handoffs and upgrade all workers together. It extends the existing tables and retains encrypted drafts until the source run is removed. Only eligible answers completed after this migration can supply source evidence. Keep the encryption key consistent across replicas. Enable Slack interactivity and message events for confirmations and delivery receipts.

A preview parks its source run until a click or expiry. Before calling Slack the worker records `reconcile` in `handoff_destinations`. A successful response or verified bot echo records the reply timestamp. Only a definite rate limit permits another dispatch. If the result remains unknown, check the destination in Slack before starting a new request. Never reset a pending send manually. Keep message text, links and approval identifiers out of diagnostics.

To roll back, stop workers, let outstanding approvals expire and run [the outbox rollback](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0028_handoff_outbox.sql) with `psql -1` before rolling back 0027. This removes pending previews and continuation summaries.

## Multipart Slack replies

Stop older workers before enabling multipart delivery. Apply migration 0029 with the migration role and restart all replicas on the same release. The existing queue_runs privileges cover the remaining rendered sections and per-part receipts. For rollback, drain pending multipart replies first, stop workers and run migrations/rollback/0029_slack_parts.sql with psql -1. The script refuses to discard pending parts.

## Dashboard destinations

The dashboard has one sidebar for Slack channels and workspace settings. Channel pages use
`?channel=<id>&tab=<tab>` with General, Tools & access, Memory, Automations and Activity.
The workspace has Connections (`?connections`) and Settings (`?settings=<section>`) with
General, Intelligence, Administrators, Security and Advanced sections.

Old links keep working on refresh: `?activation`, `?apps`, `?admins`, `?memory`, `?projects`
and the channel tabs `scheduled`, `triggers` and `artifacts` all resolve to their replacement
view. The sidebar remembers recently visited channels per team and signed-in actor, and clears
them on sign-out.

## Install a plugin from Apps

Apply migrations through 0031 and the service grants above on the shared database.
Sign in as an owner or admin. In **Apps**, choose **Install or update**.
Enter a scoped npm name and an exact version, or leave the version blank
to resolve latest once. For a local install select a prebuilt .hoot file
up to 2 MiB. Hoot reads the archive in memory. It never runs npm scripts,
installs dependencies or builds source.

Compare the displayed SHA-256 with a digest obtained independently from
the publisher. For npm, Hoot also checks the tarball against the registry's
SHA-512 value. The account reported by npm is a claim. Neither checksum
authenticates the author. Check the destinations, credentials, tools and
skills before accepting the capabilities. Pending reviews last one hour.
Another admin can open the same review from Apps on any replica.

Connect and test the app through its generated form. New plugins have no
channel access. In **Installed plugins** choose the Slack channel ID and
confirm read access. This can activate Hoot in that channel. Only reads
that support an empty resource scope can be shared here. Writes and
operations requiring a resource selection stay off.

Refresh status to see which committed revisions workers have loaded.
Workers report every 30 seconds and after notifications. Reports expire
after 90 seconds. A failed registry load appears as incompatible or
unavailable. Check the worker logs and binary compatibility. An admin can
disable a release, review the previous release for rollback or uninstall.
Disabling, uninstalling or changing permissions revokes channel approvals.
Recheck saved settings after a release change. Uninstall retains encrypted
settings and release history. Disconnect first to delete credentials.

To roll back migration 0030, stop upgraded replicas and run
migrations/rollback/0030_plugin_reviews.sql with psql -1. This discards
pending reviews, worker reports and pending login URLs. Committed releases
and grants remain in the registry.


## Discover and update plugins

**Discover plugins** searches bundled plugins, staged community packages
and the installation history retained on this workspace. Stage a public
GitHub release with the exact owner/repository and tag (1.2.3 or v1.2.3),
or leave the tag blank for the latest stable release. Publish one prebuilt
plugin.hoot asset with a GitHub SHA-256 digest. Source archives, drafts,
prereleases and mismatched versions are rejected. Compare the release
and asset IDs and digest with a trusted source.

By default HOOT_ROLE=all includes update polling. HOOT_ROLE=scheduler
runs only the plugin update scheduler with the usual Hoot configuration.
Other role values skip plugin polling. Each scheduler checks one source
at a time, waiting 30 seconds between attempts. PostgreSQL holds claims
for two minutes and caches successful checks for six hours. Failures
back off from 15 minutes to 16 hours. A failed check preserves the last
verified candidate and the running installation.

Refresh Apps to review a newer release. Notes are supplied by the
publisher (release body or npm releaseNotes). Compare setup fields,
permissions and skill text. Disconnect before approving incompatible
settings changes. Only approval can activate a candidate. Rollback uses
the previously approved archive even when the source is unavailable.

Before reverting migration 0030 or 0026, stop the schedulers and upgraded
replicas and run migrations/rollback/0031_plugin_updates.sql with psql -1.
This discards update notices, cached downloads and source evidence.
Installed archives, digests and approval history remain.

## Shared Slack thread history

Set the same environment on every replica and restart them together. Omitted values use the defaults below. Empty, signed, nonnumeric or out-of-range values fail startup.

| Variable | Default | Effect |
| --- | --- | --- |
| `HOOT_THREAD_RETENTION_DAYS` | `1` | Store confirmed turns for 1–3650 periods of 24 hours from receipt of each question. Only an explicit `0` opts into indefinite retention. |
| `HOOT_THREAD_TURNS` | `12` | Consider the newest 1–50 confirmed question and answer pairs for initial context. All parts of one reply count once. |
| `HOOT_SLACK_MESSAGE_BYTES` | `6000` | Accept 1–40,000 UTF-8 bytes for the current Slack message, including in Smart mode. |

For a month of storage with a short prompt, use `HOOT_THREAD_RETENTION_DAYS=30` and `HOOT_THREAD_TURNS=6`. The current question, live Slack discussion and tool results have separate limits. Rig keeps complete recent pairs within 4,096 estimated tokens and 16 KiB of serialized history. Smart triage uses at most three recent pairs and skips the checkpoint. Hoot counts JSON escaping, authorized Notes and tool schemas and reserves answer capacity. Set `HOOT_SLACK_MESSAGE_BYTES=40000` on all replicas for longer questions. This does not increase model limits or spend allowances. If the question cannot fit, shorten it or split it across messages. Smart stays silent when it cannot classify an ambient message. Request byte limits, model context and run token budgets still apply, including to Smart decisions. Moving out of the window leaves a turn in storage and does not trigger a Notes write. Authorized thread reads can request older retained turns.

Hoot saves each confirmed question and answer, including clarifying questions and offers, independently of Notes extraction and handoff eligibility. If the latest exchange is missing after an upgrade, Hoot can use the requester's still-live delivery receipt for the same thread and access scope. This fallback ends when the queue record expires. It does not import messages from Slack or restore forgotten history.

Answers that used recalled notes have a separate encrypted history for the requester. Hoot checks that the same note revisions are still visible and carries those restrictions into follow-ups. Other participants, shared checkpoints and handoffs cannot use those turns. The Slack reply itself remains visible wherever it was posted. Upgrade all replicas together because older workers can discard requester-scoped turns during cleanup. No new database grant or migration is needed for this change.

After final delivery Hoot can make an additional paid, tool-free OpenRouter call to summarize older confirmed turns. A replica processes one root at a time, in batches of at most 64 turns. Each attempt has a 12-second timeout, at most 1,024 output tokens and a ceiling of 720,000 micro-USD under the existing routing price limits. Use a provider key spend limit to cap total spend across threads. An interrupted or rejected attempt will not be charged again for the same prefix. A longer prefix can be tried after another delivery. Look for `thread.summary` warnings if checkpoints stop advancing.

The encrypted checkpoint belongs to a single thread and audience. It carries the goal, decisions and corrections, outstanding and completed work, explicit owners and references with attribution. Treat these as leads. Hoot checks access again before model use and delivery. A missing Slack page or unavailable checkpoint leaves gaps, which Hoot flags alongside recent evidence. This summary cannot authorize actions, become a shared Note or serve as handoff evidence.

On restart a shorter finite policy caps existing deadlines from the original question time, including turns previously kept indefinitely. A longer policy or zero applies to new confirmations and cannot extend an existing deadline. Pre-upgrade turns retain their original deadlines. Expired evidence becomes unreadable immediately and cleanup normally runs every minute. A checkpoint expires at the earliest evidence boundary and is discarded on purge. Loss of channel access, changed grants, a paused channel or a replaced installation can remove history sooner, even under indefinite retention. Muting and the follow-up window still control participation.

Raw jobs, watches and delivery payloads remain on the 24-hour queue clock. Approval buttons still expire after ten minutes. Hoot excludes recalled content, proposal and button flows, watch notifications and unconfirmed sends from shared history. The queue and Slack can hold their own copies. Forgetting stored history does not delete Slack messages, independent Notes or backups. The database retains routing, grant, timestamp and sequence metadata alongside authenticated ciphertext. Protect snapshots and WAL archives, keep the installation key and key ID separately, and apply your deletion policy to restored backups before serving traffic. Monitor disk usage when opting into indefinite storage.

### Upgrade and rollback

Stop all workers, back up PostgreSQL, apply migrations 0034 and 0035 with `hoot migrate` and repeat the service grants above. The first `hoot serve` imports eligible unexpired replies under the installation key before starting workers. Migration caps locally extended job deadlines at 24 hours without restarting expired work.

For rollback, drain pending answers, stop replicas and run `psql -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0035_thread_compaction.sql` to remove maintenance claims and delivery fences. This preserves encrypted history. To also roll back thread storage run `psql -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0034_thread_history.sql` as the migration role before starting the previous release. The script refuses to lose longer-lived turns or checkpoints or expose forgotten queue rows. If blocked, let the newer release drain and purge the affected data first. To retire indefinite storage, restart with a finite policy. The rollback leaves repaired job deadlines in place.

## Project threads

Migration 0036 uses the existing runtime grants on `queue_threads` and `queue_runs`. No new Slack scopes are requested. See [Slack setup](slack.md) for event coverage and examples.

The shared goal, decisions and tasks occupy at most 8 KiB encrypted on the existing root. The project deadline is fixed at confirmation using `HOOT_THREAD_RETENTION_DAYS` (default 24 hours, explicit zero indefinite). Edits, pause and resume never renew it. To allow multi-day projects, configure the same longer policy on all replicas before starting them. Reducing the policy shortens existing deadlines on startup. Conversation turns still expire individually. Summaries and verified references follow the existing checkpoint rules. Ordinary queue and approval content remains subject to the 24-hour ceiling.

Cleanup clears expired projects and those without an active matching channel and plugin scope. Forget removes the history, cancels scoped queue work and keeps a content-free root marker to prevent automatic Slack rereads, plus delivery identifiers for the confirmation. It does not erase Slack, separate Notes or external service records. Audit events `project.change` and `project.dashboard` record operation and opaque identifiers without project text.

To roll back, drain queued work and stop all replicas. Run `psql -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0036_projects.sql` as the migration role before rolling back 0035. This discards project records and retains ordinary thread history. Older versions do not suppress automatic Slack rereads.

### OAuth client registration (0037)

Grant the runtime role SELECT, INSERT, UPDATE and DELETE on `plugin_oauth_clients`. All replicas need the same encryption key and public URL. The table retains encrypted registration responses and unresolved attempts across disconnects. No existing credential or grant is converted.

If a registration outcome is unknown, reconcile it with the issuer before retrying. Prefer entering the recovered public client ID in Apps. Only after confirming that no client was created, stop all replicas and have the database operator remove the specific unresolved row by team, plugin, connection and attempt UUID with `ciphertext IS NULL`. Restart and click Connect.

To roll back, stop all replicas and back up the table securely. Run `psql -v ON_ERROR_STOP=1 -1 -f migrations/rollback/0037_oauth_clients.sql` as the migration role. This removes registration history including unresolved attempts. Restore the history before re-enabling automatic registration.

### Resume Slack requests after MCP login (0038)

Run `hoot migrate` before starting the updated workers. Drain older workers before enabling this flow. All replicas need the same encryption key and status configuration. Enable interactivity for the configured transport in the [Slack guide](slack.md).

When a gateway sends a structured URL challenge, the requester sees private sign-in links, **I’ve signed in** and **Cancel** in the original thread. Only that requester can use the controls. Access acquired through the gateway can be shared by the channel. If you use only gateway OAuth, click **I’ve signed in** after completing all links. Hoot keeps the original question and tool arguments.

For automatic completion checks, configure these three environment variables together on each worker. The first value is the actual installed plugin ID. This release supports one polling endpoint per installation.

```sh
HOOT_MCP_STATUS_PLUGIN=sample
HOOT_MCP_STATUS_URL=https://api.example.com/v1/auth/status
HOOT_MCP_STATUS_TOKEN=<server-side API key for the gateway's project>
```

Inject the token from secret storage. Use a credential allowed to read authorization status in the gateway's project. The gateway OAuth grant alone does not establish this permission. Hoot sends a bearer-authenticated GET to the configured HTTPS endpoint on the gateway origin with `id` and `include_token=false`. The endpoint must recognize the challenge IDs. The plugin and model never receive the status credential or response. Hoot polls about every ten seconds while pending. A failed authorization stops the request. If the endpoint is unavailable the private button still works.

Hoot stores the invocation and opaque state encrypted in the existing queue. It releases the worker while waiting, then rechecks channel access, plugin revision, connection and the planned request. A completed read goes back to the model as evidence for the original question. Hoot resumes a confirmed write only for a stateful challenge on that exact operation within its original approval window, using a single-use receipt. An ambiguous write is never automatically repeated. Waits expire after at most 15 minutes. A second challenge or a legacy `-32042` error requires a fresh request. Dashboard connection tests still require a manual retest.

To roll back, drain all workers first. The rollback for 0038 cancels pending authorizations and drops their encrypted payloads.

## Channel approvals and Notes

Stop older workers and apply migration 0039 before starting the new binary. For an existing installation, run the following as the migration owner.

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON channel_action_policy, channel_action_runs TO hoot_app;
```

Explicitly saved notes use the existing encrypted Notes tables and grants. They follow durable Notes retention (indefinite by default) and the same forget rules. Drain pending actions before rolling back migration 0039.

### MCP discovery and thread routes (0040)

Apply migration 0040 before starting the updated workers. Grant the runtime role access to the new table as the migration owner.

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON mcp_context TO hoot_app;
```

Hoot keeps encrypted discovery metadata for up to 45 minutes. The cache is shared by workers for the same workspace, channel, grants, connection and installed revision. A gateway sign-in invalidates older discovery for that plugin. The host stores tool names, short descriptions, input field names, types, required flags, standard boolean annotations and supported schema constraints such as size and numeric limits. Rig registers up to 32 compatible remote operations on the next turn and restores direct tools on subsequent messages. Older records without schemas remain routing hints until the gateway lists the tools again. It excludes result content, input values, examples, defaults and selection IDs.

The separate encrypted route for a completed call contains only the dispatcher and remote tool names. Hoot loads up to six recent routes from that thread. Private receipts stay scoped to the requester. Expired or forgotten runs cannot supply context. Cached data helps the model select a route. A new run still needs fresh evidence for read-only passthrough and may need a new selection ID.

Drain updated workers before applying `migrations/rollback/0040_mcp_discovery.sql`. Rolling back removes cached metadata and route history.

For diagnostics, `plugin.discovery` reports failures to read or save metadata. `plugin.output` with `reason="max_length_reached"` indicates a possible clipped projection. `notes.save` reports a saved note or a fixed rejection reason without note content.

### Scheduled thread replies (0041)

Apply migration 0041 and run the following grant as the schema owner. Upgrade all workers together before creating schedules so every worker enforces read-only turns.

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON thread_wakes TO hoot_app;
```

Workers poll PostgreSQL alongside the normal queue. No cron process or new Slack scope is required. The pending prompt is encrypted with the workspace key. Proposals and active runs follow the regular queue retention rules. A due prompt becomes a normal queued turn in the same transaction that consumes the schedule. If Hoot is offline, a wake can catch up for up to 24 hours. Check `schedule.wake` for the queued count. Zero means the scheduled turn was no longer eligible.

Drain pending schedules and scheduled deliveries before running `migrations/rollback/0041_thread_wakes.sql` in a transaction.

### Saved links in explicit notes

A user can write “Release tracker https://linear.app/example/issue/ENG-42 remember this” or “Remember this https://cursor.com/agents/bc-123”. Use one bare URL or Slack’s angle-bracket form. A short description is optional. Identifiers and digits can appear in the URL. The ordinary note privacy and action filters still apply to the description. Automatic learning never extracts bookmarks.

Install the updated Hoot binary first. For Cursor, review and install the new archive from `extensions/cursor/plugin.hoot` and check channel sharing after the permissions review. Older encrypted notes require no migration. Bookmarks use durable Notes retention, revision history and author or admin removal rules. “Forget that link” removes a unique bookmark. If several match, Hoot asks for clarification without deleting either candidate; use “forget that” followed by the original URL.

A channel must have a live read grant for the plugin. Hoot checks available grant fields such as repository owner and site. A bookmark is user-supplied data and does not prove the upstream account can access that resource. Personal DM bookmarks stay in that DM and are limited to enabled plugins. Hoot never opens saved links automatically. Use the usual tools and confirmations to act on a reference. HTTPS only, up to 512 bytes, with no userinfo, query, fragment, percent escapes or custom port.

### Slack native status and live plans (0048)

Apply migration 0048 before starting workers that publish native Slack agent-session status or editable plan checklists. Grant the runtime role access to the new tables as the migration owner.

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON queue_plans, slack_thread_status TO hoot_app;
```

`queue_plans` stores one encrypted latest progress snapshot per logical request plus metadata, revisions, the Slack plan message timestamp and bounded retry fields. The snapshot content is authenticated encryption; task labels are not stored in plaintext. `slack_thread_status` stores only the latest lifecycle state per thread so replicas serialize transitions. Plans follow the originating queue run's expiry and are removed by normal queue cleanup. Existing Slack scopes (`chat:write`) are enough. Optional native Stop requires subscribing to the `agent_session_stopped` event; without that subscription Slack shows a noninteractive indicator and Hoot retains ordinary text Stop. Drain pending plan deliveries before running `migrations/rollback/0048_slack_plans.sql`; rolling back discards encrypted checklist rows and status serialization rows without changing final answer receipts.

### Channel behavior, guidance and locks (0047)

Apply additive migration 0047 with `hoot migrate` before starting the updated binary. It adds the behavior revision, sleeping Smart idle clock, per-field member-edit locks, encrypted channel instructions and workspace guidance, plus the content-free `channel_behavior_audit` table. Existing channel rows keep admin-only member-edit locks during the upgrade; newly activated channels start unlocked with that policy shown during setup. Reapply the runtime grants as the schema owner:

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON channel_behavior_audit TO hoot_app;
```

Instructions and workspace guidance use the existing workspace encryption key and key ID with authenticated encryption. Raw tables, audit rows, queue proposals and logs contain ciphertext or changed field names, never instruction text. Keep backups and the key protected together. Changing the key without re-encrypting makes guidance unreadable.

**Rolling upgrade and rollback.** Apply 0047 first, then start all replicas on the new release. Older replicas may ignore the new rows and keep using legacy reply modes; drain queued turns and pending approvals before switching traffic if all replicas must agree on new modes. To roll back, stop newer replicas, back up PostgreSQL, and run [the 0047 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0047_channel_behavior.sql) with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before starting the older binary. The rollback maps sleeping Smart and every-conversation channels back to legacy Smart settings and removes encrypted guidance. Restore from backup if you need to retain the new tables. Restricted service grants for tables introduced after 0016 remain additive; no provider-specific migration is required for installed plugins or hosted MCP apps.

### Optional outbound destination restrictions (0049)

Migration 0049 adds workspace and channel network rule tables plus content-free policy audit rows. Empty rule sets preserve the existing approved plugin behavior. When a workspace rule set is present, only listed exact HTTPS origins may be called; when a channel rule set is present, it intersects the workspace set and an omitted origin is denied even if the workspace allows it. Origins must match an approved plugin operation origin; documentation links are never accepted as network grants.

Apply 0049 with `hoot migrate` and add the runtime grants:

```sql
GRANT SELECT, INSERT, UPDATE, DELETE ON workspace_network_rules, channel_network_rules TO hoot_app;
GRANT SELECT, INSERT ON network_policy_audit TO hoot_app;
```

The broker checks the actual outbound origin before every send and allowed text redirect hop, including retries and hosted MCP, against live rules. OAuth sign-in and installation traffic stay separate and continue to use their existing reviewed destinations. Admin previews show affected plugins and channels; committing requires the current policy revision, so a stale preview cannot overwrite a newer change. Audit rows contain only fixed outcomes/reasons, actor, revision and safe references, never URLs or payloads.

To roll back, stop newer replicas and run [the 0049 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0049_channel_network_policy.sql) with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before starting the older binary. Removing restrictions returns to the approved plugin ceiling; it never expands beyond reviewed grants and origins.
