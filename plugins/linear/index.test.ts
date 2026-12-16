import { expect, test } from "bun:test";
import plugin from "./index";

const id = "11111111-2222-4333-8444-555555555555";
const team = { id: "22222222-2222-4333-8444-555555555555", key: "ENG", name: "Engineering" };
const project = {
  id: "33333333-2222-4333-8444-555555555555",
  name: "Checkout",
  status: { name: "Started" },
  teams: page([team]),
};
const issue = {
  id,
  team,
  project,
  identifier: "ENG-42",
  title: "Fix timeout",
  url: "https://linear.app/hoot/issue/ENG-42/title",
  state: { type: "started", name: "In progress" },
  description: "private",
};
const projects = page([project]);

function envelope(value) {
  return {
    jsonrpc: "2.0",
    id: 1,
    result: { content: [{ type: "text", text: JSON.stringify(value) }] },
  };
}

const mcpProject = {
  id: "P-PAS-184",
  uuid: project.id,
  name: project.name,
  status: { name: "Started" },
  teams: [team],
  startDate: null,
  targetDate: null,
};
const mcpIssue = {
  id: issue.identifier,
  uuid: issue.id,
  title: issue.title,
  status: issue.state.name,
  statusType: issue.state.type,
  team: team.name,
  teamId: team.id,
  project: project.name,
  projectId: project.id,
  url: issue.url,
  attachments: [],
};

function page(nodes, endCursor = null) {
  return { nodes, pageInfo: { hasNextPage: endCursor !== null, endCursor } };
}

function run(operation, input, results = [], target = null) {
  const args = operation === "issue" ? input : { input, target };
  return plugin.run({ operation, args, results });
}

test("connection probe and paginated directory reads", () => {
  const teams = page([team], "more");
  const response = { organization: { id }, teams, projects };
  expect(run("access", {}, [response]).done.data).toBe(id);
  expect(() => run("access", {}, [{ ...response, projects: {} }])).toThrow();
  expect(run("Projects", { after: "next" }).call.body.params.arguments.cursor).toBe("next");
  expect(
    run("Projects", {}, [envelope({ projects: [mcpProject], hasNextPage: false })]).done.data
      .projects[0].teams,
  ).toEqual(["ENG"]);
  expect(
    run("Teams", {}, [envelope({ teams: [team], hasNextPage: true, cursor: "more" })]).done.data
      .next_cursor,
  ).toBe("more");
  expect(run("GetProject", { project: project.id }, [envelope(mcpProject)]).done.data.name).toBe(
    "Checkout",
  );
});

test("only approved fields and canonical URLs appear in issue summaries", () => {
  const read = (row) => run("issue", { identifier: issue.identifier }, [envelope(row)]).done;
  expect(read(mcpIssue).link).toBe("https://linear.app/hoot/issue/ENG-42");
  expect(read(mcpIssue).data.description).toBeUndefined();
  expect(read({ ...mcpIssue, project: null, projectId: null }).data.project).toBe(null);
  expect(() => read({ ...mcpIssue, id: "OPS-42" })).toThrow();
  expect(() => read({ ...mcpIssue, url: "https://example.org/hoot/issue/ENG-42" })).toThrow();
  expect(() => read({ ...mcpIssue, projectId: "not-a-uuid" })).toThrow();
  for (const identifier of ["ENG-0", "ENG-01", "ENG-42 OR true", "ENG-999999999999"]) {
    expect(() => run("issue", { identifier })).toThrow();
  }
});

test("a scoped search resolves exactly one project before executing", () => {
  const input = { project: "Checkout", query: "timeout" };
  expect(run("Search", input).call.operation).toBe("project");
  expect(run("Search", input, [{ projects }]).call.body.filter.project.id.eq).toBe(project.id);
  const lookup = (row) => run("Search", input, [{ projects }, { issues: page([row]) }]);
  expect(lookup(issue).done.data.issues[0].identifier).toBe("ENG-42");
  expect(() => lookup({ ...issue, project: null })).toThrow();
  for (const ambiguous of [page([]), page([project, project]), page([project], "more")]) {
    expect(run("Create", input, [{ projects: ambiguous }]).done.data.clarification).toBeTruthy();
  }
});

test("open issues can be projectless and must match the selected team", () => {
  const issues = page([{ ...issue, project: null }], "next");
  const lookup = (team) => run("OpenIssues", { team }, [{ issues }]).done.data;
  expect(lookup("ENG").next_cursor).toBe("next");
  expect(lookup("ENG").issues[0].project).toBe(null);
  expect(() => lookup("OPS")).toThrow();
  expect(() =>
    run("OpenIssues", {}, [{ issues: page([{ ...issue, state: { type: "completed" } }]) }]),
  ).toThrow();
});

