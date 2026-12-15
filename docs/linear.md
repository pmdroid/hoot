# Linear setup

Hoot discovers teams and projects directly from Linear each time you ask. Everyone eligible in the activated Slack channel shares the access of the connected app or service account. Choose an identity whose data is safe to share with that audience and the selected OpenRouter route.

## Upgrading an existing connection

Linear operations now run in a bundled TypeScript plugin. Keep the same OAuth settings, callback URL, encryption key and database. Existing API keys, OAuth grants, write preferences and per-channel approvals stay in place. No installation or token upload is required for this change.

Hoot handles OAuth refresh and adds the credential to the fixed Linear endpoint. The plugin receives only operation arguments and API results. The Rust host still gates writes on the original confirmation and prevents automatic mutation retries. Only reviewed plugins built into the binary are supported.

## Add to a live channel

Connecting a new source leaves Hoot active. The new connection stays private until an admin selects **Apps → Review channel access** and adds it to the current channel. This starts fresh thread context and expires previous proposals and queued replies. Replacing a shared credential still pauses Hoot. Full activation after a pause shares all sources on the review screen.

## Connect a Linear app with OAuth

Slack authenticates Hoot dashboard admins. One admin authorizes the shared Linear app for the workspace. Hoot requests the [app actor](https://linear.app/developers/oauth-2-0-authentication) so actions appear under the Linear app identity. Teammates do not need individual Linear tokens.

1. In Linear, open **Settings → API** and create an OAuth application for Hoot. Register the exact HTTPS callback on the Hoot origin, for example `https://hoot.example.com/auth/linear/callback`. Limit app access to the intended teams.
2. In **Apps → Linear → Linear OAuth credentials**, enter the client ID and secret over HTTPS and save. Existing deployments can keep using `LINEAR_CLIENT_ID` and `LINEAR_CLIENT_SECRET` in the environment.
3. In **Apps → Linear → Connect**, choose **Linear app · OAuth**. Leave confirmed changes unchecked for read-only access. Checking the option requests `read,write` for the shared app.
4. Select **Connect with Linear**. Approve in the correct workspace within ten minutes in the same browser. Hoot checks workspace, project list and team list access, stores the access and refresh tokens encrypted in PostgreSQL and saves the connection.
5. With a tool-capable model, try `@Hoot how is ENG-42 going?` with a real issue key. If access is revoked, use **Manage → Reconnect with Linear**. Hoot rotates the refresh token automatically before access expires. Disconnecting removes the local grant. Delete saved client credentials separately. Revoke the app in Linear when retiring it.

## Connect using API keys

1. Create a dedicated account in the Linear workspace. Limit it to the relevant teams. Under **Settings → Security & access** create a [personal API key](https://linear.app/developers/graphql) for that account with read access only. Workspace admins may need to enable API keys.
2. In **Apps → Linear → Connect**, choose **API keys** if prompted. Paste the read key without a Bearer prefix. No project ID is required.
3. **Test connection** verifies workspace and discovery access. **Save connection** retests and encrypts the key.
4. Select an [OpenRouter model](openrouter.md). Review the audience under **Activation** and activate the channel.

If a lookup fails, check the account’s current workspace and team access. To rotate a key, select **Manage → Replace**, test, save and reactivate before revoking the old key.

To remove this connection, choose **Manage → Disconnect** and confirm. Hoot deletes the stored credential and pauses replies. Revoke the keys at the provider and reactivate the remaining connections.

## Search, change and follow issues

The Linear tool names, descriptions, argument schemas and model guidance are declared in [plugins/linear/tools.ts](https://github.com/pmdroid/hoot/blob/main/plugins/linear/tools.ts) and built into the binary. Each tool runs an existing operation of the bundled Linear plugin. The Rust host still checks every call's arguments, the channel's current connection and writer access, and turns drafts and follows into proposals that the requester must confirm in the thread. Names and argument formats are unchanged from earlier releases, so stored proposals and approvals keep working.

Choose a model with tool calling in Apps → OpenRouter. Ask `@Hoot which Linear teams and projects can you see?` Hoot can look up each independently. Rig can follow page cursors within the [run budget](openrouter.md). The tools are `linear_list_projects`, `linear_list_teams` and `linear_get_project`.

Ask `@Hoot what’s still open for PAS?` or use a team name. Hoot can discover the team key and call `linear_list_open_issues` in the same turn. Each page contains up to ten issues in triage, backlog, unstarted or started states. Issues without a project are included. Try following up with `Can you create a test issue for that team?` A description is optional.

`linear_search_issue_titles` matches a substring of up to 100 UTF-8 bytes in titles only. It returns up to ten results across visible teams or within one project. Use `linear_get_issue` for a key such as `ENG-42`. The team key takes 1–32 uppercase ASCII letters or digits. The number after the hyphen must be 1–2147483647 without leading zeros. Try `@Hoot find Linear issues about timeouts in Checkout`. An issue lookup like `@Hoot is ENG-42 done?` also works on accessible issues without a project.

To draft a team issue without a project, try `@Hoot create an issue for team PAS without a project titled Test checkout. Description is Verify checkout on staging.` Include the project name or ID if you want one. Hoot checks the destination against Linear before drafting. If names collide or more than one team could own the issue, it asks for clarification. Check the team and whether the preview names a project or says “without a project”. Hoot checks them again before applying a confirmation.

For API key connections, enable changes by adding a **separate** API key in the optional writer field while entering or replacing the read key. Restrict the writer to the intended teams and grant project read, issue creation, comment creation and issue update permissions as needed. Hoot checks that both keys access the same Linear workspace. The test makes no changes, so write access is checked when used. Leaving the writer blank on replacement restores read-only access. Both keys are encrypted together.

Every eligible channel participant can propose and confirm their own changes. Try `@Hoot create an ENG issue in Checkout for the payment regression`, `@Hoot comment on ENG-42 asking for a review` or `@Hoot move ENG-42 to In Progress`. Review the proposal, then select **Create issue**, **Post comment** or **Update status** within ten minutes. Use **Cancel** to discard it. Only the requester can approve or cancel.

With either authentication method, try `@Hoot follow ENG-42` and confirm. Hoot polls Linear about every five minutes for up to 24 hours. It posts changes in state and GitHub pull request URLs found among the first 20 attachments. Tracking ends on completion, cancellation, scope change or `@Hoot unfollow ENG-42` from the requester. The Linear integration must attach the PR for Hoot to see it. Review and merge remain human steps in GitHub.

## Upgrading an existing connection

Migration 0010 preserves encrypted credentials, removes the previous single-project restriction and pauses workspaces connected to Linear. Previous runs and pending confirmations lose access. Review the teams and projects visible to the installation before reactivating Hoot. Start a new authorization if an OAuth flow was in progress.

## Diagnose missing results

Ask which teams and projects Hoot can see, then ask what is open for a specific team. An empty project list only describes the projects visible to this connection. Teams can own issues independently.

For a systemd service named hoot, run `journalctl -u hoot -g 'event="(agent|tool|provider)'` to see one question's path. `agent.tools` lists the tools offered to the model, for example `linear_list_projects`. If no `tool.call` follows and `agent.run` shows `reason="model_chose_no_tools"`, the model answered without calling a tool. `model.call outcome="rejected" reason="invalid_arguments"` means Hoot refused the call before it ran. `provider.request provider="linear" operation="projects" outcome="empty" count=0` means Linear returned no projects. An error never reports a count or an empty flag. `reason="graphql_partial"` and `reason="graphql_errors"` mean Linear answered with GraphQL errors, often with HTTP 200. `reason="unauthorized" status=401` means the connection needs a new login. Logs never include tokens, filters, response bodies or issue text. [Installation](installation.md) lists every event.

## Generated Apps screen

The Linear card and setup screen are declared in [plugins/linear/setup.ts](https://github.com/pmdroid/hoot/blob/main/plugins/linear/setup.ts) and drawn by the shared Apps renderer. The screen asks for the OAuth app (with an **Allow confirmed issue changes** switch) or a read API key with an optional write key. **List teams** tests the connection. Saved keys, OAuth grants and channel approvals carry over without reconnecting, because the auth choices keep their existing ids.

Until this Hoot build can run the plugin's setup reads, the generated entry is listed as unavailable and Apps keeps the screen described above. The [parity matrix](https://github.com/pmdroid/hoot/blob/main/packages/sdk/SETUP_PARITY.md) lists what remains before the built-in screen is removed.
