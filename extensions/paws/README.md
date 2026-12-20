# Paws for Hoot

From Slack, ask Hoot to open a new implementation issue in an approved Paws project or check one by its Linear issue key. Hoot uses the requester’s linked Paws account and follows the Slack channel’s write-approval setting. The status is a snapshot: **delegated** does not mean **running** or **merged**.

## Connect one Paws project

1. Deploy a Paws version with the Hoot integration API. Configure its `PAWS_HOOT_*` settings for one Linear organization, team and project, the exact Hoot callback (`https://your-hoot.example/auth/paws/callback`), and a newly generated integration token. Store only the digest in Paws and keep the original token for Hoot. Do not use a dashboard cookie, runner token, or personal Linear API key.
2. Build the plugin for the HTTPS origin of that **Paws control plane**, not the Paws marketing site. The origin cannot include a path, query, fragment, or username. From this repository:

   ```sh
   npm ci --prefix packages/sdk --ignore-scripts
   HOOT_PAWS_ORIGIN=https://paws.example.com extensions/paws/build.sh
   ```

3. Run a Hoot version that supports this plugin's host-generated issue receipt. In Hoot, open **Apps → Manage plugins → Install or update → Local archive**. Upload `extensions/paws/plugin.hoot`. Verify that the package contains only the intended origin and the the versioned issue and account-link routes, then approve the install.
4. Open the **Paws** card, paste the integration token, **Test connection**, then save. The test creates no issue. In the target channel's **Tools & access**, grant **Read only** to let it check status, or **Allow writes** to let it also propose implementation. Share it only in channels whose members are allowed to see the project. Workspace and channel network restrictions still apply.

The destination is part of the package's reviewed permissions; it cannot be changed in Slack or in the connection form. To point this plugin at a new Paws instance, disconnect the current Hoot connection, revoke or rotate the old token, then rebuild and approve the archive for the new origin and connect it with the new token.

## In Slack

- “@Hoot ask Paws to improve the empty state. Show an onboarding hint and add a regression test.”
- “@Hoot what's the Paws status of DEMO-41?”

Before your first write, Hoot sends a private sign-in link. Sign in to Slack as the same requester when prompted, then sign in and approve the connection in Paws. After linking, ask Hoot to start the issue again. Paws authorizes the issue as the connected member. Hoot never shares Slack IDs with Paws or exposes personal credentials to an agent. You can disconnect your account at `/auth/paws/account` on your Hoot installation.

Writes use single-use receipts whether they require a confirmation or the channel already allows them. If a start's result is uncertain, check Linear or Paws before submitting it again. This version only creates and delegates new issues and looks up current status. Starting existing issues, control actions, and proactive status updates are not included.

## Private review and question notifications (optional)

Install the rebuilt Paws archive (1.2 or later), then use a Paws workspace webhook subscription for the exact linked project. Set its destination to
`https://<your Hoot deployment>/api/integrations/paws/v1/webhooks` and select
**Pull request ready** and **Question opened**. Copy the subscription ID and one-time signing key
into Hoot's deployment configuration before testing the subscription. Keep the key in a secret
manager and mount it as a private file, containing the exact 64-character signing text. Do not use
the Paws connection credential as the webhook key.

Set these on the Hoot instance that owns the Slack installation:

| Setting | Value |
| --- | --- |
| `HOOT_PAWS_WEBHOOK_ORIGIN` | The exact reviewed HTTPS Paws deployment origin from the archive |
| `HOOT_PAWS_WEBHOOK_SUBSCRIPTION` | The exact Paws webhook subscription ID |
| `HOOT_PAWS_WEBHOOK_WORKSPACE` | The Paws workspace ID shown for that subscription |
| `HOOT_PAWS_WEBHOOK_PROJECT` | The subscribed Linear project ID |
| `HOOT_PAWS_WEBHOOK_KEY_FILE` | Path to the mounted signing secret |

Without a configured subscription the receiver is off. Configure all Hoot replicas identically.
After successful verification, Paws can notify the original Hoot requester in a Slack DM
(`im:write` and `chat:write`). The sender does not choose the recipient. Hoot checks the personal grant with Paws and requires the original
channel and member access to remain valid and never forwards issue titles or question text.
Hoot will not start or merge work because of an event. Existing work without a local creation
receipt cannot notify through this path. If a write result is lost, Hoot does not guess its
recipient. Disable the subscription before replacing its scope or rotating the secret, update
Hoot and retest before enabling again.
