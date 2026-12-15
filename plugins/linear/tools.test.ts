import { expect, test } from "bun:test";
import { defineTools, tool, toolManifest, z } from "../../packages/sdk/tools";
import plugin from "./index";
import linear from "./tools";
import cases from "./tool-cases.json";

const BINDINGS = {
  linear_add_comment: ["Comment", "write"],
  linear_create_issue: ["Create", "write"],
  linear_follow_issue: ["Follow", "write"],
  linear_get_project: ["GetProject", "read"],
  linear_get_issue: ["issue", "read"],
  linear_list_open_issues: ["OpenIssues", "read"],
  linear_list_projects: ["Projects", "read"],
  linear_list_teams: ["Teams", "read"],
  linear_search_issue_titles: ["Search", "read"],
  linear_update_status: ["Status", "write"],
};

const provider = () => JSON.parse(toolManifest([linear])).providers[0];
const input = (name: string) => linear.tools.find((t) => `linear_${t.name}` === name)!.input;

test("declares the ten public tools on the planner's operations and keeps access internal", () => {
  const p = provider();
  expect(p.id).toBe("linear");
  expect(Object.fromEntries(p.tools.map((t: any) => [t.name, [t.operation, t.access]]))).toEqual(
    BINDINGS,
  );
  expect(plugin.operations).not.toContain("access");
  expect(p.tools.every((t: any) => plugin.operations!.includes(t.operation))).toBe(true);
  // Only drafts that change Linear need the optional writer access. Following
  // is a confirmed proposal for any connected channel.
  for (const t of p.tools)
    expect(t.capabilities.includes("writer")).toBe(
      ["linear_create_issue", "linear_add_comment", "linear_update_status"].includes(t.name),
    );
});

test("descriptions end with a valid example and route between lookup, search and listing", () => {
  for (const t of provider().tools) {
    expect(t.description).toEndWith(` Example arguments: ${JSON.stringify(t.example)}`);
    expect(t.parameters.additionalProperties).toBe(false);
    expect(t.parameters.examples).toEqual([t.example]);
  }
  const description = (name: string) =>
    provider().tools.find((t: any) => t.name === name).description;
  expect(description("linear_get_issue")).toContain("linear_search_issue_titles");
  expect(description("linear_search_issue_titles")).toContain("linear_list_open_issues");
  expect(description("linear_list_open_issues")).toContain("without a project");
  expect(description("linear_create_issue")).toContain("a team key alone is enough");
  expect(description("linear_add_comment")).toContain(
    "Nothing is posted until the requester confirms",
  );
});

test("instructions explain teams, projects, keys, paging, ambiguity and confirmation", () => {
  const p = provider();
  for (const phrase of [
    "Teams own issues",
    "an issue can have no project",
    "read it with linear_get_issue and never search for it",
    "call linear_list_open_issues directly",
    "an empty project or project list does not mean a team has no open work",
    "pass next_cursor as after",
    "ask the user one focused question",
  ])
    expect(p.instructions).toContain(phrase);
  for (const phrase of [
    "only draft a proposal",
    "only after the requester confirms in this thread",
    "the connection is read-only",
  ])
    expect(p.write_instructions).toContain(phrase);
});

test("shared cases match the Zod inputs", () => {
  for (const { tool: name, args, valid } of cases.cases)
    expect([name, args, input(name).safeParse(args).success]).toEqual([name, args, valid]);
  for (const name of Object.keys(BINDINGS)) {
    expect(cases.cases.some((c) => c.tool === name && c.valid)).toBe(true);
    expect(cases.cases.some((c) => c.tool === name && !c.valid)).toBe(true);
  }
});

test("linear_get_issue keeps its meaning: only the standalone lookup may use the name", () => {
  const decl = (operation: string) =>
    defineTools({
      plugin,
      displayName: "Linear",
      description: "Linear issues.",
      tools: [
        tool({
          name: "get_issue",
          operation: operation as any,
          access: "read",
          capabilities: ["linear"],
          description: "Read one issue by key.",
          input: z.strictObject({ identifier: z.string().describe("Issue key.") }),
          example: { identifier: "ENG-42" },
        }),
      ],
    });
  expect(() => decl("issue")).not.toThrow();
  expect(() => decl("Search")).toThrow("linear_get_issue is reserved for linear/issue");
});

test("the manifest is deterministic", () => {
  expect(toolManifest([linear])).toBe(toolManifest([linear]));
});
