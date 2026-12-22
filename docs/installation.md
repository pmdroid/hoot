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

Connect to the **hoot** database as the schema owner and apply the complete runtime grant block below after migrations. The block is safe to reapply after upgrades. If your database or service role uses a different name, replace `hoot` in the database grant or `hoot_app` throughout, respectively.

```sql
-- Hoot runtime grants (CI-checked)
GRANT CONNECT ON DATABASE hoot TO hoot_app;
GRANT USAGE ON SCHEMA public TO hoot_app;
GRANT SELECT ON _sqlx_migrations TO hoot_app;

GRANT SELECT, INSERT, UPDATE, DELETE ON workspace, dashboard_owner,
    dashboard_admin, dashboard_login, dashboard_session, connection_credentials,
    queue_threads, queue_inbox, queue_runs, queue_plans, slack_thread_status,
    thread_wakes, thread_turns, handoff_selections, handoff_destinations,
    channel_settings, channel_invitations, channel_grants, channel_action_policy,
    channel_action_runs, workspace_network_rules, channel_network_rules,
    plugin_credentials, plugin_settings, plugin_setup_candidates, plugin_setup_reads,
    visual_artifacts, image_generations, plugin_oauth_state, plugin_oauth_clients, plugin_grants,
    plugin_write_receipts, plugin_workers, memory_documents, memory_dm_receipts,
    mcp_context, mcp_skill_snapshots TO hoot_app;

GRANT SELECT, INSERT ON plugin_provenance, plugin_notices, plugin_versions,
    plugin_history, plugin_pins TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON plugin_checks, plugin_installations TO hoot_app;
GRANT SELECT, INSERT, DELETE ON plugin_reviews TO hoot_app;
GRANT UPDATE (id, payload, digest, evidence) ON plugin_reviews TO hoot_app;

GRANT INSERT ON audit_log, channel_behavior_audit TO hoot_app;
GRANT SELECT, INSERT ON network_policy_audit TO hoot_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO hoot_app;

GRANT SELECT, INSERT, UPDATE, DELETE ON paws_notification_events,
    paws_webhook_bindings TO hoot_app;
GRANT SELECT, INSERT, DELETE ON linear_paws_notification_origins TO hoot_app;
GRANT UPDATE (issue_id) ON linear_paws_notification_origins TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON personal_plugin_grants TO hoot_app;
GRANT SELECT, INSERT, DELETE ON personal_plugin_oauth_pending TO hoot_app;
GRANT SELECT, INSERT ON personal_plugin_write_claims TO hoot_app;

GRANT SELECT, INSERT, DELETE ON mcp_tool_catalog_approvals,
    native_mcp_catalog_approvals, native_mcp_channel_reads TO hoot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON native_mcp_connections,
    native_mcp_oauth_pending, native_mcp_oauth_grants TO hoot_app;
GRANT SELECT, INSERT ON native_mcp_oauth_apps, native_mcp_dcr_attempts TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON native_mcp_discovery_status TO hoot_app;
GRANT SELECT ON channel_workspace, native_mcp_catalog_current_connections,
    native_mcp_catalog_current_approvals TO hoot_app;
-- Recording a Linear origin takes a row lock through this join view.
GRANT UPDATE (scope_revision) ON channel_workspace TO hoot_app;
GRANT EXECUTE ON FUNCTION mcp_skill_snapshots_current(), mcp_tool_catalog_approvals_current(),
    hoot_native_mcp_live_read(uuid, uuid, text, uuid, boolean),
    hoot_native_mcp_record_read(uuid, uuid, uuid),
    hoot_native_mcp_delivery_read(uuid, uuid),
    hoot_configured_mcp_origins(text, bigint) TO hoot_app;
-- Optional: keep one previously used, still-authorized tool in discovery.
GRANT EXECUTE ON FUNCTION hoot_native_mcp_record_tool(uuid, uuid, uuid, text),
    hoot_native_mcp_recent_tools(uuid, uuid, uuid) TO hoot_app;
```

Keep the runtime role separate from the schema owner. Do not give `hoot_app` direct access to `native_mcp_run_reads` or `native_mcp_delivery_reads`: host functions enforce the current run and lease before reading or recording those receipts.

### Rolling back a migration

At startup Hoot compares the migrations recorded in the database with the ones built into the executable and stops with `Migration mismatch` on any difference. To return to an older executable, undo the newer migrations first:

1. Back up PostgreSQL and stop every replica of the newer release. Drain queued work where the notes for a migration ask for it.
2. As the migration role, run the script in `migrations/rollback` for each migration the older executable does not have, newest first, in one transaction. Every migration has a script of the same name. For example, to return to the release before 0088:

   ```sh
   psql "$MIGRATION_DATABASE_URL" -v ON_ERROR_STOP=1 -1 \
     -f migrations/rollback/0089_image_generation.sql \
     -f migrations/rollback/0088_native_mcp_preview_actors.sql
   ```

3. Reapply the runtime grants of the older release, then start the older executable.

Each script restores the schema of the migration before it and removes its own row from `_sqlx_migrations`, so the older executable finds exactly the migrations it was built with. The scripts do not open a transaction of their own. Always pass `-1`: with it, a script that fails changes nothing, and neither do the other scripts of the same run. The comment at the top of a script says what it discards, and some scripts refuse to run until pending work is drained or a setting is changed. A rollback does not bring back data that the migration or the script removed; restore the backup if you need it.

The older executable also checks its bundled plugins. If a bundled plugin changed between the two releases and is enabled, the older executable stops with `unapproved embedded upgrade`. Disable that plugin in the newer release before you roll back. It stays disabled under the older executable, which cannot run the newer bundle, until you upgrade again. Never edit database pins by hand.

`tests/check-rollbacks.sh` checks every script against a disposable PostgreSQL server, and CI runs it for every change. It compares schemas and migration records in an empty database. It does not check what a script does to stored rows.

### Upgrading to named function privileges

