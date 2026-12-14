# Linear setup

Hoot discovers teams and projects directly from Linear each time you ask. Everyone eligible in the activated Slack channel shares the access of the connected app or service account. Choose an identity whose data is safe to share with that audience and the selected OpenRouter route.

## Connect a Linear app with OAuth

Slack authenticates Hoot dashboard admins. One admin authorizes the shared Linear app for the workspace. Hoot requests the [app actor](https://linear.app/developers/oauth-2-0-authentication) so actions appear under the Linear app identity. Teammates do not need individual Linear tokens.

1. In Linear, open **Settings → API** and create an OAuth application for Hoot. Register the exact HTTPS callback on the Hoot origin, for example `https://hoot.example.com/auth/linear/callback`. Limit app access to the intended teams.
2. Set `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` in the Hoot runtime environment. Restart Hoot after changing these values. Keep the client secret out of Slack and the browser.
3. In **Apps → Linear → Connect**, choose **Linear app · OAuth**. Leave confirmed changes unchecked for read-only access. Checking the option requests `read,write` for the shared app.
4. Select **Connect with Linear**. Approve in the correct workspace within ten minutes in the same browser. Hoot checks workspace, project list and team list access, stores the access and refresh tokens encrypted in PostgreSQL and pauses replies. Review **Activation** and reactivate.
5. Try `@Hoot linear ENG-42` with a real project issue. If access is revoked, use **Manage → Reconnect with Linear**. Hoot rotates the refresh token automatically before access expires. Disconnecting erases the local credentials. Revoke the app in Linear when retiring it.

## Connect using API keys

1. Create a dedicated account in the Linear workspace. Limit it to the relevant teams. Under **Settings → Security & access** create a [personal API key](https://linear.app/developers/graphql) for that account with read access only. Workspace admins may need to enable API keys.
2. In **Apps → Linear → Connect**, choose **API keys** if prompted. Paste the read key without a Bearer prefix. No project ID is required.
3. **Test connection** verifies workspace and discovery access. **Save connection** retests, encrypts the key and pauses Hoot.
4. Select an [OpenRouter model](openrouter.md). Review the audience under **Activation** and activate the channel.

If a lookup fails, check the account’s current workspace and team access. To rotate a key, select **Manage → Replace**, test, save and reactivate before revoking the old key.

To remove this connection, choose **Manage → Disconnect** and confirm. Hoot deletes the stored credential and pauses replies. Revoke the keys at the provider and reactivate the remaining connections.

## Search, change and follow issues

Use `@Hoot linear projects` or `@Hoot linear teams` with any chat model. These commands show one page of up to 20 projects or 30 teams. Append a name filter such as `@Hoot linear projects checkout` to narrow results. Lists exclude archived entries by default.

With tool calling enabled, ask `@Hoot which Linear projects can you access?` or `@Hoot show me the status and teams for Checkout`. Rig can follow the next page cursor within its six-call budget. The tools are `linear_list_projects`, `linear_list_teams` and `linear_get_project`.

Search up to ten matching issue titles across all accessible projects or a specific project. Try `@Hoot find Linear issues about timeouts in Checkout`. A direct lookup like `@Hoot linear ENG-42` also works on accessible issues without a project.

When creating an issue, specify the project and team if known. Hoot checks the destination against Linear before drafting. If names collide or more than one team could own the issue, it asks for clarification. Review the project name, ID and team in the preview. Hoot checks them again before applying a confirmation.

For API key connections, enable changes by adding a **separate** API key in the optional writer field while entering or replacing the read key. Restrict the writer to the intended teams and grant project read, issue creation, comment creation and issue update permissions as needed. Hoot checks that both keys access the same Linear workspace. The test makes no changes, so write access is checked when used. Leaving the writer blank on replacement restores read-only access. Both keys are encrypted together.

Every eligible channel participant can propose and confirm their own changes. Try `@Hoot create an ENG issue in Checkout for the payment regression`, `@Hoot comment on ENG-42 asking for a review` or `@Hoot move ENG-42 to In Progress`. Review the exact proposal before replying with `@Hoot confirm <id>` within ten minutes in the same thread. Use `@Hoot cancel <id>` to discard it.

With either authentication method, try `@Hoot follow ENG-42` and confirm. Hoot polls Linear about every five minutes for up to 24 hours. It posts changes in state and GitHub pull request URLs found among the first 20 attachments. Tracking ends on completion, cancellation, scope change or `@Hoot unfollow ENG-42` from the requester. The Linear integration must attach the PR for Hoot to see it. Review and merge remain human steps in GitHub.

## Upgrading an existing connection

Migration 0010 preserves encrypted credentials, removes the previous single-project restriction and pauses workspaces connected to Linear. Previous runs and pending confirmations lose access. Review the teams and projects visible to the installation before reactivating Hoot. Start a new authorization if an OAuth flow was in progress.
