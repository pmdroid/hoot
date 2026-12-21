import { expect, test } from "@playwright/test";
import starters from "../../src/settings/mcp-starters.json" with { type: "json" };
import { validateMcpDirectory } from "../src/mcp-directory";

const mcpDirectory = validateMcpDirectory(starters);
const starterById = (id: string) => mcpDirectory.find((entry) => entry.id === id);

test("the MCP directory has only reviewed starter entries and inert presentation data", () => {
  expect(mcpDirectory.map(({ id }) => id)).toEqual([
    "linear",
    "datadog",
    "sentry",
    "github",
    "exa",
  ]);
  expect(starterById("unknown")).toBeUndefined();
  expect(starterById("__proto__")).toBeUndefined();

  for (const starter of mcpDirectory) {
    expect(starterById(starter.id)).toBe(starter);
    expect(starter.name).toMatch(/^[\w -]{1,40}$/);
    expect(starter.summary.length).toBeLessThanOrEqual(120);
    expect(starter.auth[0]?.kind).toBe("headers");
    expect(new Set(starter.auth.map(({ id }) => id)).size).toBe(starter.auth.length);
    for (const address of [starter.docsUrl, ...starter.endpoints.map(({ url }) => url)]) {
      const url = new URL(address);
      expect(url.protocol).toBe("https:");
      expect(url.username).toBe("");
      expect(url.password).toBe("");
      expect(url.search).toBe("");
    }
    for (const endpoint of starter.endpoints) expect(new URL(endpoint.url).hash).toBe("");
    if (starter.icon) {
      expect(Object.keys(starter.icon).sort()).toEqual(["color", "path"]);
      expect(starter.icon.path.length).toBeLessThanOrEqual(4096);
      expect(starter.icon.path).toMatch(/^[Mm][MmZzLlHhVvCcSsQqTtAa0-9eE.,+\-\s]+$/);
      expect(starter.icon.color).toMatch(/^#[0-9A-F]{6}$/);
    }
  }
});

test("MCP presets keep credential headers and regional destinations explicit", () => {
  const find = (id: string) => {
    const entry = starterById(id);
    if (!entry) throw new Error(`Missing starter: ${id}`);
    return entry;
  };
  expect(find("linear").endpoints[0]?.url).toBe("https://mcp.linear.app/mcp");
  expect(find("github").endpoints[0]?.url).toBe("https://api.githubcopilot.com/mcp/");
  expect(find("sentry").endpoints[0]?.url).toBe("https://mcp.sentry.dev/mcp");
  expect(find("exa").endpoints[0]?.url).toBe("https://mcp.exa.ai/mcp");
  expect(find("datadog").endpoints).toEqual([
    { label: "US1", url: "https://mcp.datadoghq.com/v1/mcp" },
    { label: "US3", url: "https://mcp.us3.datadoghq.com/v1/mcp" },
    { label: "US5", url: "https://mcp.us5.datadoghq.com/v1/mcp" },
    { label: "EU1", url: "https://mcp.datadoghq.eu/v1/mcp" },
    { label: "AP1", url: "https://mcp.ap1.datadoghq.com/v1/mcp" },
    { label: "AP2", url: "https://mcp.ap2.datadoghq.com/v1/mcp" },
    { label: "UK1", url: "https://mcp.uk1.datadoghq.com/v1/mcp" },
  ]);
  const headers = (id: string, index = 0) => {
    const profile = find(id).auth[index];
    if (profile?.kind !== "headers") throw new Error(`Missing headers: ${id}`);
    return profile.fields.map(({ name, prefix }) => [name, prefix ?? ""]);
  };
  expect(headers("linear")).toEqual([["Authorization", "Bearer "]]);
  expect(headers("datadog")).toEqual([["Authorization", "Bearer "]]);
  expect(headers("datadog", 2)).toEqual([
    ["dd-api-key", ""],
    ["dd-application-key", ""],
  ]);
  expect(headers("github")).toEqual([["Authorization", "Bearer "]]);
  expect(headers("sentry")).toEqual([["Authorization", "Sentry-Bearer "]]);
  expect(headers("exa")).toEqual([["x-api-key", ""]]);
});

test("future MCP directory seeds reject unsafe URLs, markup, auth and duplicate IDs", () => {
  const starter = starterById("linear");
  expect(starter).toBeDefined();
  if (!starter) return;
  const unsafe = [
    { ...starter, docsUrl: "javascript:alert(1)" },
    { ...starter, endpoints: [{ label: "Untrusted", url: "https://token@example.test/mcp" }] },
    {
      ...starter,
      endpoints: [{ label: "Untrusted", url: "https://example.test/mcp?token=unsafe" }],
    },
    { ...starter, icon: { path: "<svg onload=alert(1)>", color: "#123456" } },
    {
      ...starter,
      auth: [
        { kind: "headers", id: "bad", label: "API", fields: [{ name: "X-Bad\n", label: "Key" }] },
      ],
    },
    ...["Bearer\r\n", "Bearer \n", "Bearer  "].map((prefix) => ({
      ...starter,
      auth: [
        {
          kind: "headers",
          id: "bad",
          label: "API",
          fields: [{ name: "Authorization", label: "Key", prefix }],
        },
      ],
    })),
    {
      ...starter,
      auth: [
        {
          kind: "headers",
          id: "bad",
          label: "API",
          fields: [{ name: "x-api-key", label: "Key", prefix: "Bearer " }],
        },
      ],
    },
  ];
  expect(validateMcpDirectory(unsafe)).toEqual([]);
  expect(validateMcpDirectory([starter, starter, ...unsafe])).toEqual([starter]);
});
