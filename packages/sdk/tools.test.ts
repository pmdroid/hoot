import { expect, test } from "bun:test";
import { definePlugin, defineRestPlugin } from "./index";
import { LIMITS, MANIFEST_VERSION, defineTools, tool, toolManifest, z } from "./tools";
import datadog from "../../plugins/datadog/tools";
import graphql from "./fixtures/graphql/tools";
import graphqlPlanner from "./fixtures/graphql/index";
import memo from "./fixtures/memo/tools";
import cases from "./fixtures/tool-cases.json";

const manifest = () => JSON.parse(toolManifest([datadog, graphql, memo]));
const advertised = () => manifest().providers.flatMap((p: any) => p.tools);

const planner = defineRestPlugin("sample", {
  items: { plan: (args) => ({ limit: args.limit ?? 5 }), project: (data) => ({ n: data.length }) },
  account: { project: (data) => ({ name: data.name }) },
});

const items = (overrides: Record<string, unknown> = {}) =>
  tool({
    name: "list_items",
    operation: "items",
    access: "read",
    capabilities: ["sample"],
    description: "List open items. Use sample_account for the connected account.",
    input: z.strictObject({
      limit: z.number().int().min(1).max(10).optional().describe("Items to return, 1 to 10."),
    }),
    example: { limit: 3 },
    ...overrides,
  } as any);

const provider = (overrides: Record<string, unknown> = {}) =>
  defineTools({
    plugin: planner,
    displayName: "Sample",
    description: "Items from the sample service.",
    tools: [items()],
    ...overrides,
  } as any);

test("REST and GraphQL fixtures produce prefixed tools bound to planner operations", () => {
  const m = manifest();
  expect(m.version).toBe(MANIFEST_VERSION);
  expect(m.providers.map((p: any) => p.id)).toEqual(["datadog", "graphql_fixture", "memo_fixture"]);
  expect(m.providers.map((p: any) => p.operations)).toEqual([
    [
      "alerts",
      "history",
      "log_counts",
      "logs",
      "metrics",
      "monitor",
      "monitors",
      "setup_validate",
      "traces",
    ],
    ["Comment", "Search"],
    ["count", "save"],
  ]);
  expect(advertised().map((t: any) => [t.name, t.operation, t.access])).toEqual([
    ["datadog_count_logs", "log_counts", "read"],
    ["datadog_count_logs_range", "log_counts", "read"],
    ["datadog_get_monitor", "monitor", "read"],
    ["datadog_list_alerting_monitors", "alerts", "read"],
    ["datadog_list_monitors", "monitors", "read"],
    ["datadog_query_metrics", "metrics", "read"],
    ["datadog_query_metrics_range", "metrics", "read"],
    ["datadog_search_events", "history", "read"],
    ["datadog_search_logs", "logs", "read"],
    ["datadog_search_logs_range", "logs", "read"],
    ["datadog_search_traces", "traces", "read"],
    ["datadog_search_traces_range", "traces", "read"],
    ["graphql_fixture_comment", "Comment", "write"],
    ["graphql_fixture_search_issues", "Search", "read"],
    ["memo_fixture_count_words", "count", "read"],
    ["memo_fixture_save", "save", "write"],
    ["memo_fixture_tally", "count", "read"],
  ]);
  const gql = m.providers[1];
  expect(gql.display_name).toBe("GraphQL fixture");
  expect(gql.instructions).toContain("Search before answering");
  expect(gql.write_instructions).toContain("Draft a comment only");
  expect(m.providers[0].write_instructions).toBeUndefined();
  expect(gql.legacy).toEqual([
    { name: "graphql_fixture_find_issues", tool: "graphql_fixture_search_issues" },
  ]);
});

test("every example is in the description Rig sends and validates against the generated schema", () => {
  for (const t of advertised()) {
    expect(t.description.endsWith(` Example arguments: ${JSON.stringify(t.example)}`)).toBe(true);
    expect(t.parameters.examples).toEqual([t.example]);
    expect(t.parameters.additionalProperties).toBe(false);
    const fromSchema = z.fromJSONSchema(t.parameters);
    expect(fromSchema.safeParse(t.example).success).toBe(true);
    for (const [field, spec] of Object.entries<any>(t.parameters.properties))
      expect(spec.description, `${t.name}.${field}`).toBeTruthy();
  }
});

