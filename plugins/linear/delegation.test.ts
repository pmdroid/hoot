import { expect, test } from "bun:test";
import { delegateLinearIssue, delegationDocuments } from "./delegation";

const uuid = (n: number) => `00000000-0000-4000-a000-${String(n).padStart(12, "0")}`;
const destination = {
  organizationId: uuid(1),
  teamId: uuid(2),
  projectId: uuid(3),
  delegateId: uuid(4),
};
const userId = uuid(5);
const issueId = uuid(6);
const request = {
  title: "Repair the channel list",
  description: "One small fix.",
};

function fixture(
  options: {
    wrongViewer?: boolean;
    wrongDelegate?: boolean;
    lostResponse?: boolean;
    lostRequest?: boolean;
    revoked?: boolean;
    unapprovedProject?: boolean;
  } = {},
) {
  let issue: unknown;
  let spent = false;
  const writes: unknown[] = [];
  const session = {
    verifiedUserId: userId,
    async assertCurrent() {
      if (options.revoked) throw new Error("Reconnect Linear.");
    },
    async spendWrite() {
      const mode = spent ? ("lookup_only" as const) : ("submit" as const);
      spent = true;
      return { issueId, mode };
    },
    async query(document: string, variables: Record<string, unknown>) {
      switch (document) {
        case delegationDocuments.destination:
          expect(variables).toEqual({
            filter: {
              id: { eq: destination.projectId },
              accessibleTeams: { some: { id: { eq: destination.teamId } } },
            },
          });
          return {
            viewer: {
              id: userId,
              app: options.wrongViewer ?? false,
              active: true,
              guest: false,
              organization: { id: destination.organizationId },
            },
            projects: { nodes: options.unapprovedProject ? [] : [{ id: destination.projectId }] },
          };
        case delegationDocuments.lookup:
          expect(variables).toEqual({ ids: [issueId] });
          return { issues: { nodes: issue ? [issue] : [] } };
        case delegationDocuments.create:
          writes.push(variables);
          if (options.lostRequest) throw new Error("Network unavailable before confirmation.");
          issue = {
            id: issueId,
            identifier: "ENG-42",
            team: { id: destination.teamId },
            project: { id: destination.projectId },
            creator: { id: userId },
            assignee: { id: userId },
            delegate: { id: options.wrongDelegate ? uuid(55) : destination.delegateId },
          };
          if (options.lostResponse) throw new Error("Network unavailable.");
          return { issueCreate: { success: true, issue } };
        default:
          throw new Error("Unexpected GraphQL document.");
      }
    },
  };
  return { session, writes };
}

test("creates as the linked human and delegates to the configured app once", async () => {
  const { session, writes } = fixture();
  const expected = { issueId: issueId, identifier: "ENG-42" };
  expect(await delegateLinearIssue(session, destination, request)).toEqual(expected);
  expect(await delegateLinearIssue(session, destination, request)).toEqual(expected);
  expect(writes).toEqual([
    {
      input: {
        id: issueId,
        title: request.title,
        description: request.description,
        teamId: destination.teamId,
        projectId: destination.projectId,
        assigneeId: userId,
        delegateId: destination.delegateId,
      },
    },
  ]);
});

test("recovers a lost create response by ID without resubmitting", async () => {
  const { session, writes } = fixture({ lostResponse: true });
  expect((await delegateLinearIssue(session, destination, request)).identifier).toBe("ENG-42");
  expect(writes).toHaveLength(1);
});

test("an ambiguous request with no visible issue never submits again on a retry", async () => {
  const { session, writes } = fixture({ lostRequest: true });
  await expect(delegateLinearIssue(session, destination, request)).rejects.toThrow(
    "No second write",
  );
  await expect(delegateLinearIssue(session, destination, request)).rejects.toThrow(
    "No second write",
  );
  expect(writes).toHaveLength(1);
});

test("concurrent duplicate calls can never both submit", async () => {
  const { session, writes } = fixture();
  const results = await Promise.allSettled([
    delegateLinearIssue(session, destination, request),
    delegateLinearIssue(session, destination, request),
  ]);
  expect(results.some((result) => result.status === "fulfilled")).toBe(true);
  expect(writes).toHaveLength(1);
});

test.each([{ wrongViewer: true }, { revoked: true }, { unapprovedProject: true }])(
  "writes nothing without a current personal grant for the approved project (%o)",
  async (options) => {
    const { session, writes } = fixture(options);
    await expect(delegateLinearIssue(session, destination, request)).rejects.toThrow();
    expect(writes).toHaveLength(0);
  },
);

test("never reports success when Linear did not confirm the intended delegate", async () => {
  const { session, writes } = fixture({ wrongDelegate: true });
  await expect(delegateLinearIssue(session, destination, request)).rejects.toThrow(
    "did not confirm",
  );
  await expect(delegateLinearIssue(session, destination, request)).rejects.toThrow(
    "did not confirm",
  );
  expect(writes).toHaveLength(1);
});

test("does not create after the linked grant is replaced between lookup and mutation", async () => {
  const { session, writes } = fixture();
  const query = session.query;
  let replaced = false;
  session.query = async (document, variables) => {
    const value = await query(document, variables);
    if (document === delegationDocuments.lookup) replaced = true;
    return value;
  };
  session.assertCurrent = async () => {
    if (replaced) throw new Error("Reconnect Linear.");
  };
  await expect(delegateLinearIssue(session, destination, request)).rejects.toThrow("Reconnect");
  expect(writes).toHaveLength(0);
});