Migration 0090 changes who may call four functions that run with the schema owner's rights: `hoot_native_mcp_live_read`, `hoot_native_mcp_record_read`, `hoot_native_mcp_delivery_read` and `hoot_configured_mcp_origins`. Until now every database role could call them. After the migration only the schema owner and the roles named in the grant block above can. The migration changes no table and no data.

The grant block now names `hoot_configured_mcp_origins`, which the service role used to reach through the default for every role. Apply the grants before you migrate, so that the service role never loses a function it calls:

1. Connect as the schema owner and run this statement. On a database that is already at migration 0089 you can reapply the whole grant block instead.

   ```sql
   GRANT EXECUTE ON FUNCTION hoot_native_mcp_live_read(uuid, uuid, text, uuid, boolean),
       hoot_native_mcp_record_read(uuid, uuid, uuid),
       hoot_native_mcp_delivery_read(uuid, uuid),
       hoot_configured_mcp_origins(text, bigint) TO hoot_app;
   ```

2. Run `hoot migrate`.
3. Reapply the complete grant block as after any upgrade.

If you migrate first, hosted MCP reads and the channel page's list of MCP destinations fail with a permission error until you apply the grants. No data is lost, and applying the grants fixes it without a restart. A database below migration 0079 does not have all four functions yet. There, stop the service, migrate, apply the grant block and start the service, as for a first installation.

If another role of yours calls these functions, grant it `EXECUTE` by name in the same way. To roll back, run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0090_definer_function_privileges.sql) with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role. It returns the four functions to the PostgreSQL default and needs no replica to stop.

### Upgrading to sealed sign-in verifiers

Migration 0091 adds three columns to `plugin_oauth_state`. While someone connects an app that uses PKCE, Hoot keeps the verifier for that sign-in for at most ten minutes. It is now encrypted with `HOOT_ENCRYPTION_KEY` and bound to that pending sign-in, like stored app credentials, instead of being kept as text. The migration changes no existing row and needs no new grant. A sign-in that was started before the upgrade still finishes. While old and new replicas run side by side, a sign-in that starts on a new replica and returns to an old one fails, and the person starts it again.

To roll back, stop every replica of the newer build, then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0091_plugin_oauth_state_sealed_verifier.sql) with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before you start the older binary. It removes pending sign-ins that hold an encrypted verifier, so those people start again. Connected apps are unaffected.

### Upgrading to the runtime registry

Apply migration 0026 and the runtime grants above before starting Hoot. Drain
older workers before the first upgrade so they cannot bypass registry checks.
Start one replica first to seed the bundled defaults and pin existing queued
work. Other replicas can then start against the same database. All replicas
must have identical embedded planners while those plugins use legacy host
outputs. Drain workers before upgrading. A reviewed replacement starts a
new epoch, so queued work cannot use the replacement under an old approval.
Disabled installations stay disabled and removed plugins stay removed.

For each plugin, `src/registry/upgrades.json` pins the exact compiled SHA-256
digest in `current` and lists the reviewed predecessors it accepts in `from`.
Only reviewed embedded installations published by Hoot qualify. Third-party
archives have a separate approval flow.

If startup reports an unapproved embedded upgrade, the registry transaction
rolls back. Check the plugin ID and both digests against the release, verify
the build toolchain (including Bun 1.3.14), and keep running the previous
binary until the upgrade has been reviewed. Never edit database pins by hand.

When changing a bundled plugin, run
`cargo test --locked --all-features --lib embedded_upgrade_targets`.
Review the planner, setup, skills, credentials and tool permissions for
every predecessor in `from`. Move the previous `current` into `from` and set
`current` to the new compiled digest shown by the test. For new plugins,
start with an empty `from` list. Changes requiring broader grants need a
separate authorization migration before approval. CI verifies the built
digests, the upgrade path from the previous build and PostgreSQL fixtures.

This release no longer accepts earlier builds of the bundled Datadog, GitHub,
Linear and Sentry plugins: every `from` list in `src/registry/upgrades.json`
is empty. If an enabled bundled plugin is still on an earlier build, startup
reports an unapproved embedded upgrade, rolls back and refuses to start.
Upgrade through the previous release first: start a build up to commit
036c21c once, so that it upgrades every bundled plugin to the current build,
then start this release. Compare
`SELECT plugin_id, state, digest FROM plugin_installations` with the
`current` digests in `src/registry/upgrades.json` to check. A disabled
bundled plugin on an earlier build does not stop startup, but it is not
upgraded either, so let the previous release upgrade it too.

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

When the publisher signs its releases, add `"signature": "plugin.hoot.sig"`
with the path of the detached signature file. The section Require signed
plugin archives below explains the keys Hoot checks it against. The
approval itself cannot carry a signature.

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

### Upgrading to image generation

Migration 0089 adds an Image generation permission to channel_settings, off for every channel, an image model to workspace, empty until an admin picks one, a kind column to visual_artifacts, and the image_generations table. That table holds one row per paid image request with the channel, the model, the listed price, the reported cost and the outcome. It never holds the prompt, and rows are deleted after 30 days. The migration changes no existing row, and queued runs are unaffected.

Reapply the database grants above, which now include image_generations, before serving traffic. Nothing changes in Slack until an admin picks an image model and turns the permission on for a channel, as the [Slack guide](slack.md) describes under Generated images. Two optional settings tune the spend caps, and invalid values prevent startup.

| Variable | Default | Allowed |
| --- | ---: | --- |
| `HOOT_IMAGE_MICRO_USD` | 100000 | 1000–1000000 |
| `HOOT_IMAGES_PER_CHANNEL_DAY` | 20 | 1–1000 |

To roll back, stop every replica of the newer build, then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0089_image_generation.sql) with `psql -1` as the migration role before you start the older binary. The script deletes stored generated images and the image request rows. Images already posted in Slack stay, but their buttons stop working.

### Upgrading to the plugin access broker

Migration 0021 adds three tables for plugins that declare their network access and credentials in `access.ts`: single-use OAuth state (`plugin_oauth_state`, stored only as a SHA-256 digest), encrypted OAuth grants (`plugin_grants`) and write receipts (`plugin_write_receipts`). It changes no existing table. Linear and GitHub OAuth callbacks, refresh tokens, GitHub App installations, channel grants and environment fallbacks keep working, and nobody needs to reconnect.