test("generated schemas and Zod agree with the host on shared argument cases", () => {
  const byName = new Map(advertised().map((t: any) => [t.name, t]));
  const source = new Map(
    [datadog, graphql, memo].flatMap((p) =>
      p.tools.map((t) => [`${p.id}_${t.name}`, t.input] as const),
    ),
  );
  for (const c of cases.cases) {
    const t: any = byName.get(c.tool);
    expect(t, c.tool).toBeDefined();
    const label = `${c.tool} ${JSON.stringify(c.args)}`;
    expect(source.get(c.tool)!.safeParse(c.args).success, label).toBe(c.valid);
    expect(z.fromJSONSchema(t.parameters).safeParse(c.args).success, label).toBe(c.valid);
  }
});

test("the manifest is deterministic and independent of declaration order", () => {
  const first = toolManifest([datadog, graphql]);
  expect(toolManifest([graphql, datadog])).toBe(first);
  expect(toolManifest([datadog, graphql])).toBe(first);
  expect(first.endsWith("\n")).toBe(true);
});

test("the manifest carries only metadata", () => {
  const text = toolManifest([datadog, graphql, memo]);
  const keys = new Set<string>();
  const walk = (v: unknown) => {
    if (Array.isArray(v)) v.forEach(walk);
    else if (v && typeof v === "object")
      for (const [k, x] of Object.entries(v)) {
        keys.add(k);
        walk(x);
      }
  };
  const m = JSON.parse(text);
  walk(m.providers.map(({ tools, ...p }: any) => p));
  expect([...keys].sort()).toEqual([
    "description",
    "display_name",
    "id",
    "instructions",
    "legacy",
    "name",
    "operations",
    "tool",
    "write_instructions",
  ]);
  const toolKeys = new Set(advertised().flatMap((t: any) => Object.keys(t)));
  expect([...toolKeys].sort()).toEqual([
    "access",
    "capabilities",
    "description",
    "example",
    "local_name",
    "name",
    "operation",
    "output",
    "parameters",
  ]);
  expect(text).not.toMatch(/=>|function|token|secret|password/i);
});

test("the stable operation binding survives a rename through legacy names", () => {
  const renamed = provider({
    tools: [items({ name: "open_items" })],
    legacy: { sample_list_items: "open_items" },
  });
  const m = JSON.parse(toolManifest([renamed]));
  expect(m.providers[0].tools.map((t: any) => [t.name, t.operation])).toEqual([
    ["sample_open_items", "items"],
  ]);
  expect(m.providers[0].legacy).toEqual([{ name: "sample_list_items", tool: "sample_open_items" }]);
});

