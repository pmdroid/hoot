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
    queue_threads, queue_inbox, queue_runs, channel_settings, channel_invitations, plugin_credentials, channel_grants,
    plugin_settings, plugin_setup_candidates, plugin_setup_reads,
    visual_artifacts, plugin_oauth_state, plugin_grants, plugin_write_receipts TO hoot_app;
GRANT SELECT ON channel_workspace TO hoot_app;
GRANT INSERT ON audit_log TO hoot_app;
GRANT USAGE ON SEQUENCE audit_log_id_seq TO hoot_app;
```

Migration 0015 adds the plugin_credentials table. Reapply the grants above before serving traffic. Existing grants stay in connection_credentials.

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
2. Run `hoot check`. It checks database migrations, the Slack bot and saved credentials. A fresh installation also checks the Socket Mode handshake. A passed check still requires a browser login to verify the redirect and sign-in credentials.
3. Start one instance with `hoot serve`. Open `HOOT_PUBLIC_URL`. Choose **Sign in with Slack** as an active Slack workspace owner or admin and confirm **Claim ownership**. Hoot starts paused.
4. In **Apps**, [set up OpenRouter](openrouter.md) and at least one of [GitHub](github.md), [Sentry](sentry.md), [Linear](linear.md) or [Datadog](datadog.md). Allow outbound HTTPS to the connected services, including `github.com` and `api.github.com` for GitHub, `api.linear.app` for Linear and the selected regional API site for Datadog. Tests expire after five minutes or a restart. Saving a key does not activate replies.
5. Invite Hoot to each channel. Open the setup link or **Activation → Add channel**, verify the channel and select its sources. Select **Activate Hoot**. OpenRouter can charge for setup probes and answers.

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
| `chars`, `truncated`, `status`, `count`, `suppressed` | Reply length, Slack truncation, HTTP status, a count and repeats hidden by rate limiting. |

Logs never contain message text, answers, prompts, model output, credentials, headers, URLs, SQL parameters or error text from other libraries. Slack user IDs are omitted. Provider and model events are described with each app.

**Lifecycle.** Each request produces these events, in order:

| Event | Outcomes and reasons |
| --- | --- |
| `slack.socket` | `connected`, `disconnected` (`refresh_requested`, `slack_warning`, `closed`), `failed` with `attempt` and `delay_ms`, `recovered`, `waiting` (`workspace_not_claimed`). |
| `slack.admission` | `enqueued` with the new `run_id` (`mention`, `follow_up`, `ambient`, `button`). `ignored`: `channel_not_active`, `mentions_only`, `not_in_thread`, `thread_inactive`, `duplicate`, `policy_denied`, `other_workspace`. `failed`: Slack redelivers the event. |
| `queue.claim` | `claimed` by a worker. A failed claim names the database `reason`. |
| `run.smart` | Smart mode: `engage` or `silent` (`smart_declined`, `smart_unavailable`, `smart_timeout`). |
| `policy.deny` | The `operation` or `reason` (`audience_unverified`) that stopped the run. |
| `run.read` | `answered` with `chars`, or `cancelled` with a `reason`. |
| `run.investigate` | `failed` (`connection_missing`, `model_failed`, `model_temporary`, `provider_unverified`, `evidence_unavailable`). The reply ends with `Reference: <first 8 characters of run_id>`. |
| `run.confirm` | `confirmed`, `cancelled` or `ignored` for a proposal button or command. |
| `slack.reply` | `sent`, `retry` (`rate_limited`), `rejected` (`slack_error` with Slack's `code`, `reply_too_long`, `stale_installation`) or `uncertain`. A truncated reply has `reason="truncated"`. |
| `slack.receipt` | The reply was `confirmed` by the API `response` or the Socket Mode `echo`. |
| `queue.retry` | `scheduled` with `delay_ms`, or `waiting` for a Slack receipt. Hoot never posts the same reply twice. |
| `queue.lease`, `run.interrupted` | A worker stopped after a lost claim or changed scope (`lease_or_scope_lost`), a deadline (`lease_deadline`), or a database failure (`renew_database`, `renew_timeout`). |
| `run.finish` | Terminal state: `sent`, `silent`, `cancelled`, `failed`, `exhausted`, `unconfirmed` or `expired` (after 24 hours). |
| `startup`, `startup.migrate`, `shutdown` | Process start, migration result, listening address and failures with `reason` and `cause`. |

Repeated failures in background loops (`slack.socket`, `queue.claim`, `queue.cleanup`, `slack.invitation`) are logged once a minute at most, with the number of `suppressed` repeats.

**Worker recovery.** PostgreSQL grants a 30-second lease. Workers renew every 10 seconds during long calls. Each attempt has an eight-minute ceiling and ends earlier if the job expires. The normal investigation budget remains 90 seconds. On shutdown workers stop taking new jobs and have up to eight seconds to finish active work.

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
WARN hoot{instance=hoot-1}:run{run_id=1f3a9c2e-... stage=read attempt=1}: investigation failed event="run.investigate" outcome="failed" reason="model_failed"
WARN hoot{instance=hoot-1}:run{run_id=1f3a9c2e-... stage=send attempt=1}: Slack reply not cleanly posted event="slack.reply" outcome="retry" reason="rate_limited" code="ratelimited" status=200 truncated=false chars=96 elapsed_ms=143
INFO hoot{instance=hoot-1}:run{run_id=1f3a9c2e-... stage=send attempt=1}: run scheduled for another attempt event="queue.retry" outcome="scheduled" reason="slack_rate_limited" delay_ms=2000 elapsed_ms=150
INFO hoot{instance=hoot-2}:run{run_id=1f3a9c2e-... stage=send attempt=2}: Slack reply posted event="slack.reply" outcome="sent" reason="ok" status=200 chars=96 elapsed_ms=120
```

Test the model in **Apps**. A `slack.reply` with `outcome="rejected"` names Slack's error code, for example `not_in_channel` or `missing_scope`. Fix the Slack app or channel. Hoot does not retry a rejected reply.
