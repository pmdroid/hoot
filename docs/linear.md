# Linear setup

Hoot can read the title and workflow state of a specific issue in one approved project. The issue title is shared with OpenRouter and may appear in the Slack thread. Choose a project suitable for everyone who can read the channel.

## Connect a Linear app with OAuth

Slack authenticates Hoot dashboard admins. One admin authorizes the shared Linear app for the workspace. Hoot requests the [app actor](https://linear.app/developers/oauth-2-0-authentication) so actions appear under the Linear app identity. Teammates do not need individual Linear tokens.

1. In Linear, open **Settings → API** and create an OAuth application for Hoot. Register the exact HTTPS callback on the Hoot origin, for example `https://hoot.example.com/auth/linear/callback`. Limit app access to the intended teams.
2. Set `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` in the Hoot runtime environment. Restart Hoot after changing these values. Keep the client secret out of Slack and the browser.
3. Open the project in Linear and copy its model UUID from the command menu. In Hoot open **Apps → Linear → Connect**, choose **Linear app · OAuth** and enter the UUID. Leave confirmed changes unchecked for read-only access. Checking the option requests `read,write` for the shared app.
4. Select **Connect with Linear**. Approve in the correct workspace within ten minutes in the same browser. Hoot verifies project access, stores the access and refresh tokens encrypted in PostgreSQL and pauses replies. Review **Activation** and reactivate.
5. Try `@Hoot linear ENG-42` with a real project issue. If access is revoked, use **Manage → Reconnect with Linear**. Hoot rotates the refresh token automatically before access expires. Disconnecting erases the local credentials. Revoke the app in Linear when retiring it.

## Connect using API keys

1. Create a dedicated account in the Linear workspace. Limit it to the relevant teams. Under **Settings → Security & access** create a [personal API key](https://linear.app/developers/graphql) for that account with read access only. Workspace admins may need to enable API keys.
2. Open the project in Linear. Use the command menu to copy its model UUID. Use the full UUID, not the short slug from the browser URL.
3. In Hoot, open **Apps → Linear → Connect**. Paste the API key without a Bearer prefix and enter the project UUID. **Test connection** verifies the exact project. **Save connection** retests, encrypts the key and pauses Hoot.
4. Select an [OpenRouter model](openrouter.md). Review the audience under **Activation** and activate the channel. Use `@Hoot linear ENG-42` with any model. With tool calls enabled, try `@Hoot what is the status of ENG-42 in Linear?` using a real issue key from that project.

If a lookup fails, check the current project and the account's team access. Issues outside the project, unassigned issues and unknown keys return the same unavailable result. To rotate a key, select **Manage → Replace**, test, save and reactivate before revoking the old key.

To remove this connection, choose **Manage → Disconnect** and confirm. Hoot deletes the stored credential and pauses replies. Revoke the keys at the provider and reactivate the remaining connections.

## Search, change and follow issues

Tool-capable models can list the connected project and its team keys, search up to ten issues by title and read individual issue states. Try `@Hoot find Linear issues about timeouts`.

For API key connections, enable changes by adding a **separate** API key in the optional writer field while entering or replacing the read key. Restrict the writer to the intended teams and grant project read, issue creation, comment creation and issue update permissions as needed. Hoot verifies project visibility with both keys. The test makes no changes, so write access is checked when used. Leaving the writer blank on replacement restores read-only access. Both keys are encrypted together.

Every eligible channel participant can propose and confirm their own changes. Try `@Hoot create an ENG issue for the checkout regression`, `@Hoot comment on ENG-42 asking for a review` or `@Hoot move ENG-42 to In Progress`. Review the exact proposal before replying with `@Hoot confirm <id>` within ten minutes in the same thread. Use `@Hoot cancel <id>` to discard it.

With either authentication method, try `@Hoot follow ENG-42` and confirm. Hoot polls Linear about every five minutes for up to 24 hours. It posts changes in state and GitHub pull request URLs found among the first 20 attachments. Tracking ends on completion, cancellation, scope change or `@Hoot unfollow ENG-42` from the requester. The Linear integration must attach the PR for Hoot to see it. Review and merge remain human steps in GitHub.
