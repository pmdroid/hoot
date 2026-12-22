# Personal Linear handoff: staging smoke

The optional Hoot host tool `linear_delegate_to_paws` creates the issue as the
connected Linear member, keeps that member as assignee, and delegates to the
approved Paws agent in Linear. It needs no shared Linear connection and no
Linear plugin: the destination comes from the `HOOT_STAGING_LINEAR_HANDOFF`
setting below, and the issue is written only with the requester's personal
grant.
The signed Paws event binding is separate. Hoot records the Slack origin only
after provider-confirmed attribution and never sends the Slack identity to Paws.

1. Use a disposable Hoot workspace/channel, Linear sandbox and Paws project. Pair
   Paws webhooks for that Hoot channel. The Paws agent must already be
   installed and eligible in the Linear team.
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
   Personal grants linked before the handoff became a host tool were bound to
   the retired Linear plugin's connection and are no longer read: link again.
   Changing `HOOT_PERSONAL_LINEAR_CLIENT_ID` or the organization ID also
   requires every member to link again.
4. In **Settings → Intelligence**, verify an effective independent reviewer
   that differs from the primary chat model. If review is unavailable or
   inconclusive, Hoot should not file a Paws issue. In that channel, explicitly ask Hoot to create and delegate one synthetic
   issue to Paws in the configured Linear project. Hoot offers the tool only in
   the configured channel and only for a person's own request, never to a
   scheduled or watch run. It follows the channel's write policy under the key
   `linear/delegate_to_paws`: with no saved policy it runs without a
   confirmation card, so save a policy first to require one. Confirm it if the
   channel's policy requires confirmation. Check Linear for the expected human creator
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

The handoff uses four reviewed GraphQL documents and no others:
`HootPersonalViewer` (the link callback), `HootLinearDelegationDestination`,
`HootLinearDelegationCreate` and `HootLinearDelegationLookup`.

With a disposable PostgreSQL test database, exercise the worker and the mocked
Linear endpoint:

```sh
cargo test --locked --all-features --lib -- --ignored staged_linear_handoff_uses_personal_actor_and_records_verified_origin linear_handoff_follows_the_channel_write_policy_and_runs_once
```

Synthetic tests do not prove real Linear consent or live signed Paws delivery.
