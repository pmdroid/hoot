# GitHub setup

Hoot reaches GitHub through GitHub's hosted MCP server as a native MCP
connection. There is no bundled GitHub plugin, GitHub App or GitHub sign-in in
Hoot any more. The connection acts as one shared system account: every read
and every approved write uses that account's token, never the person who
asked.

## Create the system account

1. Create a dedicated GitHub machine account for Hoot and give it access to
   only the repositories Hoot should see.
2. Signed in as that account, create a
   [fine-grained personal access token](https://docs.github.com/en/authentication/keeping-your-account-and-data-secure/managing-your-personal-access-tokens)
   with the organization as resource owner. Select only the needed
   repositories. Grant read-only **Contents**, **Issues**, **Pull requests**
   and, for CI questions, **Actions**. Add write permissions only for the
   writes you plan to approve.
3. Your organization may require approval for fine-grained tokens, and
   Copilot Business or Enterprise organizations must allow MCP servers in
   Copilot. See GitHub's
   [MCP server setup](https://docs.github.com/en/copilot/how-tos/copilot-in-your-ide/customize-copilot/extend-copilot-with-tools-and-context/set-up-the-github-mcp-server).

## Connect

1. In **Apps → Connections → Add connection → MCP server**, choose the
   **GitHub** starter.
2. Pick an endpoint. **GitHub** (`https://api.githubcopilot.com/mcp/`) offers
   every tool the token allows. **GitHub (read-only tools)**
   (`https://api.githubcopilot.com/mcp/readonly`) asks the server to offer
   read tools only. See GitHub's
   [remote server configuration](https://github.com/github/github-mcp-server/blob/main/docs/remote-server.md).
3. Choose **GitHub personal access token**, paste the system account's token
   and save. Hoot stores it encrypted and sends it as the `Authorization`
   header.
4. Allow `api.githubcopilot.com` in workspace network settings if outbound
   traffic is restricted.
5. **Discover tools**, include only the tools the team needs, and mark the
   reads read-only. Every tool left unmarked is an approved write.

## Scope it with a connection policy

The token's repository selection is the main boundary. Add a
[connection policy](https://github.com/pmdroid/hoot/blob/main/docs/native-mcp-policy.md) before **Save tool access** to pin
the organization and repositories, refuse credential files and bound large
results, for example:

```json
{
  "tools": {
    "*": {
      "arguments": [
        { "pointer": "/owner", "one_of": ["your-org"] },
        { "pointer": "/repo", "one_of": ["api", "web"] }
      ]
    },
    "get_file_contents": {
      "arguments": [
        {
          "pointer": "/path",
          "deny": [".env", ".env.*", "*.pem", "*.key", "id_rsa*", "id_ed25519*", ".npmrc", ".netrc", ".git", ".git/*", "*/.git/*"]
        }
      ],
      "result": { "reject_binary": true, "max_text_bytes": 20000 }
    }
  }
}
```

Search tools take a free-text query, so a policy cannot keep a search inside
one repository. Leave search tools out, or rely on the token's repository
selection.

Then enable the connection per channel in **Tools & access**. Writes need the
channel's **Allow approved writes** switch and follow its write policy, as
[Writes](https://github.com/pmdroid/hoot/blob/main/docs/native-mcp-policy.md#writes) describes.

## Coming from the bundled GitHub plugin

Earlier releases bundled a GitHub plugin with a GitHub App installation and
optional user OAuth. Hoot no longer uses either. The `GITHUB_APP_*` and
`GITHUB_CLIENT_*` environment variables are ignored and can be removed, and
the GitHub App's Setup URL and OAuth callback are no longer served. Saved
GitHub App keys and tokens stay in the database untouched. Set up the native
connection above, test it in a staging channel, then uninstall the old GitHub
App from the organization.
