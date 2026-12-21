# Try a hosted MCP server in Hoot

Use a staging workspace and a channel without sensitive data. A starter is a
preset for a standard hosted MCP connection, not a plugin archive or a grant.

1. In **Apps → Connections → Add connection → MCP server**, pick a starter or
   enter a custom Streamable HTTP URL. For a first smoke test, choose
   **Exa → No authentication**. See [Exa’s setup guide](https://exa.ai/mcp) for
   keyless rate limits and the optional `x-api-key` header.
2. Save and choose **Discover tools**. Review the actual list. For the Exa smoke
   test, select only `web_search_exa`, explicitly mark it read-only, and confirm.
   Do not include paid or state-changing tools.
3. Open **Tools & access → Hosted MCP reads** in the test channel and enable the
   reviewed connection. If outbound traffic is restricted, an admin can select
   the saved server’s origin in workspace network settings, then allow it in
   the channel if needed. Saving and enabling the connection do not change
   network rules automatically.
4. In Slack, ask Hoot: “Use Exa to find the public W3C guide to keyboard focus
   appearance.” Check that the reviewed tool ran. Then disable it and repeat:
   Hoot should no longer be able to call this connection from that channel.

Other starters use the same steps when their hosted read tools accept a shared
API key/header or keyless access. Use a staging credential and review one
harmless read first. OAuth can connect and preview; this rollout does not
execute with personal OAuth or enable writes. It does not replace the existing
Linear, Sentry, or Datadog integrations. GitHub has no bundled integration any
more; see [GitHub setup](github.md).

For current bundles, see the [native MCP cutover checklist](native-mcp-cutover.md)
before moving an existing workspace or removing a bundle.

Synthetic CI verifies Hoot’s transport, not your provider account, DNS, or
deployment.