Reapply the database grants above, which now include the three tables, before serving traffic. To roll back, stop every replica of the newer build and run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0021_plugin_broker.sql) with `psql -1` as the migration role. Bundled providers do not use these tables yet, so no access is lost. Receipts with status `started` or `uncertain` describe writes whose outcome is unknown. Review them before you drop the table.

### Plain Markdown memory

Hoot stores one encrypted `MEMORY.md` body per active channel and one private body per verified direct message. There are no entry rows, per-entry metadata, or background learning and consolidation. Conversation summaries still belong to individual threads.

Drain queued work and stop the older replicas before applying migration 0052 with `hoot migrate`. Repeat the runtime grants for `memory_documents` and `memory_dm_receipts`, and keep the same encryption key and key ID on every replica. Start the new replicas together. The new documents start empty intentionally. The new runtime does not import or read legacy entries, and the upgrade does not delete their historical ciphertext; migration 0098 does, as described below. Keep database snapshots and installation keys protected; don't restore an older binary against the upgraded schema without first verifying a compatible backup and rollback procedure on an isolated database. `migrations/rollback/0052_memory_documents.sql` drops both tables and every stored document.

From **Memory**, choose a channel to view the Markdown. A channel you can access appears even when its document is empty. Authorized edits replace the body at its current revision. If a concurrent edit wins, reload and reconcile before saving. Keep requester-only results and secrets out of shared Markdown. DMs are never shown on the shared dashboard. A memory document is context, not permission to use a tool or take an action.

### Removing the old memory tables

Migration 0098 drops the old memory entry storage that 0052 left in place, together with its content. It removes the tables note_scopes, note_files, note_operations, note_revisions, note_deletions and note_maintenance, the memory_vectors table if you applied the optional semantic memory script, the learn_pending column of queue_runs and the workspace_memory column of workspace. No release since 0052 reads or writes them, so Markdown memory, queued work and the runtime grants above are unchanged. The optional semantic memory script is no longer shipped.

The drop cannot be undone from Hoot. If you want a copy of the old entries, back them up before you run `hoot migrate`, for example with `pg_dump --format=custom --table='note_*' --table=memory_vectors --file=hoot-old-memory.dump` as the migration role, or keep a full database backup. The entries are encrypted, so keep the installation key and key ID that wrote them with the copy. Stop any replica older than 0052 before migrating.

To roll back, stop every replica of the newer build, then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0098_drop_unused_memory_schema.sql) with `psql -1` as the migration role before you start the older binary. The script recreates the tables and columns empty. It cannot restore the dropped entries; restore those from your backup if you need them.

### Upgrading app credentials

1. Back up PostgreSQL and separately secure the original HOOT_ENCRYPTION_KEY and HOOT_ENCRYPTION_KEY_ID. Retain the existing environment and key mounts. Keep request bodies out of proxy logs.
2. Migrate and start Hoot. Verify an existing Linear lookup and GitHub repository listing without reconnecting. Keep the registered callback URLs unchanged.
3. Optionally save the same client ID and secret or GitHub App details in **Apps**. Each saved form takes precedence over its environment settings as a unit. Changes take effect without a restart. Hoot never displays saved values. A matching client ID cannot prove that a replacement secret is valid. Verify refresh before retiring the old secret.
4. Disconnect before switching identities or deleting credentials used by a grant. Disconnecting removes the grant separately from the saved app configuration.

For rollback, restore matching environment values and mounts before reverting the binary. Keep the database and current refresh tokens intact. An older binary cannot use dashboard-only client settings. If it rejects the newer migration, use a compatible build or restore the coordinated backup. Restoring stale refresh tokens can require reauthorization.

Migration 0014 preserves your existing channel and reply mode. Reapply the grants above after migrating and add the two [Slack membership events](slack.md).

Remove `MIGRATION_DATABASE_URL` from the runtime environment. Hoot rejects it on `check` and `serve`. Keep `DATABASE_URL` pointed at the same database using `hoot_app`.

## 3. Configure the service

The repository's `.env.example` lists every variable that configures the `hoot` commands. Optional ones are commented out. Inject values into the Hoot process through your service manager. Hoot reads the environment at startup and does not load dotenv files.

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
| `HOOT_PLUGIN_SIGNATURES` | Optional JSON with the public keys trusted to sign plugin archives, per publisher. See the section Require signed plugin archives. An invalid value stops startup. |

Store the encryption key and its ID in a secret manager, separately from database backups. Every restart must use the same key and ID to decrypt saved credentials. Restrict access to the service environment, database and backups.

If a reverse proxy terminates HTTPS, forward requests to the loopback address, preserve the browser's `Origin` and cookies, and pass through the Slack callback query. Disable logging of request bodies, callback queries and credentials. The service needs outbound TLS to Slack, OpenRouter and Sentry.

Every dashboard response carries `Strict-Transport-Security: max-age=31536000`, so a browser that has reached the dashboard keeps using HTTPS for that host for a year. The header names neither `includeSubDomains` nor `preload`, because both affect your other hosts. To use them, set the header at your reverse proxy.

Apps reach only public addresses. Hoot resolves the hostname of an app destination, OAuth endpoint or hosted MCP server for each new connection and refuses it if any address in the answer is private, loopback, link-local or otherwise reserved. It connects directly to the checked address, follows no redirects and ignores `HTTPS_PROXY` for these calls. A server that is reachable only on a private network cannot be used as an app destination.

## 4. Connect the workspace

