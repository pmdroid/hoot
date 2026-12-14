# Datadog setup

Hoot can read the name and current overall state of one approved monitor. These fields are shared with OpenRouter and may appear in Slack. Monitor messages, notifications and raw log bodies stay in Datadog.

1. Open **Organization Settings** in Datadog. Create a dedicated service account with monitor read access. Create an organization API key and a [service account application key](https://docs.datadoghq.com/account_management/api-app-keys/) restricted to `monitors_read`. Allow a few seconds for new keys to propagate.
2. Find the [Datadog site](https://docs.datadoghq.com/getting_started/site/) for the organization. Open the monitor and copy the numeric ID after `/monitors/` in the URL.
3. Open **Apps → Datadog → Connect** in Hoot. Enter both keys, select the site and enter the monitor ID. **Test connection** checks the monitor. **Save connection** repeats the check and stores both keys encrypted in PostgreSQL.
4. Select an [OpenRouter model](openrouter.md). Saving pauses Hoot. Review the approved channel and monitor under **Activation**, reactivate and use `@Hoot datadog` with any model. With tool calls enabled, ask `@Hoot what is the Datadog monitor status?`

If verification fails, confirm both keys belong to the same organization, the site is correct and the service account can view the monitor. To rotate either key, use **Manage → Replace**, enter both current keys, test, save and reactivate.

To remove this connection, choose **Manage → Disconnect** and confirm. Hoot deletes the stored credential and pauses replies. Revoke the keys at the provider and reactivate the remaining connections.

## Investigate a service

For a tool-capable model, use **Monitor ID** in the form `12345678/checkout/prod`. The two additional fields pin the service and environment tags. Use letters, digits, periods, underscores or hyphens. A plain monitor ID enables only the direct monitor check.

Grant read access for the operations you need, including log data, metric timeseries queries and indexed APM spans. The connection test checks the selected monitor. Verify each optional operation with a known event after activation. Try `@Hoot list monitors and compare timeout logs with traces over the last 30 minutes` or `@Hoot query avg system.cpu.user over 15 minutes`.

Hoot requests up to ten tagged monitors or ten matching log or span records. It shares metadata such as timestamps, IDs and status. Trace searches can use a trace ID. Metrics return sample counts, latest values and ranges for up to five series. Time windows cover 1–1,440 minutes. Missing results may reflect sampling or tag coverage.
