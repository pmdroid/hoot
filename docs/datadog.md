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

A tool-capable model gets these read-only tools while Datadog is shared with the channel. Only `datadog_get_monitor` needs a monitor ID; setup does not.

| Tool | Permission | Use it for |
| --- | --- | --- |
| `datadog_list_alerting_monitors` | `monitors_read` | Monitors that are alerting now. Takes no arguments. This is the same summary as `@Hoot datadog`. |
| `datadog_list_monitors` | `monitors_read` | Browsing up to ten monitors in any state, or finding monitors by name keywords. |
| `datadog_get_monitor` | `monitors_read` | Reading one monitor's type, threshold values, state, priority, alerting groups and group trigger/resolution times. Never returns its query, message, notification handles, creator or free tags; group tags keep only safe service and env values. |
| `datadog_search_logs` | `logs_read_data` | Log metadata matching a phrase. |
| `datadog_search_traces` | `apm_read` | Indexed APM spans matching a phrase, or one trace by its hexadecimal trace ID. |
| `datadog_query_metrics` | `timeseries_query` | A summary of one metric, combined across matching series with `avg`, `sum`, `min` or `max`. |

Live log, trace and metric tools take a window in minutes ending now, from 1 to 1,440. Service and environment are optional exact tag values and never part of the search text. Search text allows letters, digits, spaces, dots, underscores and hyphens, without Datadog query syntax.

Log and trace searches return metadata for up to ten matches: IDs, timestamps, status, service, span and trace IDs, HTTP status and error kind. A trace search for 16 or more hexadecimal characters looks up that trace ID. Other text is a quoted phrase. Monitor queries, messages, notification lists, tags, raw log bodies and custom attributes stay in Datadog. Metrics return sample counts, latest values and ranges for up to five series. Live windows cover 1–1,440 minutes. Missing results may reflect sampling or tag coverage.

The [Datadog plugin](https://github.com/pmdroid/hoot/tree/main/plugins/datadog) declares regional routes in `access.ts`, tool schemas and skills in `tools.ts`, and request plans and summaries in `index.ts`. It applies the requested tags and time window and rejects events or series outside the requested service or environment before limiting the results.

Hoot checks the arguments, channel grant and connection revision. Its HTTP broker selects the approved site, adds both credential headers and limits each response to 256 KiB. Only log and span searches use POST. Both are read-only. The keys stay outside the plugin. This change uses the existing encrypted connection and channel approvals without a migration or reconnection.

## Upgrade or rotate

Migration 0009 keeps the site and encrypted keys for existing connections. It removes saved monitor and tag restrictions and pauses affected workspaces. Review service account access before reactivating. Service and environment filters now apply per query.

To rotate either key, select **Manage → Rotate credentials**, enter both current keys and repeat verification. To remove the connection, select **Disconnect** and confirm. Revoke unused keys at Datadog.

## Hosted MCP pilot

Datadog monitors and alerts use the regional hosted MCP endpoint `https://mcp.<site>/api/unstable/mcp-server/mcp` through the existing `DD-API-KEY` and `DD-APPLICATION-KEY` credential pair. The approved site grant selects the regional `mcp.<site>` origin; tools do not fall back to another region. `search_datadog_monitors` is mapped for `datadog_list_alerting_monitors` (`status:alert`) and `datadog_list_monitors`, with only id, bounded name, state and type projected. Monitor detail, logs, metrics, traces and historical events remain REST until their hosted result projections are exercised against a test site. The hosted endpoint accepts the existing hyphenated key headers (`DD-API-KEY`, `DD-APPLICATION-KEY`); service-account bearer tokens remain a separate credential option. Rollback is a reviewed plugin and approval revert to the existing REST monitor routes with no data migration or key change.

## Generated Apps screen

The Datadog card and setup screen are declared in [plugins/datadog/setup.ts](https://github.com/pmdroid/hoot/blob/main/plugins/datadog/setup.ts) and drawn by the shared Apps renderer. The screen asks for the Datadog site, the API key and the application key. No monitor ID is asked for. **Test connection** validates the key pair. Saved keys, OAuth grants and channel approvals carry over without reconnecting, because the auth choices keep their existing ids.

Until this Hoot build can run the plugin's setup reads, the generated entry is listed as unavailable and Apps keeps the screen described above. The [parity matrix](https://github.com/pmdroid/hoot/blob/main/packages/sdk/SETUP_PARITY.md) lists what remains before the built-in screen is removed.

## Historical investigations

Use the original alert's event time and timezone. Slack delivery and the current clock can be much later. For events, metrics, logs and spans, send `start` and `end` with whole seconds and a UTC designator or explicit numeric offset. Omit `minutes`. Each interval must end by now and cover at most 24 hours. The start is included and the end excluded.

For a checkout alert at 15:30 with offset +05:30, use 10:00 UTC on the incident date. Use `datadog_search_events` with the monitor ID if available. The [event search endpoint](https://docs.datadoghq.com/api/latest/events/search-events/) requires `events_read`. A monitor's current state cannot establish a past transition.

Use `datadog_search_logs_range` and `datadog_search_traces_range` with the same bounds and tags. Compare `datadog_query_metrics_range` for three intervals, for example 09:45–10:00, 10:00–10:15 and 10:15–10:30 UTC. Enter full timestamps such as `2026-03-10T10:00:00Z`. Keep service, environment, metric and aggregation fixed. Check traffic, units and sample counts before comparing. If the recovery interval is still in the future, leave it open in the report.

Coverage separates the requested interval from the first and last observations. These observations do not imply continuous coverage. A successful empty result means no matches in the searchable data. Retention and indexing depend on the account. A warning, a page limit or missing points can leave partial results. Indexed traces may be sampled. Report permission failures separately and never replace historical evidence with current traffic.
