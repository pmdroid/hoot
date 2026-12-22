# Replacing bundled tool providers with native MCP

Use **Apps → Connections → MCP server** when an integration only provides
tools. A starter adds configuration and branding; it does not grant access.
Use plugins for behavior beyond a tool catalog, such as Paws signed webhook
notifications, cloud-agent lifecycle, or archives with their own setup and
workers. Do not build another provider-specific HTTP transport for a new
hosted tool server.

This is a cutover checklist, not a claim that native MCP replaces the current
bundles. The [hosted MCP smoke test](try-hosted-mcp.md) describes the currently
supported path. Do not remove a bundle or change an existing connection's
credential scope until its replacement has passed the checks below.

## Verify provider workflows in staging

| Provider | Prove before retiring the bundle |
| --- | --- |
| GitHub | List scoped repositories, search code, read bounded text at a pinned commit, inspect PRs and reviews, and follow commits/compare/checks. Confirm the hosted endpoint accepts the configured installation token, or use separately authorized user OAuth with the same repository scope. Test secret and binary file rejection. |
| Linear | Resolve visible teams and projects, create/update issues as the connection's shared account (assign-to-agent runs as the actual requester through the host `linear_delegate_to_paws` tool). The plugin's private clarification picker has no native equivalent; check that the model asks in the thread instead. In a test project, delegate to the installed Paws agent without changing human ownership; confirm the webhook matches the same Linear issue and reaches only the original requester. Issue creation alone does not prove delegation. |
| Sentry | Query bounded issue/event ranges for the allowed project and environment, inspect a matched stack trace, and verify releases. Check that a tool request cannot widen project scope or return unsupported raw fields. |
| Datadog | Discover tools in the configured region and exercise monitors, logs, traces, metrics, and the required incident history. Check limits and redaction against synthetic telemetry. Do not enable a general code-execution tool as a substitute for a missing telemetry query. |

Express the provider safety checks that a bundle enforces in code, such as
repository pinning, secret-path and binary rejection, project/environment
pinning and log redaction, as a [native MCP connection policy](native-mcp-policy.md)
on the approval, then test each denial. Argument rules cover reads and writes.

## Identity: system accounts by default

A native connection acts as its own shared account: the header credential
an administrator saved, or no credential for a keyless server. Reads and
writes both run as that account, so create and update operations appear as
the connection's bot or service user, not as the person who asked. Channel
grants, and so native writes, cover only shared header or keyless
connections; a write never uses a personal sign-in and never falls back
between a person and the shared account. Scope the shared credential to what
the channel may change.

Approved writes run only where the channel's native grant for that
connection has writes turned on, and only through the same confirmation card
plugin writes use. Each native write asks the requester to confirm by default;
a write runs without asking only where the channel's saved write policy lists
that tool as an exception (see [Writes](native-mcp-policy.md#writes)).

A channel can share several connections at once, for example one for GitHub,
one for Sentry and one for Linear. Each is shared, switched to writes and
removed on its own, and each call uses only its own connection's credential.
Move one provider at a time and leave the channel's other grants alone.

The exception is acting as the requester. Today that is the path where a
person delegates a Linear issue to the Paws agent, which must happen as that
person. It is a host tool, `linear_delegate_to_paws`, that writes only with
the requester's personal Linear grant to an administrator-configured
destination; see [Linear](linear.md). Don't move it to a native connection.

Use the provider's documented catalog as a starting point, not proof a
particular account or credential exposes a tool:
[GitHub](https://github.com/github/github-mcp-server/blob/main/docs/server-configuration.md),
[Linear](https://linear.app/docs/mcp),
[Sentry](https://github.com/getsentry/toolkit/blob/main/packages/mcp-core/README.md),
[Datadog](https://docs.datadoghq.com/mcp_server/tools/).
Record tools and schemas actually returned in staging and flag operations with
no equivalent. Confirm which missing workflows can be dropped before deleting
their implementation.

## Preserve access and behavior during cutover

1. Bind reviewed tool schemas, channel shares, approved endpoint, and the
   current connection revision. Resolve personal OAuth server-side from the
   Slack requester's current verified identity; no shared credential fallback.
   Keep personal results, sources and retained evidence private to that requester
   unless a separate policy verifies the entire intended audience. Verify scope
   and revocation before dispatch and before delivery. Changing a
   server, scope, or auth mode requires renewed review, not inherited grants.
2. Writes go through the existing channel policy and durable approval path.
   Unknown tools are unavailable, not read-only. Approval binds the
   operation, exact arguments, requester, connection and scope. An uncertain
   write is not success; verify it before retrying. Turn on a channel's
   writes only after the staged write and denial tests pass.
3. Move workflows such as Paws issue preparation and GitHub PR review to
   reviewed skills bound to the native connection's actual approved tools.
   Keep the Paws webhook plugin notifications-only. Test the full round trip
   with a fresh synthetic issue; existing webhook bindings and issue receipts
   are not reusable as evidence for a new connection.
4. Inventory existing shared connections, channel grants, personal links and
   pending work. Connect and review the replacement in staging first, then
   move one workspace at a time. Reauthorize when the OAuth app, audience or
   resource changes; never copy a token to a different server. Pause or finish
   pending work under its original identity before switching. Verify revocation
   and rollback before disabling the legacy source, and do not expose both
   sources to the same channel as an automatic fallback.
5. After staged positive and denied tests pass, retire the corresponding
   bundled TypeScript, transport operations, approval and upgrade entries,
   setup instructions and fixtures. Keep the generic MCP runtime, approval
   policy, environment restrictions and custom plugin path. Leave historical
   migrations intact; any production data removal is a separate operation.

Synthetic tests cover Hoot behavior. Advance a provider only after a staging
test against its real hosted endpoint also passes with approved credentials
and non-sensitive test data.
