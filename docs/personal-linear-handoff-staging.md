# Personal Linear handoff staging boundary

This branch is not an end-to-end enablement. No channel operation calls the
personal write claim yet. The existing direct integration is unchanged. The
private member OAuth route from the authorization branch remains opt-in via its
separate registration; it does not create issues.

The initial write boundary has two outcomes: a single holder may submit once,
or a retry may only look up the original issue UUID. The receipt, exact
operation digest, authenticated member, connection and grant revisions are
host-owned. A crash after spending the receipt can leave a request unresolved
even if no issue was created. This is intentional: a missing lookup result is
not proof that the provider failed to commit the write. Render it as “Linear
hasn't confirmed this issue” rather than “running” or ask an agent to retry it.
Do not remove attempt tombstones while old approvals can still execute.

Before an authorized channel action can call this boundary, its host adapter
must check the current channel's write policy and Linear network permission,
require the requester’s personal authorization, and preflight the human,
organization, team and project at Linear. The staging target pins an approved
Linear project and delegate and also pins the separate Paws workspace/project
and verified notification binding; do not treat those IDs or revisions as
interchangeable. A grant refresh must verify the original Linear user and
organization and must not convert an already-spent receipt into a new write.

The provider must confirm the exact issue, human creator and assignee, team,
project and delegate. Only then can Hoot record the private, issue-keyed
notification origin using the verified subscription and approved channel
scope. Allow for a signed notification arriving before that receipt; the
existing inbox must retain it until attribution is possible. Nothing sends any
Slack identity, Hoot credentials or personal bearer tokens to Paws. A confirmed
delegation is not proof a runner started, and does not authorize a merge.

## Next adapter: one private dispatch boundary

```ts
type PersonalWriteEnvelope = {
  receipt: ReceiptId;             // exact host-approved operation, not a tool argument
  lease: RunLease;                // live actor, workspace, channel and thread
  connection: CurrentWriteGrant;  // plugin revision, scope, credential revision
  destination: ReviewedTarget;    // host config, not model arguments
  body: { title: string; description: string };
};

type ReviewedTarget = {
  linear: { organizationId: UUID; teamId: UUID; projectId: UUID; delegateId: UUID };
  notifications: { bindingId: UUID; workspaceId: string; projectId: UUID };
};

type DispatchResult =
  | { state: "linked_account_required" }
  | { state: "outcome_unknown" }   // lookup only from here onward
  | { state: "delegated"; identifier: string };
```

The adapter belongs behind the existing write authorization host path, not
behind a generic URL/GraphQL endpoint. Only its fixed, reviewed provider
operation may use the verified personal credential. It must refresh and
reverify the same human identity server-side, then acquire the exact
authorization/revision fences before spending the receipt. If consent changes
during the operation, refuse to publish a success or an origin for a new
requester. Do not fall back to the shared app credential on missing or expired
personal authorization.

On confirmation, a private transaction must verify the same live ingress
scope and the same paired subscription row (binding ID and scope tag) and
insert the exact #221 origin tuple with the provider-confirmed issue UUID. On
conflict read back and verify the full existing tuple; never reassign an issue
origin to a different actor or thread. The signed event consumer already
validates current audience and grants; an event alone can never create an
origin. A crash after provider success and before this transaction must be
recoverable by lookup-only of the original claimed resource.

The current host workflow path handles Linear under shared credentials, and
the existing personal grant verifier only handles OAuth start/callback. Until
the personal capability connects to the host's exact approval, refresh and
origin fences, the adapter is deliberately not registered. No issue is
submitted through the new route in staging or production.