test("invalid declarations are rejected", () => {
  const bad: [string, () => unknown][] = [
    ["missing description", () => items({ description: " " })],
    ["unsupported access", () => items({ access: "admin" })],
    ["no capabilities", () => items({ capabilities: [] })],
    ["bad local name", () => items({ name: "List-Items" })],
    ["self-embedded example", () => items({ description: "List items. Example arguments: {}" })],
    ["non-object input", () => items({ input: z.string() })],
    ["example not an object", () => items({ example: [] })],
    ["unknown operation", () => provider({ tools: [items({ operation: "delete" })] })],
    ["duplicate tool", () => provider({ tools: [items(), items()] })],
    ["reserved provider", () => provider({ plugin: { id: "slack", operations: ["items"] } })],
    [
      "reserved tool",
      () =>
        provider({
          plugin: { id: "linear", operations: ["items"] },
          tools: [items({ name: "get_issue" })],
        }),
    ],
    [
      "planner without operations",
      () =>
        provider({
          plugin: definePlugin({ id: "gql", run: () => ({ done: { data: 1, link: "" } }) }),
        }),
    ],
    ["missing provider description", () => provider({ description: "" })],
    ["multi-line display name", () => provider({ displayName: "A\nB" })],
    [
      "oversized instructions",
      () => provider({ instructions: "x".repeat(LIMITS.instructions + 1) }),
    ],
    ["control characters", () => provider({ instructions: "use \u0007 this" })],
    [
      "write instructions without a write tool",
      () => provider({ writeInstructions: "Confirm drafts." }),
    ],
    [
      "oversized write instructions",
      () => provider({ writeInstructions: "x".repeat(LIMITS.instructions + 1) }),
    ],
    ["empty tool list", () => provider({ tools: [] })],
    ["hand-built tool", () => provider({ tools: [{ ...items() }] })],
    [
      "non-strict input",
      () =>
        provider({
          tools: [items({ input: z.object({ a: z.string().describe("A") }), example: { a: "x" } })],
        }),
    ],
    [
      "undescribed field",
      () =>
        provider({
          tools: [items({ input: z.strictObject({ a: z.string() }), example: { a: "x" } })],
        }),
    ],
    [
      "unrepresentable schema",
      () =>
        provider({
          tools: [items({ input: z.strictObject({ a: z.date().describe("A") }), example: {} })],
        }),
    ],
    [
      "transformed input",
      () =>
        provider({
          tools: [
            items({
              input: z.strictObject({ a: z.string().transform(Number).describe("A") }),
              example: { a: "1" },
            }),
          ],
        }),
    ],
    ["example fails schema", () => provider({ tools: [items({ example: { limit: 11 } })] })],
    [
      "oversized example",
      () =>
        provider({
          tools: [
            items({
              input: z.strictObject({ a: z.string().describe("A") }),
              example: { a: "x".repeat(LIMITS.example) },
            }),
          ],
        }),
    ],
    [
      "example with undefined",
      () => provider({ tools: [items({ example: { limit: undefined } })] }),
    ],
    ["legacy still advertised", () => provider({ legacy: { sample_list_items: "list_items" } })],
    ["legacy to unknown tool", () => provider({ legacy: { sample_old: "missing" } })],
    ["legacy reserved", () => provider({ legacy: { linear_get_issue: "list_items" } })],
    ["non-object output", () => items({ output: z.string() })],
    [
      "non-strict output",
      () => provider({ tools: [items({ output: z.looseObject({ n: z.number() }) })] }),
    ],
    [
      "unbounded output array",
      () => provider({ tools: [items({ output: z.strictObject({ n: z.array(z.string()) }) })] }),
    ],
    [
      "unsupported output type",
      () =>
        provider({
          tools: [items({ output: z.strictObject({ n: z.union([z.string(), z.number()]) }) })],
        }),
    ],
    ["duplicate provider", () => toolManifest([provider(), provider()])],
    ["hand-built provider", () => toolManifest([{ ...provider() }])],
  ];
  for (const [label, declare] of bad) expect(declare, label).toThrow(/Invalid tool declaration/);
});

test("plugins list operations without changing existing GraphQL plugins", () => {
  expect(planner.operations).toEqual(["items", "account"]);
  const gql = definePlugin({
    id: "gql",
    operations: ["Search"],
    run: () => ({ done: { data: 1, link: "" } }),
  });
  expect(gql.operations).toEqual(["Search"]);
  expect(Object.isFrozen(gql.operations)).toBe(true);
  expect(
    definePlugin({ id: "legacy", run: () => ({ done: { data: 1, link: "" } }) }).operations,
  ).toBeUndefined();
  for (const operations of [["a", "a"], ["bad-op"], "Search"])
    expect(() =>
      definePlugin({ id: "gql", operations, run: () => ({ done: { data: 1, link: "" } }) } as any),
    ).toThrow();
});

test("the GraphQL fixture planner runs the operation a tool binds", () => {
  const search = graphql.tools.find((t) => t.name === "search_issues")!;
  const step: any = graphqlPlanner.run({
    operation: search.operation,
    args: search.example,
    results: [],
  });
  expect(step.request.operation).toBe("Search");
  expect(step.request.variables).toEqual({ title: "checkout timeout" });
  expect(graphqlPlanner.run({ operation: "Search", args: {}, results: [{ ok: 1 }] })).toEqual({
    done: { data: { ok: 1 }, link: "" },
  });
});

test("output schemas are strict, bounded and in the manifest", () => {
  const count = manifest().providers[2].tools[0];
  expect(count.output).toEqual({
    type: "object",
    properties: {
      words: { type: "integer", minimum: 0, maximum: Number.MAX_SAFE_INTEGER },
      longest: { type: "string", maxLength: 500 },
    },
    required: ["words", "longest"],
    additionalProperties: false,
  });
  const nested = provider({
    tools: [
      items({
        output: z.strictObject({
          items: z.array(z.strictObject({ id: z.string(), note: z.string().nullable() })).max(5),
        }),
      }),
    ],
  });
  const out = JSON.parse(toolManifest([nested])).providers[0].tools[0].output;
  expect(out.properties.items.maxItems).toBe(5);
  expect(out.properties.items.items.properties.note.type).toEqual(["string", "null"]);
  // Tools without an output schema keep their Rust host binding.
  expect(manifest().providers[1].tools[0].output).toBeUndefined();
});
