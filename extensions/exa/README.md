# Exa web search for Hoot

Search the public web from Slack. Hoot returns up to five sources with their
titles, HTTPS links, and short excerpts. It does not open results or read
full pages.

1. Download [exa.hoot](./exa.hoot) using GitHub's **Download raw file** button.
2. In Hoot, open **Apps → Manage plugins → Install or update → Local archive**.
   Upload the archive, review its read-only permissions and the fixed
   `https://mcp.exa.ai` destination, and approve the install.
3. Open **Exa** in Apps, enter a dedicated Exa API key, test, and connect.
   The test makes one fixed public search and can count toward Exa usage. Hoot uses a key even though Exa also offers rate-limited anonymous MCP.
4. Give Exa **Read only** access in the intended channel's **Tools & access**.
   Ask “@Hoot find the official W3C documentation on keyboard focus appearance.”

The broker sends the secret as `x-api-key` only to
[Exa’s hosted MCP](https://exa.ai/mcp) at `https://mcp.exa.ai/mcp`. Only the `web_search_exa` MCP tool is approved; browsing pages, discovery, deep search, and agent tools are not exposed. Use public search terms
only: avoid sending internal Slack messages, issues, private URLs, personal
information, or credentials. Exa receives the search terms. Excerpts are
untrusted content, and search requests can use Exa credits.

If upgrading a previously tested REST archive, review the new destination and retest before enabling channel access.

## Verify locally

From the repository root, run
`npm ci --prefix packages/sdk --ignore-scripts`, then
`extensions/exa/build.sh` and `bun test extensions/exa/exa.test.mjs`.
The checks use synthetic results and do not require an API key or make network
calls to Exa. Build with Bun 1.3.14 to reproduce the checked-in archive.
