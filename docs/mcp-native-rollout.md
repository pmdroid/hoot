# Move hosted MCP workflows off app-specific wrappers

For new MCP-only integrations, add the server URL under **Connections → Add
connection → MCP server**. There is no archive to install for Exa. The directory
does not carry credentials or authorize tool calls; follow the
[staging smoke test](try-hosted-mcp.md#try-a-hosted-mcp-server-in-hoot).

Hoot can run explicitly reviewed read tools from one keyless or shared-header
connection per channel. OAuth connections can discover tools but cannot
execute them here yet. Writes and requester-owned Linear delegation stay on
their existing paths. Do not copy saved credentials or move channel grants
automatically.

An integration is **MCP-only** if all of its user-visible operations work over
the declared remote MCP connection and the native route preserves its
credential, workspace or resource boundaries, result limits, access decisions,
and any approval or citation behavior that users depend on. The presence of
MCP on some operations is not enough. A matching remote tool name is not proof
of equivalent behavior.

## What stays in place

| Integration | Current path                                                                                                                                                                                                                                                                                                                                                                                                                                                               | Parity check before retiring a wrapper                                                                                                                                                                                                                                                                                                                                                                   |
| ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Linear      | Four hosted read operations use the readonly endpoint. GraphQL still owns scoped lookup, search, write previews and mutations. Hoot's existing workspace authorization and requester-sensitive issue handoff are not the same as a generic API key or OAuth session. [Access](../plugins/linear/access.ts), [tools](../plugins/linear/tools.ts).                                                                                                                           | In an isolated fixture with two teams and two projects, assert that the same permitted targets appear, the requester-only picker resumes the original run, and selecting a team/project does not itself approve a write. Verify create, comment, and status use the intended identity and fail on an unauthorized target.                                                                                |
| GitHub      | Retired. The bundled plugin, its GitHub App installation token exchange and its user OAuth path were removed. GitHub uses the native starter as a shared system account; see [GitHub setup](github.md).                                                                                                                                                                                                                                                                    | Before relying on the native connection, pin owner and repository in the connection policy and confirm a call to another repository is denied before dispatch. Confirm secret-path and binary rejection and bounded output. CI annotations, commit comparison and deployments have no hosted MCP tool.                                                                                                   |
| Sentry      | Hosted MCP discovers organizations and projects using `Sentry-Bearer`. REST still resolves environments and reads filtered issues, events, stack traces, releases, and deploys. The channel may share one project and environment, not the full credential. [Access](../plugins/sentry/access.ts), [setup scope](../plugins/sentry/setup.ts).                                                                                                                              | With two projects and two environments, verify the fixed channel sees only its configured project/environment across issue details, events, and stack traces, including citations. Deny requests outside the configured scope before dispatch.                                                                                                                                                           |
| Datadog     | The bundled regional MCP operation searches monitors through the older hosted route; regional REST covers validation, monitor details, metrics, events, logs, and traces. Its service account uses two keys. The native preset uses the official site-specific `/v1/mcp` endpoint and doesn't request optional toolsets. [Access](../plugins/datadog/access.ts), [setup](../plugins/datadog/setup.ts), [official MCP setup](https://docs.datadoghq.com/mcp_server/setup/). | With separate US1 and EU1 fixtures, prove the selected region and both credentials can't cross sites, and verify monitor, bounded-time log/metric/trace behavior, output limits, and denials outside the channel grant. Missing tools in the default catalog are a parity gap, not an implicit fallback.                                                                                                 |
| Exa         | The native Exa starter is the path for new MCP-only connections. The separate archive draft was closed without merging. Its dedicated citation/excerpt projector is not an inherent feature of native MCP. [Official Exa setup](https://exa.ai/mcp).                                                                                                                                                                                                                                  | In a synthetic native connection, require one metadata-only connection test, two discovered read tools, and a tool call through a current exact catalog approval plus a live channel grant. The key must only go to the reviewed Exa endpoint. Verify that revoking the grant prevents the next call. Do not claim curated citation parity unless evidence receipts and rendering are tested separately. |

The mixed-transport assertions in `ui/tests/mcp-migration-parity.spec.ts` pin
the current source boundaries. They do not prove the live provider or migration
parity cases in the table.

## Order of operations

1. Start with native discovery and review. Catalog preview alone does not make a tool callable.
   Review the exact tool schema, then share the read connection with a test
   channel. For Datadog, start with a dedicated least-privilege read connection
   for one exact regional site. Compare a monitor search before moving telemetry
   workflows; keep the original connector until project and site access match.
2. Use only a fresh test connection for the parity fixtures. Keep the named
   bundled tools, installed credentials, note-link rules, and active grants
   unchanged while collecting evidence. No automatic switch or second use of
   a credential via a different connection.
3. Move an individual opt-in workflow only once native execution preserves
   its scope and effects. Keep a working rollback until the replacement is
   verified. Leave any mixed integration in place for its remaining curated
   functionality.
