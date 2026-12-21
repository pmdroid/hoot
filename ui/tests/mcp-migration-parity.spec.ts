import { expect, test } from "@playwright/test";
import datadog from "../../plugins/datadog/access";
import github from "../../plugins/github/access";
import linear from "../../plugins/linear/access";
import sentry from "../../plugins/sentry/access";
import starters from "../../src/settings/mcp-starters.json" with { type: "json" };

type Declaration = {
  origins: readonly string[];
  operations: Readonly<Record<string, { mcp?: string; mcp_tool?: string; route: string }>>;
};

const starter = (id: string) => {
  const row = starters.find((entry) => entry.id === id);
  if (!row) throw new Error(`Missing native MCP preset for ${id}`);
  return row;
};

const transports = (declaration: Declaration) =>
  new Set(Object.values(declaration.operations).map((op) => (op.mcp ? "mcp" : "http")));

test("MCP presets are separate from the scoped bundled integrations", () => {
  for (const declaration of [datadog, linear, sentry])
    expect(transports(declaration)).toEqual(new Set(["mcp", "http"]));

  expect(starter("linear").endpoints[0]?.url).toBe("https://mcp.linear.app/mcp");
  expect(linear.credential.kind).toBe("host_authorization");
  expect(linear.operations.issue).toMatchObject({ route: "/mcp/readonly", mcp_tool: "get_issue" });
  expect(linear.operations.issueCreate).toMatchObject({ route: "/graphql", access: "write" });

  expect(starter("github").endpoints[0]?.url).toBe("https://api.githubcopilot.com/mcp/");
  expect(transports(github)).toEqual(new Set(["http"]));
  expect(github.origins).toEqual(["https://api.github.com"]);
  expect(github.credential.kind).toBe("private_key");
  expect(github.connection).toMatchObject({
    resource: "owner",
    exchange_body: { permissions: { contents: "read", issues: "read", pull_requests: "read" } },
  });
  expect(github.operations.pull).toMatchObject({
    origin: "https://api.github.com",
    route: "/repos/{owner}/{repo}/pulls/{number}",
    method: "GET",
  });
  expect(github.operations.jobs.route).toContain("/actions/runs/");

  expect(starter("sentry").endpoints[0]?.url).toBe("https://mcp.sentry.dev/mcp");
  expect(sentry.operations.projects).toMatchObject({
    mcp_tool: "find_projects",
    credential_prefix: "Sentry-Bearer ",
  });
  expect(sentry.operations.issues.query).toContain("environment");
  expect(sentry.operations.environment.origin).toBe("https://sentry.io");

  expect(starter("datadog").endpoints.find(({ label }) => label === "EU1")?.url).toBe(
    "https://mcp.datadoghq.eu/v1/mcp",
  );
  expect(datadog.credential).toMatchObject({
    kind: "api_key",
    headers: [
      { name: "DD-API-KEY", field: "api_key" },
      { name: "DD-APPLICATION-KEY", field: "application_key" },
    ],
  });
  expect(datadog.operations.monitors).toMatchObject({
    route: "/api/unstable/mcp-server/mcp",
    mcp_tool: "search_datadog_monitors",
  });
  expect(datadog.operations.logs).toMatchObject({
    route: "/api/v2/logs/events/search",
    access: "read",
  });

  expect(starter("exa").endpoints).toEqual([{ label: "Exa", url: "https://mcp.exa.ai/mcp" }]);
});