test("creation uses verified destinations with or without a project", () => {
  const input = { project: project.name, title: "New issue", description: "Fix" };
  const target = run("Create", input, [{ projects }]).done.data;
  const write = (results) => run("Create", input, results, target);
  expect(write([]).call.body.input).toEqual({
    title: "New issue",
    description: "Fix",
    teamId: team.id,
    projectId: project.id,
  });
  expect(write([{ issueCreate: { success: true, issue } }]).done.data.identifier).toBe(
    issue.identifier,
  );
  expect(() => write([{ issueCreate: { success: false, issue } }])).toThrow();
  expect(() =>
    write([{ issueCreate: { success: true, issue: { ...issue, project: null } } }]),
  ).toThrow();
  const standalone = { team: team.key, title: "Another issue" };
  const teamOnly = run("Create", standalone, [{ teams: page([team]) }]).done.data;
  expect(run("Create", standalone, [], teamOnly).call.body.input).toEqual({
    title: standalone.title,
    teamId: team.id,
  });
});

test("write previews resolve server IDs and follow only exposes canonical PR links", () => {
  const url = "https://github.com/org/repo/pull/42";
  const row = {
    ...issue,
    team: { ...team, states: page([{ id: team.id, name: "Done" }]) },
    attachments: page([{ url }, { url }, { url: url + "?private" }]),
  };
  const input = { identifier: issue.identifier, body: "Note", status: "done" };
  const preview = (operation) => run(operation, input, [{ issue: row }]).done.data;
  expect(preview("Follow").prs).toEqual([url]);
  const write = (operation) => run(operation, input, [], preview(operation)).call;
  expect(write("Status").body).toEqual({ id, input: { stateId: team.id } });
  expect(write("Comment").body.input).toEqual({ issueId: id, body: "Note" });
  expect(() => run("Follow", input, [], preview("Follow"))).toThrow();
});

test("missing projects and moves never become a valid unassigned receipt", () => {
  const { project: omitted, ...missing } = issue;
  const input = { identifier: issue.identifier, body: "Update" };
  const { project: _p, projectId: _pid, ...mcpMissing } = mcpIssue;
  expect(() => run("issue", input, [envelope(mcpMissing)])).toThrow();
  expect(() => run("Comment", input, [{ issue: missing }])).toThrow();
  const target = run("Comment", input, [{ issue }]).done.data;
  const receipt = (row) =>
    run("Comment", input, [{ commentCreate: { success: true, comment: { issue: row } } }], target);
  expect(receipt(issue).done.data.identifier).toBe(input.identifier);
  for (const row of [
    missing,
    { ...issue, project: null },
    { ...issue, project: { ...omitted, id: team.id } },
  ])
    expect(() => receipt(row)).toThrow();
  const unassigned = { ...target, project: null };
  expect(() =>
    run("Status", input, [{ issueUpdate: { success: true, issue: missing } }], {
      ...unassigned,
      state_id: team.id,
    }),
  ).toThrow();
  expect(() =>
    run("Create", { team: "ENG", title: "test", project: omitted.id }, [], {
      team: "ENG",
      team_id: team.id,
      project: null,
    }),
  ).toThrow();
  expect(() =>
    run("GetProject", { project: omitted.id }, [
      envelope({ ...mcpProject, uuid: team.id, name: omitted.id }),
    ]),
  ).toThrow();
});

test("saved watches pin issue and project and stop only on terminal states", () => {
  const action = { Follow: { identifier: issue.identifier } };
  const previous = {
    identifier: issue.identifier,
    issue_id: id,
    project: project.id,
    type: "started",
    state: "Active",
    prs: [],
  };
  const link = "https://github.com/team/repo/pull/42";
  const update = (patch) =>
    plugin.run({
      operation: "presentation",
      args: { action, previous, current: { ...previous, prs: [link], ...patch } },
      results: [],
    }).done.data;
  expect(update({}).text).toContain(link);
  expect(update({}).stop).toBe(false);
  for (const type of ["completed", "canceled"]) expect(update({ type }).stop).toBe(true);
  for (const patch of [
    { issue_id: team.id },
    { project: null },
    { project: team.id },
    { prs: [link + "?private"] },
  ])
    expect(() => update(patch)).toThrow();
});

test("only standalone commands resolve to workflow inputs", () => {
  const { command } = plugin.workflow!;
  expect(command("Linear Teams Core API", "directory")).toEqual({
    operation: "Teams",
    input: { query: "Core API" },
  });
  expect(command("linear projects", "directory")?.operation).toBe("Projects");
  expect(command("linear eng-42", "lookup")?.input).toEqual({ identifier: "ENG-42" });
  expect(command("unfollow ENG-42", "stop")?.operation).toBe("Follow");
  expect(command("> unfollow ENG-42", "stop")).toBeNull();
});
