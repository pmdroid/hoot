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

test("the portable archive grants only two fixed read POST routes with host-held credentials", () => {
  expect(access.origins).toEqual(["https://api.exa.ai"]);
  expect(Object.keys(access.operations)).toEqual(["connection", "search"]);
  for (const entry of Object.values(access.operations)) {
    expect(entry).toMatchObject({
      access: "read",
      method: "POST",
      origin: "https://api.exa.ai",
      route: "/search",
      body: true,
    });
  }
  expect(access.credential.headers).toEqual([{ name: "x-api-key", field: "api_key", prefix: "" }]);
  expect(manifest.setup.plugins[0].actions).toContainEqual({
    id: "test",
    label: "Test connection",
    operation: "connection",
  });
});

test("queries and the setup test cannot override destination, key, or request limits", () => {
  const overrides = { url: "https://outside.example", apiKey: "not-a-key", numResults: 500 };
  expect(run("search", { ...overrides, query: " public standard " }).call).toEqual({
    operation: "search",
    params: {},
    query: {},
    body: {
      query: "public standard",
      type: "auto",
      numResults: 5,
      contents: { text: false, highlights: { maxCharacters: 420 } },
    },
  });
  expect(run("connection", { ...overrides, query: "ignored" }).call.body).toMatchObject({
    query: "W3C Web standards documentation",
    numResults: 1,
  });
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
  const value = run("search", args, [response]);
  expect(Object.keys(value)).toEqual(["done"]);
  expect(value.done.data).toEqual({
    results: [
      {
        title: "‹title›",
        url: "https://example.com/a",
        highlight: "é".repeat(210),
      },
    ],
  });
  expect(() => run("connection", {}, [{ error: "invalid" }])).toThrow("did not return");
});
