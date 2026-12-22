# Personal Linear handoff: staging smoke

The optional Hoot host route creates the issue as the connected Linear member,
keeps that member as assignee, and delegates to the approved Paws agent in Linear.
The signed Paws event binding is separate. Hoot records the Slack origin only
after provider-confirmed attribution and never sends the Slack identity to Paws.

1. Use a disposable Hoot workspace/channel, Linear sandbox and Paws project. Pair
   Paws webhooks and grant Linear writes in that Hoot channel. The Paws agent
   must already be installed and eligible in the Linear team.
2. Register the personal Linear OAuth application with the exact Hoot
   `/auth/me/plugins/linear/callback` redirect URI. Set
   `HOOT_PERSONAL_LINEAR_CLIENT_ID` and `HOOT_PERSONAL_LINEAR_ORGANIZATION_ID`.
   Set `HOOT_STAGING_LINEAR_HANDOFF` to a JSON object containing the sandbox
   `channel_id`, `team_id`, `team_key`, `project_id`, `delegate_id`,
   `notification_binding`, `paws_workspace`, and `paws_project`.
   The Linear and Paws project IDs are intentionally distinct. The binding ID
   is the final UUID segment of the verified callback URL shown in Paws, not
   the signing key or the Paws subscription ID. After re-pairing, update
   `notification_binding` to the new UUID and use a fresh synthetic issue.
   An older issue's stored receipt stays bound to its original subscription.
3. From the authenticated member dashboard, POST to
   `/api/me/plugins/linear/authorize` with the normal Hoot CSRF protection, then
   open the returned private authorisation URL. This path currently requires
   manual staging setup and does not expose a Slack connect button. Expired
   personal grants require reconnecting; the staging path does not refresh.
4. In **Settings → Intelligence**, verify an effective independent reviewer
   that differs from the primary chat model. If review is unavailable or
   inconclusive, Hoot should not file a Paws issue. In that channel, explicitly ask Hoot to create and delegate one synthetic
   issue to Paws in the configured Linear project. Confirm it if the channel's
   policy requires confirmation. Check Linear for the expected human creator
   and assignee, the exact Paws delegate, team and project. A successful response
   means delegated, not that a runner is online or a PR is ready.
5. Verify a signed Paws question or review-ready update routes by private DM, with a link to the originating Slack thread, to the original
   Hoot requester, not to the channel or another member. The webhook never grants approval,
   answers on behalf of the requester, or merges the change.
   A requester who reconnects the same Linear account, as an expired grant
   requires, keeps receiving these updates for issues handed off earlier.
   After connecting a different Linear account, or with no personal grant,
   Hoot discards them.

An absent personal grant, unmatched destination, or missing/stale paired
binding must not fall back to the shared credential. After an uncertain issue
creation response, recovery uses the original issue ID to look up the result;
it does not send a second create mutation. A missing lookup is not proof of
failure. Keep the exact claimed issue ID for investigation.

Run the isolated plugin tests with `bun test plugins/linear`. With a disposable
PostgreSQL test database, exercise the worker and the mocked Linear endpoint:

```sh
cargo test --locked --all-features --lib staged_linear_handoff_uses_personal_actor_and_records_verified_origin -- --ignored
```

Synthetic tests do not prove real Linear consent or live signed Paws delivery.
