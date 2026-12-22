# Linear setup

Linear is a native MCP connection to Linear's hosted MCP server. Hoot no longer bundles a Linear plugin. Issue lookups, searches, new issues, comments and status changes all go through that connection and run as one shared system account, so Linear shows the account's name on everything it creates or changes.

The one exception is the personal Paws handoff below, where Linear must record the person who asked.

## Connect the system account

1. In Linear, create or choose a bot or service user that has access to only the teams Hoot should see. Create a personal API key for it under **Settings → Security & access**. Give the key the narrowest permissions and teams Linear offers.
2. In Hoot, open **Apps → Connections**, choose **Add MCP server** and pick the **Linear** starter.
3. Keep the endpoint `https://mcp.linear.app/mcp`, choose **Linear API key** and paste the key. Hoot sends it as `Authorization: Bearer <key>`, which Linear's MCP server accepts directly ([Linear MCP documentation](https://linear.app/docs/mcp)). For a connection that must never write, replace the endpoint with `https://mcp.linear.app/mcp/readonly`.
4. Discover the tools, include the ones the channel needs and mark the reads. Every tool that is not marked read-only is a write.
5. Share the connection with a channel in **Apps → Review channel access**. Writes are offered only where the channel's native grant has **Allow approved writes** turned on.

The **OAuth** choice on the starter signs in as whoever completes the browser consent. Use it only with the system account's own Linear login, because everyone in the channel then acts through that account.

## Scope it with a connection policy

A key's Linear permissions are the hard limit. To narrow what Hoot may ask for within them, paste a connection policy before **Save tool access**. The [native MCP policy guide](https://github.com/pmdroid/hoot/blob/main/docs/native-mcp-policy.md) describes every rule. Tool names and argument names come from discovery, so check them there before you write the policy. For example, to keep calls that name a team on one team and cap large results:

```json
{
  "tools": {
    "*": {
      "arguments": [{ "pointer": "/team", "one_of": ["ENG"] }],
      "result": { "reject_binary": true, "max_text_bytes": 20000 }
    }
  }
}
```

An argument rule passes when the pointer matches nothing, so add `"required": true` for tools that must always name the team.

## Confirmation

Native MCP writes follow the channel's write policy in **Channel actions**. When no write policy has been saved, writes run without a confirmation card. Save a write policy before you turn on writes if each new issue, comment or status change should be confirmed in the thread.

## Personal handoff to Paws

When someone asks Hoot to have Paws implement a change, Hoot offers a host tool, `linear_delegate_to_paws`. It creates one Linear issue as the requester's own linked Linear account in an administrator-configured team and project, and delegates it to the Paws agent. It never uses the shared system account. The tool appears only in the configured channel, for a person's own request, and follows that channel's write policy under the key `linear/delegate_to_paws`. Setup and checks are in [Personal Linear handoff staging](https://github.com/pmdroid/hoot/blob/main/docs/personal-linear-handoff-staging.md).

## Upgrading from the bundled plugin

The bundled Linear plugin and its tools (`linear_get_issue`, `linear_create_issue` and the rest) are gone. Saved Linear keys, OAuth grants and channel approvals stay in the database unread; Hoot does not copy them into a native connection. Create the native connection above and share it with each channel again. Pending Linear proposals from the plugin can no longer be confirmed.