1. Follow [Set up Slack](slack.md) for the app, scopes, redirect URL and all eight `SLACK_` variables. The bot token, app-level token and sign-in client secret serve different purposes.
2. Run `hoot check`. It checks database migrations, the Slack bot and saved credentials, and prints which [isolation layers](https://github.com/pmdroid/hoot/blob/main/packages/sdk/BUNDLES.md#isolation-layers) plugin workers get on this host. A fresh Socket Mode installation also checks the Socket Mode handshake. A passed check still requires a browser login to verify the redirect and sign-in credentials.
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
| `check.run` | A quick check finished `ok` or was `refused` with a fixed `reason` such as `timeout`, `exception`, `busy` or `result_too_large`, and `elapsed_ms`. `unavailable` (`jail_unavailable`) means this host cannot isolate scripts, so the tool is not offered. The script and its result are never logged. |
| `render.sandbox` | The mockup browser's sandbox test: `ready=true`, or `ready=false` with a fixed `reason` (`browser_missing`, `jail_unavailable`, `sandbox_missing`, `browser_failed`, `browser_timeout`, `unsupported_host`). Mockups fall back to a text flow until a later test passes. `render.failed` names the same reasons for one render, and `render.limit` reports a browser stopped at the memory limit. The page is never logged. |
| `image.generate` | One image request: `made` with `bytes`, the listed price as `estimated` and the reported `cost` in micro-USD, `denied` with a fixed `reason` (`images_off`, `no_image_model`, `busy`, `price_unlisted`, `over_price_cap`, `over_daily_cap`, `too_close_to_time_limit`), `unpriced`, `refused`, `failed` or `unknown` with a fixed `cause`, or `over_price_cap` when OpenRouter reported a higher cost than the cap for a picture that was already made. The prompt and the picture are never logged. |
| `agent.wait` | A pause inside a run finished `ok` with `elapsed_ms`, or was `refused` (`too_close_to_time_limit`, `wait_limit_reached`, `waiting_budget_spent`, `too_many_runs_waiting`, `invalid_seconds`). |
| `slack.reply` | `sent`, `retry` (`rate_limited`), `rejected` (`slack_error` with Slack's `code`, `reply_too_long`, `stale_installation`) or `uncertain`. A truncated reply has `reason="truncated"`. |
| `slack.receipt` | The reply was `confirmed` by the API `response` or the Slack `echo`. |
| `queue.retry` | `scheduled` with `delay_ms`, or `waiting` for a Slack receipt. Hoot never posts the same reply twice. |
| `queue.lease`, `run.interrupted` | A worker stopped after a lost claim or changed scope (`lease_or_scope_lost`), a deadline (`lease_deadline`), or a database failure (`renew_database`, `renew_timeout`). |
| `run.finish` | Terminal state: `sent`, `silent`, `cancelled`, `failed`, `exhausted`, `unconfirmed` or `expired` (after 24 hours). |
| `plugin.isolation` | Logged once by `hoot serve`: the kernel layers around plugin workers on this host. `full`, or `reduced` with the `count` of optional layers in use and the missing ones in `reason` (`landlock`, `user_namespace`, `network_namespace`, `ipc_namespace`, `uts_namespace`, `exec_lock`, joined by commas). `unavailable` (`jail_unavailable`) means no worker can be isolated, so plugin code does not run. See [isolation layers](https://github.com/pmdroid/hoot/blob/main/packages/sdk/BUNDLES.md#isolation-layers). |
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
| `mockups_off` | The channel has no Mockups permission, so the reply carries the text diagram. A Hoot admin can turn mockups on for the channel in the dashboard. |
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

Inside a run, the agent, the bundled plugins and the provider clients log the steps below. They share the `run{run_id=…}` span, so the same `journalctl --grep 'run_id=…'` shows them. They use these extra fields: `provider`, `plugin`, `tool`, `tools`, `model`, `turn`, `phase`, `output_cap`, `previous_output_cap`, `tools_offered`, `tool_calls`, `rounds`, `finish`, `empty`, `partial`, `replayable`, `decision`, `limit`, `used`, `max`, `requests`, `requests_left`, `calls_left`, `invalid_calls`, `corrections`, `skill`, `gates`, `unavailable`, `hint` and the token `input`, `output` and `cost`. Tool names are registered names, never text from the model. A failure adds a fixed `hint` with the next step.

| Event | What it shows |
| --- | --- |
| `agent.scope` | Capabilities of the channel's approved grants, such as `datadog:datadog,linear:linear,linear:writer`. A missing capability explains a missing tool. |
| `agent.tools` | Tools offered to the model, or `outcome="none"` with `text_only_route`, `explicit_lookup` or `evidence_preloaded`. |
| `agent.outside` | Content the requester did not type entered the run, once per run, with the first `reason`: `memory`, `thread`, `tool`, `evidence`, `choice` or `resumed`. Later writes in the run ask first. `channel.approvals` with `outcome="asked"` and `reason="outside_content"` marks a write the channel would otherwise have run without a preview. |
| `model.call` | Each model attempt: `turn`, `attempt`, `phase`, actual token `output_cap`, `tool_calls`, `finish`, and the budgets left after it: `requests_left` model requests and `calls_left` tool calls. A rejected attempt adds a reason. A local limit is `tool_budget` (too many tool calls), `call_budget` (too many model requests), `token_budget` or `cost_budget`. A reply that stopped early is `truncated_reply` (`finish="length"`), `filtered_reply` or `incomplete_reply`, never a call limit. A refused call is `invalid_arguments`, `unknown_tool`, `repeated_call` or `malformed_call`. `invalid_arguments` adds a fixed `cause`: `malformed_json`, `not_object`, `schema`, or for HTML mockups `unsupported_tag`, `oversize`, `unbalanced`, `unsupported_attribute`, `unsafe_style`, `unsafe_stylesheet`, `oversize_stylesheet`, `screen`, `alt_text`, `too_deep`, `empty` or `no_markup`. Errors use `model_error` or `model_temporary`. |
| `agent.budget` | A local limit was reached: `limit` (`tool_calls`, `model_requests`, `input_tokens`, `output_tokens` or `cost` in hundredths of a cent), `used`, `max`, the `requests` and `tool_calls` so far, and `outcome="synthesizing"` or `outcome="stopped"`. |
| `model.synthesis` | Hoot stops tool use. The event records the reason, completed batches and remaining requests and calls. |
| `tool.rejected`, `tool.correction` | A call Rig refused (`unknown_tool`, `disallowed_tool`, `invalid_arguments`) with the run's `invalid_calls`, and `outcome="corrected"` when the next model reply was accepted, with the run's `corrections`. |
| `model.usage` | Token counts and cost of an accepted model reply. |
| `model.output_retry` | A length retry was skipped: `phase` (`planning_retry` or `answer_retry`), `previous_output_cap`, and a fixed guard `reason`. Neither the clipped response nor its arguments are logged. |
| `model.output` | The output allowance before a model request: `output`, the binding `limit` and the serialized estimate in `bytes`. The estimate is not a provider token count. |
| `tool.call` | Each executed tool with `elapsed_ms` and one outcome: `ok`, `empty` with `count=0`, `partial`, `drafted`, `unavailable` or `error`. |
| `tool.denied` | The check that refused a call: `credential`, `audience`, `scope_changed`, `gate_revoked` or `invalid_arguments`. A channel policy denial is `policy.deny` with `reason="tool_scope"`. |
| `provider.request` | One line per provider operation after retries, with `count`, `empty` and `partial` on success. Failures give `status` and a reason such as `timeout`, `connect`, `rate_limited`, `upstream_unavailable`, `unauthorized`, `http_rejected`, `graphql_errors`, `graphql_partial`, `write_rejected` or `too_large`. `replayable=false` marks writes and token exchanges, which are never retried. A successful write with `replayable=false` is a confirmed write. |
| `provider.retry` | `decision="retry"` with `delay_ms`, or `decision="give_up"` with `limit="attempts"` or `limit="retry_after"`. |
| `plugin.run` | A failed bundled plugin step with `plugin` and `plugin_exception`, `plugin_timeout`, `plugin_output` or `plugin_contract`. |
| `agent.run` | The final outcome with `tools_offered`, `tool_calls`, `rounds`, `requests`, `invalid_calls` and `corrections`. Reasons include `answered_with_tools`, `model_chose_no_tools`, `no_tools_offered`, `access_revoked`, `provider_failed`, `missing_connection`, `model_temporary` and `model_error`. For rejected replies, `cause` identifies the validation check. See `run.investigate` for the reason delivered to Slack. |
| `plugins.signature` | An archive install or update by `plugin`: `verified`, `unsigned` (a warning) with the `operation` and new `revision`, or `rejected` with `untrusted_signature`, `signature_required` or `signed_before`. |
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

## Connect a hosted MCP server

Use **Connections → Add connection → MCP server** for standard hosted MCP.
Do not use an archive for an MCP-only server. After saving, choose **Discover
tools** and review the catalog; a review alone grants nothing. Then enable the
reviewed connection in the channel's **Tools & access → Hosted MCP reads**. If
outbound traffic is restricted, allow the server's origin in the workspace
network settings, because saving or enabling a connection does not change them.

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
authenticates the author. For a local install you can also select the
publisher's `plugin.hoot.sig` file. An npm package carries it beside the
archive. The review states **Signature verified** with the fingerprint of
the trusted key, or names the archive as unsigned. A verified signature
shows who published the bytes, not that they are safe. Check the
destinations, credentials, tools and skills before accepting the
capabilities. Pending reviews last one hour.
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


## Require signed plugin archives

A publisher can sign each `plugin.hoot` with an Ed25519 key and ship the
detached signature as `plugin.hoot.sig`. Hoot checks that signature on
every archive install and update: the `hoot plugins` command, a local
upload in Apps, an npm package and the update scheduler. Plugins bundled
with Hoot are not archives and are not affected.

Set `HOOT_PLUGIN_SIGNATURES` to tell Hoot which public keys to trust for
which publisher. Obtain each key from the publisher over a channel you
already trust, never from the package being installed.

```json
{
  "require": false,
  "publishers": {
    "npm:@acme/hoot-queue": ["MCowBQYDK2VwAyEA..."],
    "Local archive": ["MCowBQYDK2VwAyEA...", "MCowBQYDK2VwAyEA..."]
  }
}
```

- A publisher name is the source shown in the Apps review: `npm:` followed
  by the package name, `Local archive` for every file uploaded in Apps, or
  the `publisher` value sent to `hoot plugins`. Names match exactly.
- A key is the base64 encoding of the public key in DER form. From a
  public key file run `openssl pkey -pubin -in public.pem -outform DER | base64 -w0`,
  or `base64 -w0 public.der` when the publisher supplies the DER file.
  Up to 16 keys per publisher, so an old and a new key can overlap.
- Hoot shows a key as its fingerprint, the SHA-256 of the DER file
  (`sha256sum public.der`). Compare it with the publisher's fingerprint.
- `require` set to true refuses every unsigned archive, from any publisher.

Hoot applies these rules. A refusal installs nothing and changes nothing.

| Archive | Result |
| --- | --- |
| Signed, and a key trusted for its publisher verifies it | Accepted. The review and the installed plugin details show the key fingerprint. |
| Signed, and no trusted key verifies it | Refused. This includes a signature for different bytes, a damaged signature file and a publisher with no configured key. |
| Unsigned, and the publisher has keys or `require` is true | Refused. |
| Unsigned, and an earlier release of the same plugin was installed with a verified signature | Refused, even after the keys are removed from the setting. |
| Unsigned, with none of the above | Accepted as before and marked unsigned in the review, the result and a warning in the log. |

A signed plugin therefore cannot be replaced by an unsigned archive. To
move such a plugin to a build without a publisher signature, for example
your own patched archive, sign that archive with a key you control and
trust that key for the publisher name you install it under. A plugin whose
release assets are fetched from a repository in **Discover plugins** counts
as unsigned, because Hoot does not read a signature from release assets
yet. Install a signed release of such a plugin as a local archive with
both files.

Keys uploaded under `Local archive` are trusted for every local upload.
List only keys whose owners you would let publish any locally installed
plugin, or install with `hoot plugins` under a publisher name of its own.
For an archive with a configurable destination, Hoot verifies the uploaded
file and then applies the destination chosen in the review.

Give every replica and every host that runs `hoot plugins` the same value
and restart after changing it. A change applies to later installs and
updates. Installed releases keep running, and **rollback** or **enable**
reactivates a release that was already accepted without a new check. To
stop trusting a key, remove it, then disable or uninstall any release it
verified that you no longer trust. The fingerprint of each verified
release is in `plugin_versions.approval -> 'signature' ->> 'key'`.

Each decision is logged as `plugins.signature` with the `plugin`:
`verified` or `unsigned` (a warning) with the `operation` and the new
`revision`, or `rejected` with the reason `untrusted_signature`,
`signature_required` or `signed_before`.

```sh
journalctl -u hoot --since today -o cat --grep 'event="plugins.signature"'
```

Signature records are stored with the approved release and need no
migration. A Hoot binary from before this feature cannot load a registry
in which an enabled archive release has a verified signature. Before
running an older binary, disable or uninstall those plugins, or keep
`HOOT_PLUGIN_SIGNATURES` unset until every replica is upgraded.


## Discover and update plugins

**Discover plugins** searches bundled plugins, staged community packages
and the installation history retained on this workspace. Stage a public
GitHub release with the exact owner/repository and tag (1.2.3 or v1.2.3),
or leave the tag blank for the latest stable release. Publish one prebuilt
plugin.hoot asset with a GitHub SHA-256 digest. Source archives, drafts,
prereleases and mismatched versions are rejected. Compare the release
and asset IDs and digest with a trusted source. A release staged this way
is treated as unsigned, as the section Require signed plugin archives
explains.

By default HOOT_ROLE=all includes update polling. HOOT_ROLE=scheduler
runs only the plugin update scheduler with the usual Hoot configuration.
Other role values skip plugin polling. Each scheduler checks one source
at a time, waiting 30 seconds between attempts. PostgreSQL holds claims
for two minutes and caches successful checks for six hours. Failures
back off from 15 minutes to 16 hours. A failed check preserves the last
verified candidate and the running installation. A candidate that the
signature rules would refuse counts as a failed check and is never offered.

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

For a month of storage with a short prompt, use `HOOT_THREAD_RETENTION_DAYS=30` and `HOOT_THREAD_TURNS=6`. The current question, live Slack discussion and tool results have separate limits. Rig keeps complete recent pairs within 4,096 estimated tokens and 16 KiB of serialized history. Smart triage uses at most three recent pairs and skips the checkpoint. Hoot counts JSON escaping, channel memory and tool schemas and reserves answer capacity. Set `HOOT_SLACK_MESSAGE_BYTES=40000` on all replicas for longer questions. This does not increase model limits or spend allowances. If the question cannot fit, shorten it or split it across messages. Smart stays silent when it cannot classify an ambient message. Request byte limits, model context and run token budgets still apply, including to Smart decisions. Moving out of the window leaves a turn in storage and does not write to the channel document. Authorized thread reads can request older retained turns.

Hoot saves each confirmed question and answer, including clarifying questions and offers, independently of memory edits and handoff eligibility. If the latest exchange is missing after an upgrade, Hoot can use the requester's still-live delivery receipt for the same thread and access scope. This fallback ends when the queue record expires. It does not import messages from Slack or restore forgotten history.

After final delivery Hoot can make an additional paid, tool-free OpenRouter call to summarize older confirmed turns. A replica processes one root at a time, in batches of at most 64 turns. Each attempt has a 12-second timeout, at most 1,024 output tokens and a ceiling of 720,000 micro-USD under the existing routing price limits. Use a provider key spend limit to cap total spend across threads. An interrupted or rejected attempt will not be charged again for the same prefix. A longer prefix can be tried after another delivery. Look for `thread.summary` warnings if checkpoints stop advancing.

The encrypted checkpoint belongs to a single thread and audience. It carries the goal, decisions and corrections, outstanding and completed work, explicit owners and references with attribution. Treat these as leads. Hoot checks access again before model use and delivery. A missing Slack page or unavailable checkpoint leaves gaps, which Hoot flags alongside recent evidence. This summary cannot authorize actions, authorize a memory edit or serve as handoff evidence.

On restart a shorter finite policy caps existing deadlines from the original question time, including turns previously kept indefinitely. A longer policy or zero applies to new confirmations and cannot extend an existing deadline. Pre-upgrade turns retain their original deadlines. Expired evidence becomes unreadable immediately and cleanup normally runs every minute. A checkpoint expires at the earliest evidence boundary and is discarded on purge. Loss of channel access, changed grants, a paused channel or a replaced installation can remove history sooner, even under indefinite retention. Muting and the follow-up window still control participation.

Raw jobs, watches and delivery payloads remain on the 24-hour queue clock. Approval buttons still expire after ten minutes. Confirmed exchanges that use only the channel’s MEMORY.md are available to eligible participants in the same thread while channel access and the document revision still match. Editing the document invalidates those exchanges for future recall. Revision-bound exchanges stay out of background summaries and project citations. Existing requester-only history keeps its original audience. Hoot excludes private recall, proposal and button flows, watch notifications and unconfirmed sends from shared history. The queue and Slack can hold their own copies. Forgetting stored history does not delete Slack messages, independent memory documents or backups. The database retains routing, grant, timestamp and sequence metadata alongside authenticated ciphertext. Protect snapshots and WAL archives, keep the installation key and key ID separately, and apply your deletion policy to restored backups before serving traffic. Monitor disk usage when opting into indefinite storage.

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

## Channel approvals

Stop older workers and apply migration 0039 before starting the new binary. Reapply the runtime grants in **Prepare PostgreSQL** as the migration owner.

Drain pending actions before rolling back migration 0039.

Migration 0092 adds the list of tools a channel still runs without a preview after outside content has entered a run (see **Channel write approvals** in the [Slack guide](slack.md)). It starts empty, so channels that allow writes without a preview ask again for runs that have read anything until an admin fills it in. Stop older workers before applying it; the existing grants cover the new column. To roll back, stop every replica of the newer build and run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0092_channel_action_outside.sql) with `psql -1` as the migration role. The exceptions are lost and the older binary goes back to its previous policy.

### MCP discovery and thread routes (0040)

Apply migration 0040 and reapply the runtime grants in **Prepare PostgreSQL** before starting the updated workers.

Hoot keeps encrypted discovery metadata for up to 45 minutes. The cache is shared by workers for the same workspace, channel, grants, connection and installed revision. A gateway sign-in invalidates older discovery for that plugin. The host stores tool names, short descriptions, input field names, types, required flags, standard boolean annotations and supported schema constraints such as size and numeric limits. Rig registers up to 32 compatible remote operations on the next turn and restores direct tools on subsequent messages. Older records without schemas remain routing hints until the gateway lists the tools again. It excludes result content, input values, examples, defaults and selection IDs.

The separate encrypted route for a completed call contains only the dispatcher and remote tool names. Hoot loads up to six recent routes from that thread. Private receipts stay scoped to the requester. Expired or forgotten runs cannot supply context. Cached data helps the model select a route. A new run still needs fresh evidence for read-only passthrough and may need a new selection ID.

Drain updated workers before applying `migrations/rollback/0040_mcp_discovery.sql`. Rolling back removes cached metadata and route history.

For diagnostics, `plugin.discovery` reports failures to read or save metadata. `plugin.output` with `reason="max_length_reached"` indicates a possible clipped projection.

### Scheduled thread replies (0041)

Apply migration 0041 and reapply the runtime grants in **Prepare PostgreSQL**. Upgrade all workers together before creating schedules so every worker enforces read-only turns.

Workers poll PostgreSQL alongside the normal queue. No cron process or new Slack scope is required. The pending prompt is encrypted with the workspace key. Proposals and active runs follow the regular queue retention rules. A due prompt becomes a normal queued turn in the same transaction that consumes the schedule. If Hoot is offline, a wake can catch up for up to 24 hours. Check `schedule.wake` for the queued count. Zero means the scheduled turn was no longer eligible.

Drain pending schedules and scheduled deliveries before running `migrations/rollback/0041_thread_wakes.sql` in a transaction.

### Slack native status and live plans (0048)

Apply migration 0048 and reapply the runtime grants in **Prepare PostgreSQL** before starting workers that publish native Slack agent-session status or editable plan checklists.

`queue_plans` stores one encrypted latest progress snapshot per logical request plus metadata, revisions, the Slack plan message timestamp and bounded retry fields. The snapshot content is authenticated encryption; task labels are not stored in plaintext. `slack_thread_status` stores only the latest lifecycle state per thread so replicas serialize transitions. Plans follow the originating queue run's expiry and are removed by normal queue cleanup. The plan messages use `chat:write`. If Slack denies the native status scope, the working reaction uses `reactions:write`; see [the Slack setup guide](slack.md). Optional native Stop requires subscribing to the `agent_session_stopped` event; without that subscription Slack shows a noninteractive indicator and Hoot retains ordinary text Stop. Drain pending plan deliveries before running `migrations/rollback/0048_slack_plans.sql`; rolling back discards encrypted checklist rows and status serialization rows without changing final answer receipts.

### Channel behavior, guidance and locks (0047)

Apply additive migration 0047 with `hoot migrate` before starting the updated binary. It adds the behavior revision, sleeping Smart idle clock, per-field member-edit locks, encrypted channel instructions and workspace guidance, plus the content-free `channel_behavior_audit` table. Existing channel rows keep admin-only member-edit locks during the upgrade; newly activated channels start unlocked with that policy shown during setup. Reapply the runtime grants in **Prepare PostgreSQL** as the schema owner.

Instructions and workspace guidance use the existing workspace encryption key and key ID with authenticated encryption. Raw tables, audit rows, queue proposals and logs contain ciphertext or changed field names, never instruction text. Keep backups and the key protected together. Changing the key without re-encrypting makes guidance unreadable.

**Rolling upgrade and rollback.** Apply 0047 first, then start all replicas on the new release. Older replicas may ignore the new rows and keep using legacy reply modes; drain queued turns and pending approvals before switching traffic if all replicas must agree on new modes. To roll back, stop newer replicas, back up PostgreSQL, and run [the 0047 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0047_channel_behavior.sql) with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before starting the older binary. The rollback maps sleeping Smart and every-conversation channels back to legacy Smart settings and removes encrypted guidance. Restore from backup if you need to retain the new tables. Restricted service grants for tables introduced after 0016 remain additive; no provider-specific migration is required for installed plugins or hosted MCP apps.

### Optional outbound destination restrictions (0049)

Migration 0049 adds workspace and channel network rule tables plus content-free policy audit rows. An empty workspace rule set leaves approved plugin behavior unchanged. Migration 0053 adds an explicit **Block all app requests** mode per channel. It does not reinterpret existing rows: empty channel rules inherit workspace policy; nonempty rules allow only selected destinations within that policy. Destinations are exact HTTPS origins declared by plugin operations. Documentation links are not network grants.

Apply 0049 with `hoot migrate` and reapply the runtime grants in **Prepare PostgreSQL**.

Apply migration 0053 with all older replicas stopped; it needs no new runtime table grants. Do not roll back to an older binary while any channel uses Block all: the old binary would inherit workspace rules instead of enforcing the block. Replace those controls with an equivalent restriction before rolling back. `migrations/rollback/0053_channel_network_modes.sql` refuses to run while a channel uses Block all.

The broker checks the actual outbound origin before every send and allowed text redirect hop, including retries and hosted MCP, against live rules. OAuth sign-in and installation traffic stay separate and continue to use their existing reviewed destinations. Admin previews show affected plugins and channels; committing requires the current policy revision, so a stale preview cannot overwrite a newer change. Audit rows contain only fixed outcomes/reasons, actor, revision and safe references, never URLs or payloads.

To roll back, stop newer replicas and run [the 0049 rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0049_channel_network_policy.sql) with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before starting the older binary. Removing restrictions returns to the approved plugin ceiling; it never expands beyond reviewed grants and origins.

Migration 0054 adds short-lived Paws login attempts and encrypted personal grants. Reapply the runtime grants in **Prepare PostgreSQL** after migrating. Stop newer Hoot replicas before running `migrations/rollback/0054_paws_member_links.sql`; rolling it back removes Hoot's local personal links. Revoke any remaining grants in Paws if retiring the integration. Migration 0099 drops these tables again; see **Upgrading to notification-only Paws (0099)** below.

Migration 0056 adds optional Paws notification receipts and local originating request bindings. Reapply the runtime grants in **Prepare PostgreSQL** after migrating. Configure the webhook by following `extensions/paws/README.md`. To roll back, disable the sender subscription and stop newer Hoot replicas before running `migrations/rollback/0056_paws_webhooks.sql`. Pending notices are discarded by rollback; no issues or personal links are deleted. Migration 0099 drops `paws_notification_origins` with the direct Paws path; `paws_notification_events` stays for paired notifications.

Migration 0058 creates the local return path for verified Linear-first handoffs. Migration 0077 adds the binding and personal-grant pins used by the production origin writer. Reapply the runtime grants in **Prepare PostgreSQL** after migrating; recording a verified origin needs INSERT and the idempotent conflict update on `issue_id`. A signed event without a matching local origin does not contact Slack. A matched event can send a private status and a link back to the original Slack thread, but never issue or PR contents. Reordered events that say a question has already been answered suppress a later notification for that same question. Stop newer Hoot replicas before running `migrations/rollback/0058_linear_paws_notification_origins.sql`. The rollback discards local Linear-origin bindings and answer receipts, not Linear issues or Slack posts.

Migration 0060 adds optional host-owned Paws webhook setup. Reapply the runtime grants in **Prepare PostgreSQL** after migrating. From Connections → Paws → Paws notifications, an admin pastes a short-lived code issued under Paws Workspace → Webhooks. The host sends it only to the exact HTTPS origin already approved for the installed Paws app. No Paws runtime credential is used. The generated signing key is encrypted before Paws challenges the callback. Signed runtime events are retried by Paws while the binding is pending. Hoot no longer reads environment settings for this receiver; see **Removing environment-configured Paws webhooks** below. Manage rotation and disconnection in Paws; Hoot does not yet manage those actions. See [the staging walkthrough](https://github.com/pmdroid/hoot/blob/main/docs/hoot-paws-notification-staging.md). Stop newer replicas and disable the sender in Paws before rolling back 0060; the rollback removes the local signing key, not the remote Paws subscription.

Migration 0061 extends the existing paused-run receipt with requester-private choices.
It needs no new runtime table grants. Interactive choices use the same Slack DM scopes as private approvals (`im:write` and `chat:write`). Hoot posts one durable DM, binds its receipt to the original run, and resumes only from the requester’s selection. If private DM delivery cannot be attempted, Hoot can show the choice labels in a requester-only notice. An uncertain send is never repeated.
Stop newer replicas before `migrations/rollback/0061_structured_plugin_choices.sql`; the
rollback cancels pending choices and preserves ordinary URL sign-in continuations.


### Upgrading to notification-only Paws (0099)

Paws archive 1.8.0 only configures signed notifications, and work reaches Paws through the Linear app. This release removes the older direct Paws path: creating Paws issues with a member-linked Paws account from archive 1.7.0 and older, the Paws account link pages, and the notifications for issues created that way. Migration 0099 drops `paws_link_attempts`, `paws_member_grants`, `paws_notification_origins` and the `paws_ticket` column of `dashboard_login`. The stored personal Paws grants are deleted for good. Revoke Hoot's grants in Paws if you no longer need them.

Before upgrading Hoot, upgrade the Paws app to the 1.8.0 archive as `extensions/paws/README.md` describes, and connect notifications with a new setup code. The new release refuses to install an older Paws archive, and it does not start while one is enabled. If startup reports that Paws archives before 1.8.0 are no longer supported, disable the app with **hoot plugins** (`{"action":"disable","plugin":"paws","actor":"operator","expected":<revision>}`), start Hoot, then install the 1.8.0 archive as an update in **Apps** and enable it.

Stop older replicas before running `hoot migrate`; they still write the dropped column at sign-in. Reapply the runtime grants in **Prepare PostgreSQL**, which no longer name the dropped tables. To roll back, stop newer replicas and run `migrations/rollback/0099_drop_direct_paws_links.sql` with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before starting the older binary, then reapply that binary's runtime grants. The rollback recreates the tables empty; members link their Paws accounts again on the older build.

### Removing environment-configured Paws webhooks

This release removes the Paws notification receiver that Hoot configured from `HOOT_PAWS_WEBHOOK_SUBSCRIPTION`, `HOOT_PAWS_WEBHOOK_WORKSPACE`, `HOOT_PAWS_WEBHOOK_PROJECT`, `HOOT_PAWS_WEBHOOK_ORIGIN` and `HOOT_PAWS_WEBHOOK_KEY_FILE`, and the unpaired callback `/api/integrations/paws/v1/webhooks` that it served. Paws notifications now come only through a webhook paired in **Connections → Paws → Paws notifications**. No migration is needed.

If your deployment sets those variables, pair the webhook in the dashboard before upgrading, or notices that Paws sends to the old callback are lost. On the current release, remove the variables and restart Hoot, because the dashboard refuses to pair while they are set. Then paste a new setup code from Paws Workspace → Webhooks, disable the old subscription in Paws, and delete the signing key file. The upgraded release ignores the variables and logs a `startup.paws_webhook` warning that names any that are still set. To roll back, an older binary reads the variables again; leave them unset there to keep the paired receiver.

### Native MCP follow-up tool suggestions

Migration 0082 keeps up to three hashes of tools used per authorized native read
run. A follow-up keeps up to four slots inside the existing discovery limit for
prior tools: native reads from the same requester and exact reviewed connection,
and installed MCP routes that the host recorded in the same thread. Hoot only
uses a confirmed, retained turn; forgetting it, revoking its grant, changing the
scope, or rotating the connection removes the suggestion. The tool still has to
pass the current run's full read checks. The hint cannot execute the tool by itself.

The runtime grant block above includes the two optional function privileges for
this hint. Omit or revoke those two privileges on the runtime role to keep
ordinary BM25 discovery only. Do not grant additional direct table access for this
feature. Rollback 0082 discards only ranking hints, not approved connections,
answers or delivery receipts.
