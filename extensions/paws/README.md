# Paws notifications for Hoot

The Paws app is for signed **Pull request ready** and **Question opened** updates. Hoot routes them privately to the original requester for linked work. The app has no issue actions, agent tools, or Paws integration token field.

## Connect notifications

1. Download [paws.hoot](./paws.hoot) using GitHub’s **Download raw file** button.
2. In Hoot, open **Apps → Manage plugins → Install or update → Local archive**. Upload the archive, enter the exact HTTPS URL of the Paws control plane (no path, credentials, query, or fragment), review the destination, and approve.
3. In Paws, open **Workspace → Webhooks**, select **Pull request ready for review**, **Blocking question opened**, and **Blocking question answered**, and create a Hoot setup code. In Hoot, open **Paws → Paws notifications**, paste the one-time code, and choose **Connect notifications**. Paws verifies the callback before enabling signed delivery. Answered events suppress a pending question notification; they do not send a second DM.

Starting with 1.8.0, upgrading an existing Paws app drops the old issue-action credentials and requires a new notification setup code, even at the same server URL. Current Hoot releases refuse older Paws archives and drop the personal Paws account links, so upgrade the app before upgrading Hoot. The signing connection is tied to the reviewed installation revision and is not silently transferred. Workspace and channel access rules still apply.

To change servers, disconnect the app in Hoot and disable the old subscription in Paws. Upload the **same archive**, review and approve the new HTTPS destination, then connect with a fresh setup code from the new Paws instance. Hoot keeps the release history without carrying credentials or channel access to another server.

## Start work through Linear

Use Hoot's **Linear** app and your own linked Linear account to create or update the issue and delegate it to Paws. For an explicit Paws implementation request, Hoot uses the [Paws delegation skill](SKILL.md): research, independent plan review, then one small, testable issue. If review is unavailable or inconclusive, it should not file the issue. Hoot follows the channel’s write settings. The original requester can receive private Paws questions and PR links once notifications are connected. “Pull request ready” does not mean it has merged.

See [the staging guide](../../docs/hoot-paws-notification-staging.md) for end-to-end checks. To reproduce the checked-in archive, use Bun 1.3.14, install the locked dependencies with `npm ci --prefix packages/sdk --ignore-scripts` and run `extensions/paws/build.sh` from the repository root.
