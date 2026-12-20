# Personal Linear issue delegation (internal contract)

This contract is not exposed as a tool, OAuth form, or route. The shared Linear
connection remains an app actor and is not a fallback for personal delegation.

Before wiring this operation, the host must:

- Bind a private, single-use OAuth start and callback to the same verified
  requester and Hoot workspace. Use a distinct, host-approved Linear
  user-actor OAuth form. Verify Linear's active, non-guest viewer and
  organization, and encrypt the grant under that requester and workspace.
  Do not fall back to the workspace credential, infer identity from email,
  or send the user's token to another app. Refresh and unlink must retain
  their own grant generation and reject superseded results.
- Get organization, team, project, and delegate IDs only from a trusted
  configuration. Verify the delegate is the installed app for that
  organization before enabling the destination. Apply channel access and
  write policy server-side before constructing the personal session.
- Bind one stable issue UUID to the authorized requester, destination and
  exact write; reuse it for retry only. Recheck the current grant and
  channel policy before submitting the mutation. The session transport
  allows only the reviewed Linear GraphQL documents, rejects GraphQL
  errors and never exposes credentials or raw results to the model.
- Save the verified issue ID in the operation receipt. A verified
  delegation means Linear recorded the delegate, not that a runner started.
  Keep the existing route available until staging verifies account linking,
  human ownership, Linear delegation, and Paws intake end to end.

No live credentials or Linear mutations are needed to run the contract tests:

```sh
bun test plugins/linear/delegation.test.ts
```

## Host integration order

Reuse the generic broker's reviewed endpoints, token transport, and encrypted
storage patterns, but do not reuse its connection-wide grant slot. The staged
host contract in `src/broker/personal_oauth.rs` binds consent to the workspace
generation, verified member, provider, configured connection, and browser
session. It requires S256 PKCE and expires after ten minutes.

1. Persist pending consent in a host-only store; atomically consume by hashed
   state and exact verified binding. Never derive the member or active
   workspace from callback parameters. Keep the registered personal callback
   separate from the existing Apps callback.
2. Verify the Linear viewer using the freshly redeemed grant and bind the
   verified actor and organization before committing. Commit only if the
   installation revision and personal grant generation are unchanged.
3. Serialize refresh per personal grant and verify the same viewer after
   refresh. On unlink, erase the encrypted tokens but retain a generation
   tombstone so in-flight callbacks and refreshes cannot resurrect them.
4. Keep Slack membership/channel access checks independent of OAuth identity.
   Recheck both paths before a write; safe OAuth linking alone is not permission
   to mutate.

## Opt-in private consent

The staged host route is disabled unless both
`HOOT_PERSONAL_LINEAR_CLIENT_ID` and `HOOT_PERSONAL_LINEAR_ORGANIZATION_ID`
are configured. Use a distinct Linear OAuth registration supporting [S256 PKCE](https://linear.app/developers/oauth-2-0-authentication#pkce) and register Hoot's HTTPS `/auth/me/plugins/linear/callback` callback
for that client. Save the Linear Apps connection first so Hoot has a
revocable connection revision to bind to.

From a signed-in Hoot member session, POST to
`/api/me/plugins/linear/authorize` with the normal browser session cookie,
origin and CSRF header. Open the returned URL in the same browser session.
The callback verifies the non-guest active human and configured Linear
organization and stores the encrypted grant. It cannot open or delegate
issues. The shared workspace OAuth remains separate. Do not enable this
outside staging before verifying Linear registration and callback behavior.

The six provider mentions allowed in `src/settings/personal_oauth.rs` are the
approved provider ID, its three protocol URLs, and its two opt-in environment
keys. They stay host-owned because this code exchanges and sends personal
credentials. Neither plugin source nor a request can supply a token endpoint.
