import { expect, test } from "@playwright/test";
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
  expect(starter("linear").endpoints[0]?.url).toBe("https://mcp.linear.app/mcp");
  // A Linear API key goes in the Authorization header as a bearer token.
  expect(starter("linear").auth[0]).toMatchObject({
    kind: "headers",
    fields: [{ name: "Authorization", prefix: "Bearer " }],
  });

  expect(starter("github").endpoints[0]?.url).toBe("https://api.githubcopilot.com/mcp/");

  // Sentry has no bundled integration: the native connection is the only path.
  expect(starter("sentry").endpoints[0]?.url).toBe("https://mcp.sentry.dev/mcp");

  expect(starter("datadog").endpoints.find(({ label }) => label === "EU1")?.url).toBe(
    "https://mcp.datadoghq.eu/v1/mcp",
  );
  expect(starter("exa").endpoints).toEqual([{ label: "Exa", url: "https://mcp.exa.ai/mcp" }]);
});
