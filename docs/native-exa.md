# Connect Exa through Hoot Apps

Use the native Exa starter if you want to search the public web from Hoot.
It connects to [Exa's hosted MCP server](https://exa.ai/mcp); no `.hoot` archive,
provider wrapper, or `mcp-remote` process is needed.

1. Open **Apps** and add the **Exa** starter. Verify that it shows
   `https://mcp.exa.ai/mcp` and **Header credentials** with `x-api-key`.
   Enter a dedicated Exa API key there. Don't paste it into Slack, a tool input,
   or the endpoint URL. Saving does not test the key or grant access.
2. On the saved connection, choose **Discover tools**. Review the tool names and
   input schemas that Exa actually returns for that key. The directory is not a
   list of guaranteed tools; provider accounts and server settings can differ.
3. Approve the inventory you want to allow. For a first rollout, mark
   `web_search_exa` as read only if it is advertised. Only mark
   `web_fetch_exa` as read if you intend to let the channel fetch public pages.
   Leave research-job starters and other billable or mutating operations unmarked.
   A server's read-only hint is not permission.
4. Enable that reviewed connection's reads under **Tools & access** for a
   dedicated channel. The pilot allows one reviewed native connection per
   channel. Explicitly disabling it or revoking approval stops later use.
   Existing workspace and channel network rules still apply. Native destinations
   are not added to the network picker by this pilot. Use an isolated test
   workspace whose existing policy permits this origin; do not relax production
   network restrictions to try the pilot.

Keep queries public: remove names, private URLs, internal issue details and
private Slack content before sending them to Exa. Requests can consume credits.
Hoot's agent retrieves relevant approved tool definitions on demand; it does not
receive the entire Exa catalog on every turn. Native reads return bounded
provider text. They don't inherit the citation formatting of the held Exa
archive, and this path does not execute writes or research jobs.

Try a synthetic public query, such as “Find the W3C guidance on keyboard focus
appearance.” Confirm that the question ran in the intended channel with the
expected tool before broader rollout.

## Verify without an Exa key

Run against a disposable PostgreSQL database:

```sh
cargo test --locked --all-features --lib -- --ignored native_exa_discovers_reviews_and_calls_only_channel_approved_reads
```

The test uses a local synthetic MCP peer. It checks the actual settings and
channel grant APIs, model-facing Rig tool definitions, the guarded search and
fetch request on their reviewed MCP session, and revocation. It does not contact
Exa or prove the capabilities enabled for your live account.
