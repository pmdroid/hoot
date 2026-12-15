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
  expect(run("Projects", { after: "next" }).request.variables.after).toBe("next");
  expect(run("Projects", {}, [response]).done.data.projects[0].teams).toEqual(["ENG"]);
  expect(run("Teams", {}, [response]).done.data.next_cursor).toBe("more");
  expect(run("GetProject", { project: project.id }, [response]).done.data.name).toBe("Checkout");
});

test("only approved fields and canonical URLs appear in issue summaries", () => {
  const read = (row) => run("issue", { identifier: issue.identifier }, [{ issue: row }]).done;
  expect(read(issue).link).toBe("https://linear.app/hoot/issue/ENG-42");
  expect(read(issue).data.description).toBeUndefined();
  expect(read({ ...issue, project: null }).data.project).toBe(null);
  expect(() => read({ ...issue, team: { key: "OPS" } })).toThrow();
  expect(() => read({ ...issue, url: "https://example.org/hoot/issue/ENG-42" })).toThrow();
  for (const identifier of ["ENG-0", "ENG-01", "ENG-42 OR true", "ENG-999999999999"]) {
    expect(() => run("issue", { identifier })).toThrow();
  }
});

test("a scoped search resolves exactly one project before executing", () => {
  const input = { project: "Checkout", query: "timeout" };
  expect(run("Search", input).request.operation).toBe("project");
  expect(run("Search", input, [{ projects }]).request.variables.filter.project.id.eq).toBe(
    project.id,
  );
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
  expect(write([]).request.variables.input).toEqual({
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
  expect(run("Create", standalone, [], teamOnly).request.variables.input).toEqual({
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
  const write = (operation) => run(operation, input, [], preview(operation)).request;
  expect(write("Status").variables).toEqual({ id, input: { stateId: team.id } });
  expect(write("Comment").variables.input).toEqual({ issueId: id, body: "Note" });
  expect(() => run("Follow", input, [], preview("Follow"))).toThrow();
});
