# Linear setup

Hoot can read the title and workflow state of a specific issue in one approved project. The issue title is shared with OpenRouter and may appear in the Slack thread. Choose a project suitable for everyone who can read the channel.

1. Create a dedicated account in the Linear workspace. Limit it to the relevant teams. Under **Settings → Security & access** create a [personal API key](https://linear.app/developers/graphql) for that account with read access only. Workspace admins may need to enable API keys.
2. Open the project in Linear. Use the command menu to copy its model UUID. Use the full UUID, not the short slug from the browser URL.
3. In Hoot, open **Apps → Linear → Connect**. Paste the API key without a Bearer prefix and enter the project UUID. **Test connection** verifies the exact project. **Save connection** retests, encrypts the key and pauses Hoot.
4. Select an [OpenRouter model](openrouter.md). Review the audience under **Activation** and activate the channel. Use `@Hoot linear ENG-42` with any model. With tool calls enabled, try `@Hoot what is the status of ENG-42 in Linear?` using a real issue key from that project.

If a lookup fails, check the current project and the account's team access. Issues outside the project, unassigned issues and unknown keys return the same unavailable result. Hoot cannot create or edit issues. To rotate a key, select **Manage → Replace**, test, save and reactivate before revoking the old key.

To remove this connection, choose **Manage → Disconnect** and confirm. Hoot deletes the stored credential and pauses replies. Revoke the keys at the provider and reactivate the remaining connections.
