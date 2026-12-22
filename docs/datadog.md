# Datadog setup

Hoot connects to Datadog's [hosted MCP server](https://docs.datadoghq.com/mcp_server/setup/) as a native MCP connection. Hoot no longer bundles a Datadog plugin. An admin sets up one shared connection for the workspace, and Hoot reads Datadog as that account, never as the person who asked.

## Connect

1. In Datadog **Organization Settings**, create a dedicated service account. Give it read access only to the monitors, logs, metrics and APM data that suit the channels it will serve. Keep it out of roles that can edit monitors, dashboards or notebooks unless you want Hoot to propose those changes.
2. Create a service access token for that account, scoped as narrowly as Datadog allows. A personal access token also works, but it acts as that person.
3. In **Apps → Connections**, add the **Datadog** starter and pick your [Datadog site](https://docs.datadoghq.com/getting_started/site/): US1, US3, US5, EU1, AP1, AP2 or UK1. Each site has its own endpoint, `https://mcp.<site>/v1/mcp`. The US1-FED and US2-FED sites have no hosted MCP server.
4. Choose how Hoot signs in:
   - **Personal or service access token**, sent as `Authorization: Bearer <token>`. Use this for a shared service account.
   - **OAuth**, which Datadog recommends for people. A Datadog admin may need to allow-list the Hoot redirect URL.
   - **API and application keys (legacy)**, sent as the `dd-api-key` and `dd-application-key` headers. Datadog discourages these for new connections.
5. Discover the tools, include the reads you want and mark them as reads, then **Save tool access**. Review channel access under **Activation**.

The endpoint serves Datadog's `core` toolset by default. Add `?toolsets=` to the endpoint URL only for the toolsets you need, as the [Datadog tool list](https://docs.datadoghq.com/mcp_server/tools/) describes. The core toolset also has write tools for notebooks and dashboards and a code runner. Leave those out of the approval, or keep them behind the channel's write switch, which asks the requester to confirm each write.

## Scope it with a connection policy

The bundled plugin pinned each read to one site, service and environment, and dropped log bodies and monitor queries. A native connection does this with a [connection policy](https://github.com/pmdroid/hoot/blob/main/docs/native-mcp-policy.md) saved with the approval. Check each tool's discovered input schema first, and pin only arguments the tool really has. Datadog's tools take free-form query text, so a policy cannot prove that a query stays inside one service. Keep the service account itself narrow.

For example, cap every read and refuse binary content:

```json
{ "tools": { "*": { "result": { "max_text_bytes": 16000, "reject_binary": true } } } }
```

Test each rule against a staging Datadog organization before you share the connection with a channel.

## Upgrade from the bundled plugin

Older installations keep their saved Datadog site, the encrypted API and application keys, and the channel grants in the database. Hoot no longer uses them, and the `@Hoot datadog` command and the old Datadog tools are gone. Connect the native server as described above, then revoke the old keys at Datadog once nothing else uses them.
