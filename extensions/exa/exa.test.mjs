import { expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { runInNewContext } from "node:vm";

const archive = JSON.parse(readFileSync(new URL("exa.hoot", import.meta.url), "utf8"));
const manifest = archive["manifest.json"];
const [access] = manifest.access.plugins;

function run(operation, args, results = []) {
  return JSON.parse(
    runInNewContext(
      archive["plugin.js"] + "\nJSON.stringify(hootRun(JSON.parse(input)))",
      {
        input: JSON.stringify({ operation, args, results }),
      },
      { timeout: 1000 },
    ),
  );
}

test("the portable archive gives the host a fixed discovery transport and fences both curated MCP operations", () => {
  expect(access.origins).toEqual(["https://mcp.exa.ai"]);
  expect(Object.keys(access.operations)).toEqual(["connection", "search"]);
  for (const entry of Object.values(access.operations)) {
    expect(entry).toMatchObject({
      access: "read",
      method: "POST",
      origin: "https://mcp.exa.ai",
      route: "/mcp",
      mcp: "auto",
      mcp_tool: "web_search_exa",
      body: true,
      query: [],
    });
  }
  expect(access.operations.search.public_citations).toBe(true);
  expect(access.operations.connection).not.toHaveProperty("public_citations");
  expect(access.credential.headers).toEqual([{ name: "x-api-key", field: "api_key", prefix: "" }]);
  const setup = manifest.setup.plugins[0];
  expect(setup.auth).toContainEqual(
    expect.objectContaining({ id: "exa", kind: "apiKey" }),
  );
  expect(setup.guide).toContain(
    "After connecting, use MCP tool catalog to review the tools Exa advertises for your key. Discovery grants no access.",
  );
  expect(setup.actions).toContainEqual({
    id: "test",
    label: "Test connection",
    operation: "connection",
  });
});

test("queries and the setup test cannot override destination, key, or request limits", () => {
  const overrides = { url: "https://outside.example", apiKey: "not-a-key", numResults: 500 };
  const search = run("search", {
    ...overrides,
    query: " public standard ",
    name: "web_fetch_exa",
  }).call;
  expect(search).toMatchObject({
    operation: "search",
    params: {},
    query: {},
    body: {
      jsonrpc: "2.0",
      id: 1,
      method: "tools/call",
      params: { name: "web_search_exa", arguments: { query: "public standard", numResults: 5 } },
    },
  });
  expect(search.body.params.arguments).toEqual({ query: "public standard", numResults: 5 });
  expect(run("connection", { ...overrides, query: "ignored" }).call.body.params).toMatchObject({
    name: "web_search_exa",
    arguments: { query: "W3C Web standards documentation", numResults: 1 },
  });
  for (const operation of ["tools/list", "web_fetch_exa", "agent_run", "deep_search"]) {
    expect(() => run(operation, {})).toThrow("Unknown HTTP operation");
  }
  for (const query of ["", "x\u0000y", "abc\u202e", "é".repeat(161)]) {
    expect(() => run("search", { query })).toThrow("public search");
  }
});

test("projection strips unsafe links and limits untrusted strings, without fetching any result", () => {
  const args = { query: "official public documentation" };
  const response = {
    raw: "do not return metadata",
    results: [
      { url: "https://real.example.com@localhost/", title: "Spoof" },
      { url: "https://example.com/|then", title: "Markup" },
      { url: "http://example.com/insecure" },
      { url: "https://123.123.123.123/" },
      {
        url: "https://example.com/a",
        title: "<title>\u202e",
        highlights: ["é".repeat(500)],
        text: "raw",
      },
      { url: "https://example.com/b", title: "Outside cap" },
    ],
  };
  const value = run("search", args, [
    { jsonrpc: "2.0", id: 1, result: { structuredContent: response, content: [] } },
  ]);
  expect(Object.keys(value)).toEqual(["done"]);
  expect(value.done.data).toEqual({
    results: [
      {
        title: "‹title›",
        citation: "https://example.com/a",
        highlight: "é".repeat(210),
      },
    ],
  });
  expect(() => run("connection", {}, [{ error: "invalid" }])).toThrow("Invalid or unsuccessful");
});

test("MCP errors and unknown text formats are not exposed as citations or a successful test", () => {
  const wrap = (result) => ({ jsonrpc: "2.0", id: 1, result });
  const args = { query: "a public topic" };
  expect(() =>
    run("search", args, [
      wrap({ isError: true, content: [{ type: "text", text: "raw upstream error" }] }),
    ]),
  ).toThrow("Invalid or unsuccessful");
  expect(() =>
    run("connection", {}, [
      wrap({ content: [{ type: "text", text: "Unknown provider message" }] }),
    ]),
  ).toThrow("valid search results");
  expect(() =>
    run("search", args, [wrap({ structuredContent: { results: false }, content: [] })]),
  ).toThrow("valid search results");
});
