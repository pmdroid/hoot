# Datadog setup

Hoot needs a Datadog site, an organization API key and a service account application key. No monitor ID is needed. Everyone eligible in the activated Slack channel can request summaries across the resources the service account can read.

1. In Datadog **Organization Settings**, create a dedicated service account. Give it monitor read access (`monitors_read`) and read permissions for the logs, metrics and indexed APM spans that you want Hoot to query. Restrict the account to data suitable for the channel.
2. Create an organization API key and a [service account application key](https://docs.datadoghq.com/account_management/api-app-keys/). Allow a few seconds for new keys to propagate.
3. In **Apps → Datadog → Connect**, select your [Datadog site](https://docs.datadoghq.com/getting_started/site/) and paste both keys. **Test connection** calls the regional `/api/v2/validate_keys` endpoint. This verifies the key pair. Check individual permissions with known queries after activation.
4. **Connect** retests and encrypts both keys in PostgreSQL. Review channel access under **Activation**.

## Add to a live channel

Connecting a new source leaves Hoot active. The new connection stays private until an admin selects **Apps → Review channel access** and adds it to the current channel. This starts fresh thread context and expires previous proposals and queued replies. Rotating a credential for the same scope preserves existing channel choices. A change to an approved scope requires another activation review.

## Investigate in Slack

With any chat model, use `@Hoot datadog` to check for alerting monitors. Hoot returns up to ten results and links to Datadog. A tool-capable model can also search monitors by name and query telemetry with optional service and environment filters. Try `@Hoot compare checkout timeout logs and traces in prod over the last 30 minutes`.

A tool-capable model gets these read-only tools while Datadog is shared with the channel. None needs a monitor ID.

| Tool | Use it for |
| --- | --- |
| `datadog_list_alerting_monitors` | Monitors that are alerting now. Takes no arguments. This is the same summary as `@Hoot datadog`. |
| `datadog_list_monitors` | Browsing up to ten monitors in any state, or finding monitors by name keywords. |
| `datadog_search_logs` | Log metadata matching a phrase. |
| `datadog_search_traces` | Indexed APM spans matching a phrase, or one trace by its hexadecimal trace ID. |
| `datadog_query_metrics` | A summary of one metric, combined across matching series with `avg`, `sum`, `min` or `max`. |

Log, trace and metric tools take a window in minutes ending now, from 1 to 1,440. Service and environment are optional exact tag values and never part of the search text. Search text allows letters, digits, spaces, dots, underscores and hyphens, without Datadog query syntax.

Log and trace searches return metadata for up to ten matches: IDs, timestamps, status, service, span and trace IDs, HTTP status and error kind. A trace search for 16 or more hexadecimal characters looks up that trace ID. Other text is a quoted phrase. Monitor queries, messages, notification lists, tags, raw log bodies and custom attributes stay in Datadog. Metrics return sample counts, latest values and ranges for up to five series. Time windows cover 1–1,440 minutes. Missing results may reflect sampling or tag coverage.

A reviewed TypeScript plugin in [plugins/datadog](https://github.com/pmdroid/hoot/tree/main/plugins/datadog) chooses the search term and reduces each response to these fields. The Rust service keeps the regional site, both keys, the approved endpoints and the read-only methods. It also adds the service and environment tags and sets the time window. Hoot rejects a response with an event or series outside the requested service or environment, as well as errors, timeouts and partial results. The plugin never sees the keys. Saved connections need no changes after an upgrade.

The tool names, descriptions, argument schemas and the short Datadog notes added to the model instructions live in [plugins/datadog/tools.ts](https://github.com/pmdroid/hoot/tree/main/plugins/datadog/tools.ts). Hoot compiles them into the binary, so every server of one release offers the same tools. Each tool binds to a reviewed host operation in `src/agent/datadog.rs`. At every call Hoot checks the arguments against both the schema and its own rules, then checks that Datadog is still connected and shared with the channel. To change a description or constraint, edit `tools.ts`, add matching cases to `packages/sdk/fixtures/tool-cases.json` and run `make check`.

## Upgrade or rotate

Migration 0009 keeps the site and encrypted keys for existing connections. It removes saved monitor and tag restrictions and pauses affected workspaces. Review service account access before reactivating. Service and environment filters now apply per query.

To rotate either key, select **Manage → Rotate credentials**, enter both current keys and repeat verification. To remove the connection, select **Disconnect** and confirm. Revoke unused keys at Datadog.

## Generated Apps screen

The Datadog card and setup screen are declared in [plugins/datadog/setup.ts](https://github.com/pmdroid/hoot/blob/main/plugins/datadog/setup.ts) and drawn by the shared Apps renderer. The screen asks for the Datadog site, the API key and the application key. No monitor ID is asked for. **Test connection** validates the key pair. Saved keys, OAuth grants and channel approvals carry over without reconnecting, because the auth choices keep their existing ids.

Until this Hoot build can run the plugin's setup reads, the generated entry is listed as unavailable and Apps keeps the screen described above. The [parity matrix](https://github.com/pmdroid/hoot/blob/main/packages/sdk/SETUP_PARITY.md) lists what remains before the built-in screen is removed.
