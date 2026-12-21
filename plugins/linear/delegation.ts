// A transport-independent contract for a future personal Linear connection.
// The host supplies the bound credential and workspace-approved destination.
// Neither is supplied by the model. This module is not wired to production.
export type LinearDelegationDestination = {
  organizationId: string;
  teamId: string;
  projectId: string;
  delegateId: string;
};

export type PersonalLinearSession = {
  // Captured from Linear viewer at OAuth link time, not from Slack display names.
  verifiedUserId: string;
  query: (document: string, variables: Record<string, unknown>) => Promise<unknown>;
  assertCurrent: () => Promise<void>;
  // Host closure bound to the exact authorized receipt and operation digest,
  // never driven by arguments from a plugin, model, or GraphQL response.
  spendWrite: () => Promise<{ issueId: string; mode: "submit" | "lookup_only" }>;
};

export type LinearDelegationRequest = { title: string; description: string };

export const delegationDocuments = {
  destination: `query HootLinearDelegationDestination($filter: ProjectFilter!) {
    viewer { id app active guest organization { id } }
    projects(first: 1, filter: $filter) { nodes { id } }
  }`,
  lookup: `query HootLinearDelegationLookup($ids: [ID!]!) {
    issues(first: 1, filter: { id: { in: $ids } }) {
      nodes { id identifier creator { id } assignee { id } delegate { id } team { id } project { id } }
    }
  }`,
  create: `mutation HootLinearDelegationCreate($input: IssueCreateInput!) {
    issueCreate(input: $input) {
      success issue {
        id identifier creator { id } assignee { id } delegate { id } team { id } project { id }
      }
    }
  }`,
};

function record(value: unknown): Record<string, unknown> {
  if (typeof value !== "object" || !value || Array.isArray(value))
    throw new Error("Linear returned an incomplete response.");
  return value as Record<string, unknown>;
}

function nodes(value: unknown): unknown[] {
  const result = record(value)["nodes"];
  if (!Array.isArray(result)) throw new Error("Linear returned an incomplete response.");
  return result;
}

function id(value: unknown): unknown {
  return value == null ? null : record(value)["id"];
}

const uuid = /^[\da-f]{8}-(?:[\da-f]{4}-){3}[\da-f]{12}$/i;

/** The host claim supplies an issue UUID stable for the exact authorized receipt. */
export async function delegateLinearIssue(
  session: PersonalLinearSession,
  destination: LinearDelegationDestination,
  request: LinearDelegationRequest,
): Promise<{ issueId: string; identifier: string }> {
  const { organizationId, teamId, projectId, delegateId } = destination;
  const { verifiedUserId, query, assertCurrent } = session;
  const { title, description } = request;
  if (
    ![organizationId, teamId, projectId, delegateId, verifiedUserId].every((v) => uuid.test(v)) ||
    !title.trim() ||
    title.length > 200 ||
    description.length > 16000
  )
    throw new Error("Invalid Linear delegation request.");

  await assertCurrent();
  const check = record(
    await query(delegationDocuments.destination, {
      filter: { id: { eq: projectId }, accessibleTeams: { some: { id: { eq: teamId } } } },
    }),
  );
  const actor = record(check.viewer);
  if (
    actor.id !== verifiedUserId ||
    actor.app !== false ||
    actor.active !== true ||
    actor.guest !== false ||
    id(actor.organization) !== organizationId ||
    !nodes(check.projects).some((value) => id(value) === projectId)
  )
    throw new Error("This personal Linear connection cannot delegate in the approved project.");

  await assertCurrent();
  const { issueId, mode } = await session.spendWrite();
  if (!uuid.test(issueId) || (mode !== "submit" && mode !== "lookup_only"))
    throw new Error("Invalid Linear delegation receipt.");
  const lookup = async () =>
    nodes(record(await query(delegationDocuments.lookup, { ids: [issueId] })).issues)[0];
  const confirm = (value: unknown) => {
    const issue = record(value);
    if (
      issue.id !== issueId ||
      typeof issue.identifier !== "string" ||
      !/^[A-Z0-9][A-Z0-9_-]*-\d+$/i.test(issue.identifier) ||
      id(issue.creator) !== verifiedUserId ||
      id(issue.assignee) !== verifiedUserId ||
      id(issue.team) !== teamId ||
      id(issue.project) !== projectId ||
      id(issue.delegate) !== delegateId
    )
      throw new Error("Linear did not confirm the issue and delegation in the approved project.");
    // This confirms delegation, not that Paws has started running.
    return { issueId, identifier: issue.identifier };
  };

  await assertCurrent();
  const existing = await lookup();
  if (existing !== undefined) {
    await assertCurrent();
    return confirm(existing);
  }

  if (mode !== "submit")
    throw new Error("Linear has not confirmed this issue yet. No second write was sent.");

  await assertCurrent();
  let created: unknown;
  try {
    const result = record(
      await query(delegationDocuments.create, {
        input: {
          id: issueId,
          title,
          description,
          teamId,
          projectId,
          assigneeId: verifiedUserId,
          delegateId,
        },
      }),
    );
    const payload = record(result.issueCreate);
    if (payload.success === true) created = payload.issue;
  } catch {
    // A concurrent request or a lost response may have already created the issue.
    // Read the stable ID, never submit a second mutation here.
  }
  if (created == null) created = await lookup();
  if (created == null)
    throw new Error("Linear has not confirmed this issue yet. No second write was sent.");
  await assertCurrent();
  return confirm(created);
}
