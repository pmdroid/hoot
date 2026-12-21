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

## Discover the Exa catalog

In **Apps → Exa → MCP tool catalog**, choose **Discover tools** after connecting.
Hoot lists what the official server at `https://mcp.exa.ai/mcp` returns for that
credential, not a list baked into this archive. Hoot sends the key as
`x-api-key` only to that fixed endpoint. This plugin does not opt in to
additional tool sets through Exa’s URL parameters.

Catalog discovery itself grants no access. Review tools before approving the
catalog. A server’s read-only hint is not an access decision, and billable agent
starts must not be marked read-only. Using additional catalog tools requires
host support for the reviewed MCP read pilot and an authorized channel that
explicitly enables it. Hoot searches that catalog when needed rather than
sending every tool definition with every model request.

The built-in Public web search skill still calls only `web_search_exa`, keeps
results bounded, and produces host-checked citations. No other discovered tool
inherits that citation behavior. Use only public search terms and public URLs:
never send internal Slack messages, issue content, private URLs, personal
information, or credentials. Exa receives the arguments, results are untrusted
content, and requests can use Exa credits. See
[Exa's hosted MCP setup](https://exa.ai/docs/get-started/exa-mcp).

If upgrading a previously tested REST archive, review the new destination and retest before enabling channel access.

## Verify locally

From the repository root, run
`npm ci --prefix packages/sdk --ignore-scripts`, then
`extensions/exa/build.sh` and `bun test extensions/exa/exa.test.mjs`.
The checks use synthetic results and do not require an API key or make network
calls to Exa. Build with Bun 1.3.14 to reproduce the checked-in archive.
