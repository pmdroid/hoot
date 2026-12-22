# Test Paws notification setup in staging

Paws archive 1.8.0 and later only configure signed notifications. Create and delegate issues with Hoot's `linear_delegate_to_paws` tool, which uses the requester's linked Linear account. Upgrading the archive requires a fresh setup code, even at the same origin, because signer state is scoped to the approved installation revision.

Use the Paws setup branch ([Paws #3608](https://github.com/pmdroid/paws-app/pull/3608)), this
Hoot change, and the Paws app archive built from the same Hoot checkout. This is a staging
check, not a production cutover. Use disposable Paws, Hoot, Linear and Slack workspaces;
do not copy production credentials or data.

## Prepare the pair

1. Run the Paws branch using its [README](https://github.com/pmdroid/paws-app#readme)
   and its own staging database. Sign into a test workspace as an admin and make sure Paws
   can see two synthetic Linear projects. Workspace setup does not require selecting a project.
2. In the Hoot setup checkout, from the repository root:

   ```sh
   make bootstrap
   bash extensions/paws/build.sh
   ```

   Start that Hoot build with its [installation configuration](installation.md), its own
   staging database and migrations through the workspace webhook migration, and `HOOT_PUBLIC_URL` set to the public HTTPS origin that
   Paws can reach on port 443. Leave the legacy `HOOT_PAWS_WEBHOOK_*` variables unset.
   Paws normally rejects private or loopback callback destinations; use a staging hostname, not
   localhost or a private VPN hostname. No production action is needed.
3. In Hoot, install `extensions/paws/paws.hoot` as a local app. In the archive review,
   approve the exact HTTPS origin of the Paws staging server. The one-time code never chooses its
   own destination. Upgrade the Hoot host before installing the new archive: older versions do
   not understand the new setup declaration. You do not need a Paws runtime integration token
   or a personal account link to pair the notification receiver.

## Pair and verify

1. In Paws, open **Workspace → Webhooks**. Create a one-time setup code for **All projects**.
   Previously issued project-specific codes remain supported. Select **Blocking question opened**, **Blocking question answered**, and
   **Pull request ready** to exercise Hoot's notification types. An admin may also select other
   Paws events; pairing still works, and Hoot acknowledges but ignores unhandled event types.
2. In Hoot, open **Connections → Paws → Paws notifications**. Paste the code and select
   **Connect notifications**. Paws sends a signed test challenge before enabling the standard
   webhook. Verify **Connected** and the all-project scope appear, reload the page, and
   check that both persist without displaying the code. In Paws confirm exactly one enabled,
   verified subscription exists for the expected scope, and the callback is on the configured
   Hoot origin. If re-pairing, update the personal Linear handoff's
   `notification_binding` to the final UUID segment of the new verified callback URL,
   not the Paws subscription ID. Use a fresh synthetic issue: older origin receipts stay
   tied to the subscription and binding recorded at delegation. Repeat with the same
   unexpired code only if the result is unclear. A retry should
   return the same subscription, not create another one.
3. In the synthetic project, start a harmless run that raises a blocking question, or produces
   a pull request eligible for review. Check the subscription's delivery history for a successful
   event. Repeat from a second project and verify Paws reports both deliveries against the same
   all-project subscription. Compare any preexisting project-scoped subscription: it must not
   receive events from the second project. A projectless event or one without a matching
   verified local origin (same project and issue UUID) **must not send a Slack message**.
   For the positive recipient path, use the [personal Linear smoke test](personal-linear-handoff-staging.md).
   Verify an effective independent reviewer different from the primary model before filing.
   A blocking question already answered by the time Hoot processes it should not send a DM
   if both events are received. The seeded PostgreSQL test exercises signed events and a fake Slack adapter:
   ```sh
   DATABASE_URL=postgresql://localhost/hoot_test cargo test --locked --lib \
     paws_webhooks::
   ```
   Never insert test origin rows into a deployed workspace.
4. For a safe negative check, use a code that was revoked in Paws or close/reload Hoot during
   an in-flight request. An expired or revoked code cannot connect. If Hoot says it is pending
   after a timeout, check the connection and retry with the same code before expiry; it must
   not create a second subscription.
5. In Paws, disable the staging subscription and revoke any unused setup code. Verify new
   events are not delivered. Removing the Hoot app also invalidates its local receiver. Hoot
   does not yet present live remote status, rotate the signer, or disconnect the remote
   subscription; use Paws for those controls.

Roll out the compatible Hoot receiver before making the Paws all-project setup
visible. These checks do not verify live Linear OAuth or Slack delivery.
