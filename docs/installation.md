# Install Hoot

Hoot runs as one process for one Slack workspace. You need PostgreSQL, a browser-accessible HTTPS origin, and permission to install an internal Slack app. Choose a public internal channel whose readers may see the same provider summaries. You can connect OpenRouter and your first data source after the first login.

## Quick start with `hoot init`

For a fresh installation, `hoot init` needs an empty PostgreSQL database, a database role that owns it, and an HTTPS origin your browser can reach. Set up your reverse proxy or tunnel to `127.0.0.1:3000` first, or give Hoot the PEM certificate and key for HTTPS on port 443. The setup listener is temporary and serves only `/auth/slack/install/callback`. Do not log that route's query string at the proxy or expose an alternate untrusted HTTP route.

```sh
hoot init
set -a; . ./hoot.env; set +a
hoot check
hoot serve
```

1. At [Slack Your Apps](https://api.slack.com/apps), generate a temporary **App Configuration access token** for the intended workspace. Copy the access token (not the refresh token).
2. Give it to the hidden prompt in `hoot init`. Hoot validates and creates an internal Slack app with the correct native agent settings and Socket Mode. Hoot receives the app's client credentials and app-level token directly from Slack.
3. Open the printed Slack authorization link, verify the workspace, then approve the installation. If Slack requires an admin's approval, that user must grant it. Hoot receives a one-time code on the temporary callback, exchanges it for the bot token, and checks app, bot, workspace and granted scopes before using it. No app configuration token or refresh token is saved.
4. The wizard initializes the fresh database and atomically publishes a private `hoot.env` (mode 0600) with just the runtime credentials and installation key. Back up `HOOT_ENCRYPTION_KEY` and its key ID separately from database backups. Then start Hoot as shown above and sign in to claim the workspace.

For stricter workspace selection, supply `--team T123...` with the exact Slack workspace ID. If omitted, the non-distributed app is created in the configuration token's workspace and you confirm the workspace on Slack's authorization screen. When installed, Hoot checks the returned bot token belongs to the created app and that installation's exact workspace.

If you cannot generate a configuration token, answer **no** to automatic app creation. The wizard prints a link with the same manifest prefilled in Slack. Create/install the app there and supply its bot token, app-level token, client ID and client secret using the hidden local prompts. The resulting runtime is identical.

**Existing installations:** `hoot init` refuses existing configuration files, configured encryption keys, or nonempty databases; it is not an upgrade command. Keep the existing environment and encryption key and follow the Upgrading Hoot section below. There is no force option.

If Slack creation or authorization is interrupted, the wizard leaves `hoot.env.slack-setup` (no secrets, only the app ID if Slack returned one) to prevent duplicate app creation. Inspect the existing app in Your Apps, then use the manual credentials path with that exact app ID; do not retry automatic app creation blindly. If Slack confirms no app was created, the operator can remove the marker before retrying. If `hoot.env.pending` exists, it contains the one private, already generated key and runtime configuration. Preserve it: inspect migration completion using the documented migration/check commands before moving that file into place without overwriting any existing configuration. Never rerun init, drop the database, or generate a new key to recover a partially initialized installation.

Use `hoot init --manifest https://hoot.example.com` for a JSON manifest without contacting Slack or the database. Agents can follow the repository's AGENTS.md runbook for a protected answers file and stdin-based credentials. No separate Slack client app or permanent provisioning service is required.

One database role is simpler but gives the running service the right to change the schema. For a hardened installation, use the separate roles and grants in section 2 instead.

## 1. Get the executable

Use the release executable for your platform, or build from the repository with stable Rust, a C toolchain, Make, Bun 1.3.14, Node.js 22.12 or later and npm. Use that exact Bun version, because the reviewed plugin bundle digests depend on it. Install system CA certificates for outbound HTTPS.

```sh
make bootstrap
DATABASE_URL=postgresql://localhost/hoot_test make check
cargo build --release --locked
./target/release/hoot --version
```

`make check` runs tests that create and drop their own databases, so it needs `DATABASE_URL` set to a disposable PostgreSQL server. Never use the server that holds Hoot's data.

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

Inject `MIGRATION_DATABASE_URL` for the migration command alone. Hoot refuses to run `check` or `serve` while it is set. For example, the URL without a password would be `postgresql://hoot_migrator@localhost/hoot`. Configure verified TLS for network connections. Run `hoot migrate`. A second run should report that migrations are current.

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
    memory_changes, mcp_context, mcp_skill_snapshots TO hoot_app;

GRANT SELECT, INSERT ON plugin_provenance, plugin_notices, plugin_versions,
    plugin_history, plugin_pins TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON plugin_checks, plugin_installations TO hoot_app;
GRANT SELECT, INSERT, DELETE ON plugin_reviews TO hoot_app;
GRANT UPDATE (id, payload, digest, evidence) ON plugin_reviews TO hoot_app;

GRANT INSERT ON audit_log, channel_behavior_audit TO hoot_app;
GRANT SELECT, INSERT ON network_policy_audit TO hoot_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO hoot_app;
-- Audit retention. The role cannot read or delete audit rows itself.
GRANT EXECUTE ON FUNCTION hoot_expire_audit_log(integer, integer) TO hoot_app;

GRANT SELECT, INSERT, UPDATE, DELETE ON paws_notification_events,
    paws_webhook_bindings TO hoot_app;
GRANT SELECT, INSERT, DELETE ON linear_paws_notification_origins TO hoot_app;
GRANT UPDATE (issue_id) ON linear_paws_notification_origins TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON personal_plugin_grants TO hoot_app;
GRANT SELECT, INSERT, DELETE ON personal_plugin_oauth_pending TO hoot_app;
GRANT SELECT, INSERT ON personal_plugin_write_claims TO hoot_app;

GRANT SELECT, INSERT, DELETE ON mcp_tool_catalog_approvals,
    native_mcp_channel_reads TO hoot_app;
GRANT SELECT, INSERT, UPDATE, DELETE ON native_mcp_connections, native_mcp_catalog_approvals,
    native_mcp_oauth_pending, native_mcp_oauth_grants TO hoot_app;
GRANT SELECT, INSERT ON native_mcp_oauth_apps, native_mcp_dcr_attempts TO hoot_app;
GRANT SELECT, INSERT, UPDATE ON native_mcp_discovery_status TO hoot_app;
GRANT SELECT ON channel_workspace, native_mcp_catalog_current_connections,
    native_mcp_catalog_current_approvals TO hoot_app;
-- Recording a Linear origin takes a row lock through this join view.
GRANT UPDATE (scope_revision) ON channel_workspace TO hoot_app;
GRANT EXECUTE ON FUNCTION mcp_skill_snapshots_current(), mcp_tool_catalog_approvals_current(),
    hoot_native_mcp_live_read(uuid, uuid, text, uuid, boolean),
    hoot_native_mcp_live_write(uuid, uuid, uuid, boolean),
    hoot_native_mcp_record_read(uuid, uuid, uuid),
    hoot_native_mcp_delivery_read(uuid, uuid),
    hoot_configured_mcp_origins(text, bigint) TO hoot_app;
-- Optional: keep one previously used, still-authorized tool in discovery.
GRANT EXECUTE ON FUNCTION hoot_native_mcp_record_tool(uuid, uuid, uuid, text),
    hoot_native_mcp_recent_tools(uuid, uuid, uuid) TO hoot_app;
```

Keep the runtime role separate from the schema owner. Do not give `hoot_app` direct access to `native_mcp_run_reads` or `native_mcp_delivery_reads`: host functions enforce the current run and lease before reading or recording those receipts.

### Upgrading Hoot

Read the release notes, or the commit history for a source build, for every
release you skip. Then:

1. Back up PostgreSQL. Keep `HOOT_ENCRYPTION_KEY` and `HOOT_ENCRYPTION_KEY_ID`
   unchanged and stored separately from the backup.
2. Drain queued work and pending approvals, then stop every older replica.
   All replicas must run the same release, because they need identical
   bundled plugins and enforce the same checks.
3. Run `hoot migrate` with the migration role, then reapply the complete
   runtime grant block above.
4. Start one replica first. It records bundled plugin upgrades and pins
   queued work. Then start the other replicas on the same release.

To roll back, follow **Rolling back a migration** below.
Before rolling back past migration 0053, replace every channel's **Block all
app requests** mode with an equivalent restriction, because an older binary
inherits the workspace rules instead.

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

### Upgrading to previews after outside content

Migration 0092 adds the list of tools a channel still runs without a preview after outside content has entered a run (see **Channel write approvals** in the [Slack guide](slack.md)). It starts empty, so channels that allow writes without a preview ask again for runs that have read anything until an admin fills it in. Stop older workers before applying it; the existing grants cover the new column. To roll back, stop every replica of the newer build and run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0092_channel_action_outside.sql) with `psql -1` as the migration role. The exceptions are lost and the older binary goes back to its previous policy.

Migration 0101 replaces the write approval lists with one **Writes** setting per channel and removes the approval of MCP tool lists. **Apply the runtime grant block again after it**: Hoot now updates saved tool lists itself. What changes for an existing installation:

- Channels start on **Ask first**, also those that ran some or all writes without a preview. Set **Allow** where you want that. A channel whose hosted MCP servers and plugins could only read starts on **Off**.
- Tools that were left out of an approved list stay **Off**. Tools marked as reads by hand stay reads.
- The exceptions from Migration 0092 and the per-server write switches from Migration 0097 stay in the database but are no longer used.

Stop older workers before applying it. To roll back, stop every replica of the newer build and run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0101_simple_permissions.sql) with `psql -1` as the migration role. The old exceptions and switches apply again, and the new settings are lost.

Migration 0102 adds one encrypted column to `queue_runs`. It holds what Hoot read from connected apps until Slack confirms the answer. It needs no new runtime grants. Stop older workers before applying it. To roll back, stop every replica of the newer build and run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0102_thread_exchanges.sql) with `psql -1` as the migration role. Older builds read the stored turns and ignore the tool results in them.

### Removing the old memory tables

Migration 0098 drops the old memory entry storage that 0052 left in place, together with its content. It removes the tables note_scopes, note_files, note_operations, note_revisions, note_deletions and note_maintenance, the memory_vectors table if you applied the optional semantic memory script, the learn_pending column of queue_runs and the workspace_memory column of workspace. No release since 0052 reads or writes them, so Markdown memory, queued work and the runtime grants above are unchanged. The optional semantic memory script is no longer shipped.

The drop cannot be undone from Hoot. If you want a copy of the old entries, back them up before you run `hoot migrate`, for example with `pg_dump --format=custom --table='note_*' --table=memory_vectors --file=hoot-old-memory.dump` as the migration role, or keep a full database backup. The entries are encrypted, so keep the installation key and key ID that wrote them with the copy. Stop any replica older than 0052 before migrating.

To roll back, stop every replica of the newer build, then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0098_drop_unused_memory_schema.sql) with `psql -1` as the migration role before you start the older binary. The script recreates the tables and columns empty. It cannot restore the dropped entries; restore those from your backup if you need them.

### Upgrading to notification-only Paws (0099)

Paws archive 1.8.0 only configures signed notifications, and work reaches Paws through the Linear app. This release removes the older direct Paws path: creating Paws issues with a member-linked Paws account from archive 1.7.0 and older, the Paws account link pages, and the notifications for issues created that way. Migration 0099 drops `paws_link_attempts`, `paws_member_grants`, `paws_notification_origins` and the `paws_ticket` column of `dashboard_login`. The stored personal Paws grants are deleted for good. Revoke Hoot's grants in Paws if you no longer need them.

Before upgrading Hoot, upgrade the Paws app to the 1.8.0 archive as `extensions/paws/README.md` describes, and connect notifications with a new setup code. The new release refuses to install an older Paws archive, and it does not start while one is enabled. If startup reports that Paws archives before 1.8.0 are no longer supported, disable the app with **hoot plugins** (`{"action":"disable","plugin":"paws","actor":"operator","expected":<revision>}`), start Hoot, then install the 1.8.0 archive as an update in **Apps** and enable it.

Stop older replicas before running `hoot migrate`; they still write the dropped column at sign-in. Reapply the runtime grants in **Prepare PostgreSQL**, which no longer name the dropped tables. To roll back, stop newer replicas and run `migrations/rollback/0099_drop_direct_paws_links.sql` with `psql -v ON_ERROR_STOP=1 -1 -f` as the migration role before starting the older binary, then reapply that binary's runtime grants. The rollback recreates the tables empty; members link their Paws accounts again on the older build.

### Removing environment-configured Paws webhooks

This release removes the Paws notification receiver that Hoot configured from `HOOT_PAWS_WEBHOOK_SUBSCRIPTION`, `HOOT_PAWS_WEBHOOK_WORKSPACE`, `HOOT_PAWS_WEBHOOK_PROJECT`, `HOOT_PAWS_WEBHOOK_ORIGIN` and `HOOT_PAWS_WEBHOOK_KEY_FILE`, and the unpaired callback `/api/integrations/paws/v1/webhooks` that it served. Paws notifications now come only through a webhook paired in **Connections → Paws → Paws notifications**. No migration is needed.

If your deployment sets those variables, pair the webhook in the dashboard before upgrading, or notices that Paws sends to the old callback are lost. On the current release, remove the variables and restart Hoot, because the dashboard refuses to pair while they are set. Then paste a new setup code from Paws Workspace → Webhooks, disable the old subscription in Paws, and delete the signing key file. The upgraded release ignores the variables and logs a `startup.paws_webhook` warning that names any that are still set. To roll back, an older binary reads the variables again; leave them unset there to keep the paired receiver.

### Plugin registry

A reviewed replacement of an installed plugin starts a new epoch, so queued
work cannot use the replacement under an old approval. Disabled
installations stay disabled and removed plugins stay removed.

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

Sentry is no longer a bundled plugin. Connect it as a native MCP connection
instead, as described in the [Sentry guide](https://github.com/pmdroid/hoot/blob/main/docs/sentry.md). An upgraded
installation keeps the old Sentry token, scope and channel grants in the
database, but no tool uses them. Disconnecting the old connection deletes the
stored token.

The bundled GitHub plugin has been removed in favour of a
[native MCP connection](github.md). Saved GitHub credentials and channel
approvals stay in the database but are no longer used.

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

### Channel grants

Each `channel_grants` row grants one channel read or write access to one plugin connection, limited to a resource such as a Sentry project or Datadog site. Access checks, tool offers, credential loads and audit entries use these rows. Each queued run keeps the grants it was admitted with. A revoked, changed or newly approved grant stops a run that is already queued rather than widening it. A grant for a new plugin starts unapproved.

### Inline visuals

Each version of a requested mockup or diagram is stored in `visual_artifacts`, with the request, HTML and PNG encrypted under the installation key. Rows expire with their queue run after 24 hours. Posting images and **Download HTML** files needs the optional `files:write` and `im:write` scopes described in the [Slack guide](slack.md). Without them, Hoot explains that the scope is missing.

### Image generation

Image generation stays off until an admin picks an image model and turns the Image generation permission on for a channel, as the [Slack guide](slack.md) describes under Generated images. The image_generations table holds one row per paid image request with the channel, the model, the listed price, the reported cost and the outcome. It never holds the prompt, and rows are deleted after 30 days. Two optional settings tune the spend caps, and invalid values prevent startup.

| Variable | Default | Allowed |
| --- | ---: | --- |
| `HOOT_IMAGE_MICRO_USD` | 100000 | 1000–1000000 |
| `HOOT_IMAGES_PER_CHANNEL_DAY` | 20 | 1–1000 |

### Plain Markdown memory

Hoot stores one encrypted `MEMORY.md` body per active channel and one private body per verified direct message. There are no entry rows, per-entry metadata, or background learning and consolidation. Conversation summaries still belong to individual threads.

From **Memory**, choose a channel to view the Markdown. A channel you can access appears even when its document is empty. Authorized edits replace the body at its current revision. If a concurrent edit wins, reload and reconcile before saving. Keep requester-only results and secrets out of shared Markdown. DMs are never shown on the shared dashboard. A memory document is context, not permission to use a tool or take an action.

Migration 0093 adds `memory_changes`, which records who changed a channel document and how: a save in the dashboard, or a change Hoot drafted and the requester approved in Slack. Repeat the runtime grant for it. Each row holds the Slack user, the kind of change, the size before and after and the time, never document text. Hoot keeps the 50 newest per document and shows them under **Recent changes** in **Memory**. DM documents are not recorded.

### Upgrading past the bundled GitHub, Sentry, Datadog and Linear plugins

These four plugins are no longer compiled in; their native MCP starters
replace them. On first start, Hoot disables each installed copy, records a
`retire` entry in the plugin history and keeps its stored credentials and
grants. Its tools are no longer offered and work pinned to it stops. **Apps →
Connections → Replaced integrations** lists it with a button that adds the
matching native connection and an **Uninstall** action that deletes its
stored secrets and grants. Nothing is copied into native connections. See
[Upgrading past the bundled plugins](https://github.com/pmdroid/hoot/blob/main/docs/upgrading-bundled-plugins.md) for
setup, scoping and rollback.

### App credentials

Bundled app credentials can come from the environment or from **Apps**. Each form saved in **Apps**, such as a client ID and secret or GitHub App details, takes precedence over its environment settings as a unit. Changes take effect without a restart. Hoot never displays saved values. A matching client ID cannot prove that a replacement secret is valid. Verify refresh before retiring the old secret, and keep the registered callback URLs unchanged. Disconnect before switching identities or deleting credentials used by a grant. Disconnecting removes the grant separately from the saved app configuration.

## 3. Configure the service

The repository's `.env.example` lists every variable that configures the `hoot` commands. Optional ones are commented out. Inject values into the Hoot process through your service manager. Hoot reads the environment at startup and does not load dotenv files.

| Runtime variable | What to set |
| --- | --- |
| `DATABASE_URL` | Runtime PostgreSQL connection, for example `postgresql://hoot_app@localhost/hoot` with credentials supplied securely. |
| `HOOT_PUBLIC_URL` | HTTPS origin only, such as `https://hoot.example.com`. Include the port if nonstandard. |
| `HOOT_BIND` | Default `127.0.0.1:3000` for a reverse proxy on the same host. |
| `HOOT_TLS_CERT` and `HOOT_TLS_KEY` | For direct HTTPS, supply both PEM paths and set the bind address and port. For a loopback HTTPS proxy, leave both unset. |
| `HOOT_ENCRYPTION_KEY` | Base64 encoding of 32 random bytes. Generate once with `openssl rand -base64 32` in a private terminal. |
| `HOOT_ENCRYPTION_KEY_ID` | A stable label such as `v1` for that specific encryption key. |
| `HOOT_AUDIT_RETENTION_DAYS` | Optional. Default `180`. Keep audit rows for 30–3650 days. Only an explicit `0` keeps them indefinitely. See Audit retention below. |
| `HOOT_ENCRYPTION_PREVIOUS_KEYS` | Optional. Only while you rotate the encryption key: the keys that came before the current one, as comma-separated `ID:KEY` pairs. See **Rotate the encryption key**. |
| `HOOT_ENCRYPTION_INDEX_KEY` | Optional. One `ID:KEY` pair: the key this installation started with. Required once you have rotated, and kept for good. See **Rotate the encryption key**. |
| `HOOT_LOG` | Optional. Default `info`. See section 6, Read the logs. |
| `HOOT_INSTANCE` | Optional replica name shown in every log line. Default `<hostname>-<pid>`. |
| `HOOT_PLUGIN_SIGNATURES` | Optional JSON with the public keys trusted to sign plugin archives, per publisher. See the section Require signed plugin archives. An invalid value stops startup. |

Store the encryption key and its ID in a secret manager, separately from database backups. Every restart must use the same key and ID to decrypt saved credentials, unless you are following the rotation steps below. Restrict access to the service environment, database and backups.

### Rotate the encryption key

Hoot seals every new value with the current key, `HOOT_ENCRYPTION_KEY`, and records `HOOT_ENCRYPTION_KEY_ID` beside it where the table has a column for it. A rotation adds a new current key, keeps the old one for opening until nothing depends on it, and then removes it. An installation that never rotates sets neither of the two optional variables and behaves as before.

Key IDs may use up to 64 letters, digits, `.`, `_` and `-`. Use a new ID for every new key and never reuse an ID for a different key. Hoot accepts up to eight previous keys.

1. Back up PostgreSQL. Generate a new key with `openssl rand -base64 32` and choose a new ID, for example `v2`.
2. In the service environment of every replica set:
   - `HOOT_ENCRYPTION_KEY` and `HOOT_ENCRYPTION_KEY_ID` to the new key and its ID.
   - `HOOT_ENCRYPTION_PREVIOUS_KEYS` to the old pair, for example `v1:<old key>`. On a later rotation, put the newest of the old keys first.
   - `HOOT_ENCRYPTION_INDEX_KEY` to the pair this installation started with, for example `v1:<first key>`. Set it at the first rotation and never change it afterwards.
3. Run `hoot check`, then restart all replicas together. A replica that still runs with only the old key cannot open values the new replicas write. From here on new values use the new key and older values still open. To avoid restarting everything at once, first roll out the new pair in `HOOT_ENCRYPTION_PREVIOUS_KEYS` with the old key still current and `HOOT_ENCRYPTION_INDEX_KEY` set, so every replica can open both, and swap the two in a second rollout.
4. With the same environment, but `MIGRATION_DATABASE_URL` in place of `DATABASE_URL`, run `hoot rekey --dry-run`. It changes nothing and prints, for every table, how many values are under each key ID. Then run `hoot rekey`. The service can keep running.
5. Read the report. `hoot rekey` works in small batches and can be interrupted and run again at any time. Values the service was using at that moment are skipped and listed as still on the old key; run the command again until the line for rewritten tables says that no rows remain on an older key. The command exits with an error if a value does not open with any configured key. Such values are left unchanged; check that the previous keys and the index key are the right ones.
6. Some values are short-lived and are not rewritten: pending sign-ins and setup tests (minutes to an hour), rendered visuals and pending approvals, plans and questions (up to a day). The report lists the counted ones under **left to expire**. Wait a day, then run `hoot rekey --dry-run` again and confirm that no table shows the old ID.
7. Remove the old key from `HOOT_ENCRYPTION_PREVIOUS_KEYS`. Keep `HOOT_ENCRYPTION_INDEX_KEY`. Run `hoot check`, which fails if stored values still name a key ID that is no longer configured or if memory no longer opens, then restart all replicas. `hoot serve` logs the same findings as `startup.keys` warnings and keeps running.

`hoot rekey` connects as the migration role because the runtime role cannot rewrite every table. It prints counts and key IDs only, never keys or stored values. Like `hoot migrate`, run it as a one-off command and keep `MIGRATION_DATABASE_URL` out of the running service.

What to expect:

- The index key is not used to seal anything after the rotation. Hoot derives the lookup identifiers of channel memory and of private thread history from the first key, and these identifiers cannot be recomputed from stored data. Without the index key Hoot would treat existing memory as empty. It therefore stays in the environment for the life of the installation and needs the same protection as the current key.
- Tool lists are tied to the stored credential they were read with. After `hoot rekey` moves those credentials, choose **Refresh tools** for each hosted MCP server under **Connections**; its settings and channels stay. For a plugin, save its read marks again.
- `hoot rekey` only handles the current installation generation. Values of earlier generations are unreachable to the service and are left as they are.
- To go back to the old key before step 7, make the old key and ID current again, list the new pair in `HOOT_ENCRYPTION_PREVIOUS_KEYS`, keep `HOOT_ENCRYPTION_INDEX_KEY`, restart all replicas and run `hoot rekey`. It moves the values written in the meantime back to the old key.

If a reverse proxy terminates HTTPS, forward requests to the loopback address, preserve the browser's `Origin` and cookies, and pass through the Slack callback query. Disable logging of request bodies, callback queries and credentials. The service needs outbound TLS to Slack, OpenRouter and Sentry.

Every dashboard response carries `Strict-Transport-Security: max-age=31536000`, so a browser that has reached the dashboard keeps using HTTPS for that host for a year. The header names neither `includeSubDomains` nor `preload`, because both affect your other hosts. To use them, set the header at your reverse proxy.

**Sign-in limits.** Hoot counts Slack sign-in requests in memory before it contacts PostgreSQL or Slack. Each client address may make 30 a minute and all addresses together 300 a minute, where one sign-in is two requests. Further requests get `429 Too Many Requests` with `Retry-After: 60` until the minute ends, and the log shows `auth.throttle`. Each replica counts separately and a restart clears the counts. Hoot uses the address of the TCP connection and never reads `X-Forwarded-For` or similar headers. With direct HTTPS that is the browser's address, or its /64 network for IPv6. Connections from the loopback address come from your proxy, so only the overall limit applies to them. Add a per-client request limit in the proxy if you want one. A proxy on another host looks like one client and shares the per-address limit across all of its users.
Apps reach only public addresses. Hoot resolves the hostname of an app destination, OAuth endpoint or hosted MCP server for each new connection and refuses it if any address in the answer is private, loopback, link-local or otherwise reserved. It connects directly to the checked address, follows no redirects and ignores `HTTPS_PROXY` for these calls. A server that is reachable only on a private network cannot be used as an app destination.

## 4. Connect the workspace

1. Follow [Set up Slack](slack.md) for the app, scopes, redirect URL and all eight `SLACK_` variables. The bot token, app-level token and sign-in client secret serve different purposes.
2. Run `hoot check`. It checks database migrations, the Slack bot and saved credentials, and prints which [isolation layers](https://github.com/pmdroid/hoot/blob/main/packages/sdk/BUNDLES.md#isolation-layers) plugin workers get on this host. A fresh Socket Mode installation also checks the Socket Mode handshake. A passed check still requires a browser login to verify the redirect and sign-in credentials.
3. Start one instance with `hoot serve`. Open `HOOT_PUBLIC_URL`. Choose **Sign in with Slack** as an active Slack workspace owner or admin and confirm **Claim ownership**. Hoot starts paused.
4. In **Apps**, [set up OpenRouter](openrouter.md). Activate the channel, then share a reviewed native MCP connection from its Apps settings. Native connections can supply [GitHub](github.md), [Sentry](sentry.md), [Datadog](datadog.md) and [Linear](linear.md) tools.
5. Invite Hoot to each channel. Open the setup link or **Activation → Add channel**, verify the channel and select its sources. Select **Activate Hoot**. OpenRouter can charge for setup probes and answers.

Under **Share with this channel**, installed plugins start at **Not shared**.
Choose **Read only** or, for plugins with write tools, **Read and write**.
Authorize OAuth writes in Apps first. You can activate a channel with installed
plugins alone. For an active channel, select **Review**, change the plugin
access and save. This starts fresh thread context and expires pending replies
and proposals in that channel.

## 5. Verify and operate

Ask `@Hoot which issues are open?` for a connected source in the selected channel. Check for an addressed reply under that message. Have a teammate ask a follow-up in the same thread. Each thread has its own context. Shared replies are visible to everyone who can read channel history. Avoid posting credentials or private data.

**Pause Hoot** stops questions and blocks pending answers everywhere. **Pause this channel** affects one channel. Setup links can still be sent on invitation. It cannot recall posts already sent to Slack. A model change applies to new questions. Replacing a credential or changing the source requires another activation. Changing startup environment variables requires restarting the process.

| Symptom | What to check |
| --- | --- |
| Migration or permission error | Compare the database names in both URLs. Run migrations with the migration role, apply grants in the correct database and verify the binary matches the schema. |
| Service refuses to start | Check missing variables, both TLS paths or a loopback bind, key length and key ID. Ensure the migration URL is absent. |
| Login fails or the channel is missing | Check [Slack setup](slack.md), the callback origin, app invitation and bot scopes. |
| Provider test fails | Follow the troubleshooting steps for [OpenRouter](openrouter.md) or the guide of the connected app. Failed replacements keep the previous configuration. |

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
| `slack.admission` | `enqueued` with the new `run_id` (`mention`, `follow_up`, `ambient`, `button`). `ignored`: `channel_not_active`, `mentions_only`, `not_in_thread`, `thread_inactive`, `duplicate`, `policy_denied`, `other_workspace`. `refused`: `actor_budget` or `channel_budget`, see Queue budgets and fair sharing below. `failed`: Slack redelivers the event. |
| `slack.notice` | The requester-only note after a refused message: `sent`, `skipped` (`audience_unverified`, `channel_not_active`) or `failed` (`timeout`, `slack_error`). |
| `queue.claim` | `claimed` by a worker, with the `claim_source` that woke it (`notified`, `due`, `poll`, `busy`, `startup`, `recovery`). A failed claim names the database `reason`. |
| `queue.listen` | `listening` (`connected`, `reconnected`) when queue notifications wake this process's workers. `polling` (`connect_failed`, `listen_failed`, `disconnected`, `probe_timeout`) when they do not and workers poll every 400 ms. Logged when the state changes. See **Queue wake-ups**. |
| `run.smart` | Smart mode: `engage`, `clarify` or `silent` (`smart_declined`, `smart_unavailable`, `smart_timeout`). |
| `policy.deny` | The `operation` or `reason` (`audience_unverified`) that stopped the run. |
| `run.read` | `answered` with `chars`. `failed` with a `reason` when the read could not finish and a short notice with the run reference is queued for the requester. `cancelled` with a `reason` when the run ends without a reply, for example `policy_denied`, `authorization_lost`, `audience_unverified` or `lease_or_scope_lost`. |
| `run.investigate` | `failed` or `partial` with a fixed reason listed below. Failure replies end with `Reference: <first 8 characters of run_id>`. |
| `run.confirm` | `confirmed`, `cancelled` or `ignored` for a proposal button or command. |
| `check.run` | A quick check finished `ok` or was `refused` with a fixed `reason` such as `timeout`, `exception`, `busy` or `result_too_large`, and `elapsed_ms`. `unavailable` (`jail_unavailable`) means this host cannot isolate scripts, so the tool is not offered. The script and its result are never logged. |
| `render.sandbox` | The mockup browser's sandbox test: `ready=true`, or `ready=false` with a fixed `reason` (`browser_missing`, `jail_unavailable`, `sandbox_missing`, `browser_failed`, `browser_timeout`, `unsupported_host`). Mockups fall back to a text flow until a later test passes. `render.failed` names the same reasons for one render, and `render.limit` reports a browser stopped at the memory limit. The page is never logged. |
| `image.generate` | One image request: `made` with `bytes`, the listed price as `estimated` and the reported `cost` in micro-USD, `denied` with a fixed `reason` (`images_off`, `no_image_model`, `busy`, `price_unlisted`, `over_price_cap`, `over_daily_cap`, `too_close_to_time_limit`), `unpriced`, `refused`, `failed` or `unknown` with a fixed `cause`, or `over_price_cap` when OpenRouter reported a higher cost than the cap for a picture that was already made. The prompt and the picture are never logged. |
| `agent.wait` | A pause inside a run finished `ok` with `elapsed_ms`, or was `refused` (`too_close_to_time_limit`, `wait_limit_reached`, `waiting_budget_spent`, `too_many_runs_waiting`, `invalid_seconds`). |
| `slack.reply` | `sent`, `retry` (`rate_limited`), `rejected` (`slack_error` with Slack's `code`, `reply_too_long`, `stale_installation`) or `uncertain`. A truncated reply has `reason="truncated"`. |
| `slack.receipt` | The reply was `confirmed` by the API `response` or the Slack `echo`. |
| `queue.retry` | `scheduled` with `delay_ms` and a `reason`: a reply waits out a Slack rate limit, or a read is repeated after a temporary failure. `waiting` for a Slack receipt. Hoot never posts the same reply twice. |
| `queue.lease`, `run.interrupted` | A worker stopped after a lost claim or changed scope (`lease_or_scope_lost`), a deadline (`lease_deadline`), or a database failure (`renew_database`, `renew_timeout`). |
| `run.finish` | Terminal state: `sent`, `silent`, `cancelled`, `failed`, `exhausted`, `unconfirmed` or `expired` (after 24 hours). |
| `plugin.isolation` | Logged once by `hoot serve`: the kernel layers around plugin workers on this host. `full`, or `reduced` with the `count` of optional layers in use and the missing ones in `reason` (`landlock`, `user_namespace`, `network_namespace`, `ipc_namespace`, `uts_namespace`, `exec_lock`, joined by commas). `unavailable` (`jail_unavailable`) means no worker can be isolated, so plugin code does not run. See [isolation layers](https://github.com/pmdroid/hoot/blob/main/packages/sdk/BUNDLES.md#isolation-layers). |
| `startup`, `startup.migrate`, `shutdown` | Process start, migration result, listening address and failures with `reason` and `cause`. |
| `auth.throttle`, `auth.login` | Slack sign-in requests over the limit were `refused`, or a failed sign-in was `denied` without an audit row (`audit_limit`). Logged once a minute at most with `suppressed` repeats. |
| `audit.retention` | Audit rows past the retention period were `expired`, with their `count`. |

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
| `upstream_unavailable`, `provider_timeout`, `model_temporary` | The answer service reported a temporary failure or timed out. Check `provider.retry` and `queue.retry` events and try later. |
| `read_timeout`, `attempts_exhausted` and database or network reasons on a failed `run.read` | The run could not finish and the requester received a short notice. Use the run reference to inspect preceding events. `attempts_exhausted` means no worker finished any of the five attempts, for example after repeated restarts. |
| `model_configuration` | The configured model identifier failed validation. Check the model in **Apps**. |
| `investigation_failed` | No more specific cause was confirmed. Use the run reference to inspect preceding events. |

A `slack.reply` with `outcome="rejected"` names Slack's error code, for example `not_in_channel` or `missing_scope`. Fix the Slack app or channel. Hoot does not retry a rejected reply.

### Tools, models and providers

Inside a run, the agent, the bundled plugins and the provider clients log the steps below. They share the `run{run_id=…}` span, so the same `journalctl --grep 'run_id=…'` shows them. They use these extra fields: `provider`, `plugin`, `tool`, `tools`, `model`, `turn`, `phase`, `output_cap`, `previous_output_cap`, `tools_offered`, `tool_calls`, `rounds`, `finish`, `empty`, `partial`, `replayable`, `decision`, `limit`, `used`, `max`, `requests`, `requests_left`, `calls_left`, `invalid_calls`, `corrections`, `skill`, `gates`, `unavailable`, `hint` and the token `input`, `output` and `cost`. Tool names are registered names, never text from the model. A failure adds a fixed `hint` with the next step.

| Event | What it shows |
| --- | --- |
| `agent.scope` | Capabilities of the channel's approved grants, such as `datadog:datadog,github:github`. A missing capability explains a missing tool. |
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

Hoot skips the entire batch if an offered tool has invalid arguments. It can ask for corrections twice per run within the existing request, time and cost limits. Each skipped call still consumes a call slot. Rig answers each skipped call with a fixed hint in the normal conversation, without the refused arguments, and the model must use fresh IDs. A later `tool.correction` means the model returned an acceptable reply. Check `tool.call` to see which operations actually ran. After two unsuccessful repairs, `model.synthesis` reports `repair_limit` and Hoot asks for a text answer with tools disabled.

Hoot uses existing evidence for identical reads and checks current access before sending it. Reused IDs and repeated draft attempts stop tool use. A correction cannot approve a draft. Authorization and provider failures never trigger argument repair.

If instead `agent.run` shows `reason="model_chose_no_tools"`, the model answered without calling the tool. `model.call outcome="rejected" reason="invalid_arguments"` means Hoot refused the arguments before anything ran. `reason="unauthorized" status=401` or `status=403` on `provider.request` means the provider refused the request.

**Example: an installed plugin's search timed out.**

```text
INFO …:agent: retrying temporary provider failure event="provider.retry" provider="acme" operation="request" attempt=1 decision="retry" reason="timeout" delay_ms=298
INFO …:agent: retrying temporary provider failure event="provider.retry" provider="acme" operation="request" attempt=2 decision="retry" reason="timeout" delay_ms=442
WARN …:agent: giving up on temporary provider failure event="provider.retry" provider="acme" operation="request" attempt=3 decision="give_up" reason="timeout" limit="attempts"
WARN …:agent: provider request event="provider.request" provider="acme" operation="logs" outcome="error" reason="timeout" replayable=true elapsed_ms=37011 hint="provider slow or unavailable, retry later"
WARN …:agent: tool call event="tool.call" tool="acme_search_logs" turn=1 outcome="unavailable" reason="provider_failed" elapsed_ms=37020
```

**Example: the model failed.** Temporary failures are retried within the attempt. If no tool has run yet, the queue then schedules the whole read again. The last attempt ends the run with a notice:

```text
WARN …:agent: model call event="model.call" model="google/flash" turn=1 attempt=1 outcome="error" reason="model_temporary" tools_offered=24 elapsed_ms=30012
INFO …:agent: retrying temporary provider failure event="provider.retry" provider="openrouter" operation="chat" attempt=1 decision="retry" reason="upstream_unavailable" delay_ms=240
WARN …:agent: giving up on temporary provider failure event="provider.retry" provider="openrouter" operation="chat" attempt=3 decision="give_up" reason="upstream_unavailable" limit="attempts"
WARN …:agent: investigation finished event="agent.run" model="google/flash" outcome="failed" reason="model_temporary" tools_offered=24 tool_calls=0 rounds=1 elapsed_ms=91530
INFO …: read scheduled for another attempt event="queue.retry" outcome="scheduled" reason="upstream_unavailable" delay_ms=2310 elapsed_ms=91544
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

All replicas need access to both handoff tables. Selections and random destination references expire after five minutes. Rows contain Slack identifiers, a selected permalink or a message fingerprint, and are deleted with the source run. They contain no destination transcript.

### Approved handoff delivery

Encrypted drafts are retained until the source run is removed. Keep the encryption key consistent across replicas. Enable Slack interactivity and message events for confirmations and delivery receipts.

A preview parks its source run until a click or expiry. Before calling Slack the worker records `reconcile` in `handoff_destinations`. A successful response or verified bot echo records the reply timestamp. Only a definite rate limit permits another dispatch. If the result remains unknown, check the destination in Slack before starting a new request. Never reset a pending send manually. Keep message text, links and approval identifiers out of diagnostics.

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

## Audit retention

The audit trail in `audit_log` holds account IDs, run IDs, operations, policy reasons and admin actions. Hoot keeps each row for `HOOT_AUDIT_RETENTION_DAYS` (default 180) and then deletes it. Set 30–3650 days, or explicitly `0` to keep every row. Set the same value on every replica: when replicas differ, the shortest period applies. The setting covers every row in the database, including rows written before the upgrade, so set it before the first start of this version if you need a longer period. Backups can outlive deletion.

Migration 0096 adds the `hoot_expire_audit_log` function. Reapply the runtime grants in **Prepare PostgreSQL** after migrating. The periodic cleanup calls the function once a minute and removes at most 2,000 expired rows per pass, oldest first, so a large backlog drains over hours without a long delete. The runtime role still cannot read, change or delete audit rows directly, and the function never removes a row younger than 30 days. Each pass that removes rows logs `audit.retention` with the `count`. If `queue.cleanup` fails with code `42501` after the upgrade, the grant is missing. Stop all replicas of this version before running `migrations/rollback/0096_audit_log_retention.sql`.

A failed Slack sign-in is recorded as `login_denied` only when the browser had started that sign-in on this installation, and at most 30 times an hour. Later failures in the same hour appear in the log as `auth.login` with `reason="audit_limit"` and a `suppressed` count. A sign-in return without a matching start is refused and not recorded. Expired sign-in attempts and dashboard sessions are removed by the same periodic cleanup.

## Shared Slack thread history

Set the same environment on every replica and restart them together. Omitted values use the defaults below. Empty, signed, nonnumeric or out-of-range values fail startup.

| Variable | Default | Effect |
| --- | --- | --- |
| `HOOT_THREAD_RETENTION_DAYS` | `1` | Store confirmed turns for 1–3650 periods of 24 hours from receipt of each question. Only an explicit `0` opts into indefinite retention. |
| `HOOT_THREAD_TURNS` | `12` | Consider the newest 1–50 confirmed question and answer pairs for initial context. All parts of one reply count once. |
| `HOOT_SLACK_MESSAGE_BYTES` | `6000` | Accept 1–40,000 UTF-8 bytes for the current Slack message, including in Smart mode. |

For a month of storage with a short prompt, use `HOOT_THREAD_RETENTION_DAYS=30` and `HOOT_THREAD_TURNS=6`. The current question, live Slack discussion and tool results have separate limits. Rig continues the thread with complete recent pairs within `HOOT_CONTEXT_HISTORY_TOKENS` (8,192 estimated tokens by default) and 16 KiB of text. What the newest of those turns read from connected apps fills the room that is left, up to 32 KiB in total by default. Smart triage uses at most three recent pairs and skips the checkpoint. Hoot counts JSON escaping, channel memory and tool schemas and reserves answer capacity. Set `HOOT_SLACK_MESSAGE_BYTES=40000` on all replicas for longer questions. This does not increase model limits or spend allowances. If the question cannot fit, shorten it or split it across messages. Smart stays silent when it cannot classify an ambient message. Request byte limits, model context and run token budgets still apply, including to Smart decisions. Moving out of the window leaves a turn in storage and does not write to the channel document. Authorized thread reads can request older retained turns.

Hoot saves each confirmed question and answer, including clarifying questions and offers, and what the turn read from connected apps, at most 6 KiB for one result and 24 KiB for one turn. Longer results are shortened. All of it is encrypted together and expires together, so indefinite retention also keeps these results. Results of Hoot’s own tools, Slack reads and `MEMORY.md` are not stored. Stored results of a hosted MCP server reach the model only while the channel still offers that tool. Turns are saved independently of memory edits and handoff eligibility. If the latest exchange is missing after an upgrade, Hoot can use the requester's still-live delivery receipt for the same thread and access scope. This fallback ends when the queue record expires. It does not import messages from Slack or restore forgotten history.

After final delivery Hoot can make an additional paid, tool-free OpenRouter call to summarize older confirmed turns. A replica processes one root at a time, in batches of at most 64 turns. Each attempt has a 12-second timeout, at most 1,024 output tokens and a ceiling of 720,000 micro-USD under the existing routing price limits. Use a provider key spend limit to cap total spend across threads. An interrupted or rejected attempt will not be charged again for the same prefix. A longer prefix can be tried after another delivery. Look for `thread.summary` warnings if checkpoints stop advancing.

The encrypted checkpoint belongs to a single thread and audience. It carries the goal, decisions and corrections, outstanding and completed work, explicit owners and references with attribution. Treat these as leads. Hoot checks access again before model use and delivery. A missing Slack page or unavailable checkpoint leaves gaps, which Hoot flags alongside recent evidence. This summary cannot authorize actions, authorize a memory edit or serve as handoff evidence.

On restart a shorter finite policy caps existing deadlines from the original question time, including turns previously kept indefinitely. A longer policy or zero applies to new confirmations and cannot extend an existing deadline. To retire indefinite storage, restart with a finite policy. Expired evidence becomes unreadable immediately and cleanup normally runs every minute. A checkpoint expires at the earliest evidence boundary and is discarded on purge. Loss of channel access, changed grants, a paused channel or a replaced installation can remove history sooner, even under indefinite retention. Muting and the follow-up window still control participation.

Raw jobs, watches and delivery payloads remain on the 24-hour queue clock. Approval buttons still expire after ten minutes. Confirmed exchanges that use only the channel’s MEMORY.md are available to eligible participants in the same thread while channel access still matches. Editing the document keeps them, and they take part in summaries. Asking Hoot to forget something, or clearing the document, deletes the stored history of every thread in the channel. Existing requester-only history keeps its original audience. An approved or cancelled action is stored once it is decided, with its result. Hoot excludes private recall, open proposals, settings changes, watch notifications and unconfirmed sends from shared history. The queue and Slack can hold their own copies. Forgetting stored history does not delete Slack messages, independent memory documents or backups. The database retains routing, grant, timestamp and sequence metadata alongside authenticated ciphertext. Protect snapshots and WAL archives, keep the installation key and key ID separately, and apply your deletion policy to restored backups before serving traffic. Monitor disk usage when opting into indefinite storage.

## Queue budgets and fair sharing

Hoot limits how many requests one member and one channel can have open at the same time, so a busy thread or a single person cannot occupy every worker. A request is open from the moment Hoot accepts the Slack message until its answer is sent, it is stopped or it expires. Both limits are counted in PostgreSQL inside the admission transaction, so they hold across replicas.

Set the same environment on every replica and restart them together. Omitted values use the defaults below. Empty, signed, nonnumeric or out-of-range values fail startup, and the channel limit cannot be below the member limit.

| Variable | Default | Effect |
| --- | --- | --- |
| `HOOT_MEMBER_OPEN_RUNS` | `8` | Open requests one member may have across the workspace (1–1000). |
| `HOOT_CHANNEL_OPEN_RUNS` | `24` | Open requests one channel may have across all its members (1–1000). |

A mention, a reply in a project thread, a follow-up in a live thread, an ambient message that Hoot picks up in All or Smart mode and a retry button each count as one request for the member who sent it. A message over either limit is acknowledged to Slack and dropped. It is not queued for later. `slack.admission` reports `refused` with `actor_budget` or `channel_budget`.

These always get through and are never counted: Stop as text, Slack's native stop, a "stop reading" request, approval and download buttons, scheduled wake-ups, watches, edits of an earlier message and expiry notices. Because every member can still stop their own requests, a full budget never leaves someone unable to free it.

When the refused message was addressed to Hoot (a mention, a project reply or a follow-up in a live thread), the sender gets one short note that only they can see, at most once per channel every ten minutes. Hoot sends it only after confirming with Slack that the sender is still an eligible member of the channel. If that cannot be confirmed, Hoot sends nothing. Unaddressed ambient messages are dropped silently. `slack.notice` reports the outcome.

Workers share capacity instead of serving strictly oldest first. Answers that are ready to post go first. Among requests waiting to be read, a worker prefers the channel with the fewest requests in progress, then the channel served least recently, and applies the same two rules to the member. Order inside one thread is unchanged. A deep backlog in one channel therefore delays that channel and not the others. Capacity is not reserved: when every worker is busy, a new request still waits for one to finish.

Workspace admins can read the current queue at `GET /api/workspace/queue` and under Settings, Advanced in the dashboard. It lists each open request with its channel, the member who asked, stage, state, kind, attempts and age, together with per-channel counts and how many messages were refused in the last hour. It never includes message text or answers.

### Upgrade (0094)

Apply migration 0094 with `hoot migrate` before starting the new release. It adds columns to `queue_runs` and `queue_inbox` and two partial indexes, and needs no new runtime grants. Requests accepted before the upgrade are not counted against either limit and finish normally.

## Project threads

Project threads need no extra Slack scopes. See [Slack setup](slack.md) for event coverage and examples.

The shared goal, decisions and tasks occupy at most 8 KiB encrypted on the existing root. The project deadline is fixed at confirmation using `HOOT_THREAD_RETENTION_DAYS` (default 24 hours, explicit zero indefinite). Edits, pause and resume never renew it. To allow multi-day projects, configure the same longer policy on all replicas before starting them. Reducing the policy shortens existing deadlines on startup. Conversation turns still expire individually. Summaries and verified references follow the existing checkpoint rules. Ordinary queue and approval content remains subject to the 24-hour ceiling.

Cleanup clears expired projects and those without an active matching channel and plugin scope. Forget removes the history, cancels scoped queue work and keeps a content-free root marker to prevent automatic Slack rereads, plus delivery identifiers for the confirmation. It does not erase Slack, separate Notes or external service records. Audit events `project.change` and `project.dashboard` record operation and opaque identifiers without project text.

## OAuth client registration

`plugin_oauth_clients` retains encrypted registration responses and unresolved attempts across disconnects. All replicas need the same encryption key and public URL.

If a registration outcome is unknown, reconcile it with the issuer before retrying. Prefer entering the recovered public client ID in Apps. Only after confirming that no client was created, stop all replicas and have the database operator remove the specific unresolved row by team, plugin, connection and attempt UUID with `ciphertext IS NULL`. Restart and click Connect.

## Resume Slack requests after MCP login

All replicas need the same encryption key and status configuration. Enable interactivity for the configured transport in the [Slack guide](slack.md).

When a gateway sends a structured URL challenge, the requester sees private sign-in links, **I’ve signed in** and **Cancel** in the original thread. Only that requester can use the controls. Access acquired through the gateway can be shared by the channel. If you use only gateway OAuth, click **I’ve signed in** after completing all links. Hoot keeps the original question and tool arguments.

For automatic completion checks, configure these three environment variables together on each worker. The first value is the actual installed plugin ID. This release supports one polling endpoint per installation.

```sh
HOOT_MCP_STATUS_PLUGIN=sample
HOOT_MCP_STATUS_URL=https://api.example.com/v1/auth/status
HOOT_MCP_STATUS_TOKEN=<server-side API key for the gateway's project>
```

Inject the token from secret storage. Use a credential allowed to read authorization status in the gateway's project. The gateway OAuth grant alone does not establish this permission. Hoot sends a bearer-authenticated GET to the configured HTTPS endpoint on the gateway origin with `id` and `include_token=false`. The endpoint must recognize the challenge IDs. The plugin and model never receive the status credential or response. Hoot polls about every ten seconds while pending. A failed authorization stops the request. If the endpoint is unavailable the private button still works.

Hoot stores the invocation and opaque state encrypted in the existing queue. It releases the worker while waiting, then rechecks channel access, plugin revision, connection and the planned request. A completed read goes back to the model as evidence for the original question. Hoot resumes a confirmed write only for a stateful challenge on that exact operation within its original approval window, using a single-use receipt. An ambiguous write is never automatically repeated. Waits expire after at most 15 minutes. A second challenge or a legacy `-32042` error requires a fresh request. Dashboard connection tests still require a manual retest.

## MCP discovery and thread routes

Hoot keeps encrypted discovery metadata for up to 45 minutes. The cache is shared by workers for the same workspace, channel, grants, connection and installed revision. A gateway sign-in invalidates older discovery for that plugin. The host stores tool names, short descriptions, input field names, types, required flags, standard boolean annotations and supported schema constraints such as size and numeric limits. Rig registers up to 32 compatible remote operations on the next turn and restores direct tools on subsequent messages. It excludes result content, input values, examples, defaults and selection IDs.

The separate encrypted route for a completed call contains only the dispatcher and remote tool names. Hoot loads up to six recent routes from that thread. Private receipts stay scoped to the requester. Expired or forgotten runs cannot supply context. Cached data helps the model select a route. A new run still needs fresh evidence for read-only passthrough and may need a new selection ID. A remote tool's read-only hint alone never skips approval: the tool must also be on an admin-reviewed read list, see **Reviewed reads** in `docs/mcp-tool-catalog-review.md`.

For diagnostics, `plugin.discovery` reports failures to read or save metadata. `plugin.output` with `reason="max_length_reached"` indicates a possible clipped projection.

## Scheduled thread replies

Workers pick up due schedules alongside the normal queue. No cron process or new Slack scope is required. The pending prompt is encrypted with the workspace key. Proposals and active runs follow the regular queue retention rules. A due prompt becomes a normal queued turn in the same transaction that consumes the schedule. If Hoot is offline, a wake can catch up for up to 24 hours. Check `schedule.wake` for the queued count. Zero means the scheduled turn was no longer eligible.

## Slack native status and live plans

`queue_plans` stores one encrypted latest progress snapshot per logical request plus metadata, revisions, the Slack plan message timestamp and bounded retry fields. The snapshot content is authenticated encryption; task labels are not stored in plaintext. `slack_thread_status` stores only the latest lifecycle state per thread so replicas serialize transitions. Plans follow the originating queue run's expiry and are removed by normal queue cleanup. The plan messages use `chat:write`. If Slack denies the native status scope, the working reaction uses `reactions:write`; see [the Slack setup guide](slack.md). Optional native Stop requires subscribing to the `agent_session_stopped` event; without that subscription Slack shows a noninteractive indicator and Hoot retains ordinary text Stop.

## Channel behavior, guidance and locks

Each channel has a behavior revision, a sleeping Smart idle clock, per-field member-edit locks and encrypted channel instructions. The workspace has encrypted guidance. Changes are audited in the content-free `channel_behavior_audit` table. Newly activated channels start with member edits unlocked, and setup shows that policy.

Instructions and workspace guidance use the existing workspace encryption key and key ID with authenticated encryption. Raw tables, audit rows, queue proposals and logs contain ciphertext or changed field names, never instruction text. Keep backups and the key protected together. Changing the key without re-encrypting makes guidance unreadable.

## Optional outbound destination restrictions

Admins can restrict outbound destinations with workspace and channel network rules. Policy changes write content-free audit rows. An empty workspace rule set leaves approved plugin behavior unchanged. A channel can also use **Block all app requests**. Otherwise empty channel rules inherit workspace policy; nonempty rules allow only selected destinations within that policy. Destinations are exact HTTPS origins declared by plugin operations. Documentation links are not network grants. Removing restrictions returns to the approved plugin ceiling; it never expands beyond reviewed grants and origins.

The broker checks the actual outbound origin before every send and allowed text redirect hop, including retries and hosted MCP, against live rules. OAuth sign-in and installation traffic stay separate and continue to use their existing reviewed destinations. Admin previews show affected plugins and channels; committing requires the current policy revision, so a stale preview cannot overwrite a newer change. Audit rows contain only fixed outcomes/reasons, actor, revision and safe references, never URLs or payloads.

## Paws notifications

Paws notifications are optional. Hoot keeps notification receipts and the originating request of each verified Linear hand-off.

Verified Linear-first handoffs have a local return path, pinned to the notification binding and the personal grant. Recording a verified origin needs INSERT and the idempotent conflict update on `issue_id`, which the runtime grant block above includes. A signed event without a matching local origin does not contact Slack. A matched event can send a private status and a link back to the original Slack thread, but never issue or PR contents. Reordered events that say a question has already been answered suppress a later notification for that same question.

From Connections → Paws → Paws notifications, an admin pastes a short-lived code issued under Paws Workspace → Webhooks. The host sends it only to the exact HTTPS origin already approved for the installed Paws app. No Paws runtime credential is used. The generated signing key is encrypted before Paws challenges the callback. Signed runtime events are retried by Paws while the binding is pending. Manage rotation and disconnection in Paws; Hoot does not yet manage those actions. See [the staging walkthrough](https://github.com/pmdroid/hoot/blob/main/docs/hoot-paws-notification-staging.md).

## Private plugin choices

A paused run can ask its requester to choose privately. Interactive choices use the same Slack DM scopes as private approvals (`im:write` and `chat:write`). Hoot posts one durable DM, binds its receipt to the original run, and resumes only from the requester’s selection. If private DM delivery cannot be attempted, Hoot can show the choice labels in a requester-only notice. An uncertain send is never repeated.

## Queue wake-ups (0095)

Apply migration 0095 before starting this build. It needs no new runtime grants. Triggers on `queue_runs`, `queue_plans` and `thread_wakes` notify the PostgreSQL channel `hoot_queue` when work appears, and each process that runs workers listens on it. The payload is the workspace ID and its generation, never message content. Any role that can connect to the database can listen on or notify this channel, so a notification only prompts the normal claim and authorizes nothing.

A listening worker wakes on a notification, at the time delayed work becomes due (a retry, a scheduled reply, an expired lease or proposal, a paced plan update) and every 5 seconds as a fallback. Idle workers no longer query PostgreSQL every 400 ms.

The listener keeps one PostgreSQL connection per process, outside the pool of at most 12. Allow 13 connections for each process that runs workers. `HOOT_ROLE=scheduler` runs no workers and uses the pool alone.

Notifications need a session-level connection. A transaction-pooling proxy, such as PgBouncer in transaction mode, accepts `LISTEN` and then delivers nothing. Every 30 seconds Hoot sends a notification through the pool and expects it at the listener within 5 seconds. Until the first one arrives, and whenever the listener is disconnected or stops hearing them, workers poll every 400 ms as before and the listener reconnects with a backoff of up to 30 seconds. After reconnecting, one claim pass covers the notifications it missed. Check `queue.listen` in the logs: `outcome="listening"` means wake-ups work, and a lasting `outcome="polling" reason="probe_timeout"` means `DATABASE_URL` goes through a proxy that cannot deliver them.

To roll back, stop every replica of the newer build. Then run [the rollback script](https://github.com/pmdroid/hoot/blob/main/migrations/rollback/0095_queue_notify.sql) with `psql -1` as the migration role before you start the older binary. Older binaries poll and never listen.

## Native MCP follow-up tool suggestions

Hoot keeps up to three hashes of tools used per authorized native read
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

## Native MCP channel writes

Migration 0097 added a write switch to each channel's native MCP grant and the
`hoot_native_mcp_live_write` function in the grant block above. Since migration
0101 the channel's **Writes** setting takes the place of the switch. Writes run
as the connection's shared account; receipts use the existing
`plugin_write_receipts` table. Roll back 0101 first, and stop newer replicas,
before `migrations/rollback/0097_native_mcp_channel_writes.sql`; pending native
write confirmations then abort without contacting the server.

### Several native MCP connections per channel

Migration 0100 lets a channel share more than one native MCP connection: one
grant per approval (and so per connection) instead of one per channel. A run
pins every live grant of its channel and keeps one delivery receipt per grant
it used. Existing grants keep their ids, approvals and write switches; no
grant or credential is copied or removed. It needs no new runtime privileges.
`migrations/rollback/0100_native_mcp_channel_connections.sql` refuses to run
while any channel shares more than one connection or any run used more than
one; remove the extra grants and let pinned runs finish first.
