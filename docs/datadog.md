# Datadog setup

Hoot needs a Datadog site, an organization API key and a service account application key. No monitor ID is needed. Everyone eligible in the activated Slack channel can request summaries across the resources the service account can read.

1. In Datadog **Organization Settings**, create a dedicated service account. Give it monitor read access (`monitors_read`) and read permissions for the logs, metrics and indexed APM spans that you want Hoot to query. Restrict the account to data suitable for the channel.
2. Create an organization API key and a [service account application key](https://docs.datadoghq.com/account_management/api-app-keys/). Allow a few seconds for new keys to propagate.
3. In **Apps → Datadog → Connect**, select your [Datadog site](https://docs.datadoghq.com/getting_started/site/) and paste both keys. **Test connection** calls the regional `/api/v2/validate_keys` endpoint. This verifies the key pair. Check individual permissions with known queries after activation.
4. **Save connection** retests and encrypts both keys in PostgreSQL. Review channel access under **Activation**.

## Add to a live channel

Connecting a new source leaves Hoot active. The new connection stays private until an admin selects **Apps → Review channel access** and adds it to the current channel. This starts fresh thread context and expires previous proposals and queued replies. Replacing a shared credential still pauses Hoot. Full activation after a pause shares all sources on the review screen.

## Investigate in Slack

With any chat model, use `@Hoot datadog` to check for alerting monitors. Hoot returns up to ten results and links to Datadog. A tool-capable model can also search monitors by name and query telemetry with optional service and environment filters. Try `@Hoot compare checkout timeout logs and traces in prod over the last 30 minutes`.

Log and trace searches return metadata for up to ten matches. Monitor messages, notification lists and raw log bodies stay in Datadog. Metrics return sample counts, latest values and ranges for up to five series. Time windows cover 1–1,440 minutes. Missing results may reflect sampling or tag coverage.

## Upgrade or rotate

Migration 0009 keeps the site and encrypted keys for existing connections. It removes saved monitor and tag restrictions and pauses affected workspaces. Review service account access before reactivating. Service and environment filters now apply per query.

To rotate either key, select **Manage → Replace**, enter both current keys and repeat verification. To remove the connection, select **Disconnect** and confirm. Revoke unused keys at Datadog.
