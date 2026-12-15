import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { expect, test } from "bun:test";
import { agentManifest, defineAgent, defineAgentPlugin, STATUSES } from "./agents";
import contract from "./fixtures/agent/agent";
import fixture from "./fixtures/agent/index";
import fixtureSetup from "./fixtures/agent/setup";
import fixtureTools from "./fixtures/agent/tools";
import { setupManifest } from "./setup";
import { toolManifest } from "./tools";

const REQUEST = "6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10";
const args = { prompt: "Fix the failing checkout test.", target: "acme/shop", request_id: REQUEST };
const start = (results: any[] = [], input: Record<string, any> = args) =>
  fixture.run({ operation: "start", args: input, results });

test("start plans one launch body carrying the exact prompt and target", () => {
  expect(fixture.operations).toEqual(["start", "status"]);
  expect(start()).toEqual({
    launch: {
      body: {
        client_task_id: REQUEST,
        instructions: args.prompt,
        repository: args.target,
        auto_pr: false,
      },
    },
  });
  const response = {
    id: REQUEST,
    run: { id: "run_1", state: "QUEUED" },
    web_url: "https://agents.example/t/1",
    key: "x",
  };
  expect(start([response])).toEqual({
    done: {
      data: {
        ids: { task: REQUEST, run: "run_1" },
        status: "queued",
        link: "https://agents.example/t/1",
      },
      link: "",
    },
  });
  expect(() => start([response, response])).toThrow("Invalid agent step");
  // A response for another client task ID is not this launch.
  expect(() => start([{ ...response, id: "other" }])).toThrow();
});

test("the fixture accepts only owner/name repository targets", () => {
  for (const target of ["x/y", "a-b/c.d_e", "a".repeat(39) + "/" + "x".repeat(100)])
    expect(start([], { ...args, target })).toHaveProperty("launch.body.repository", target);
  for (const target of [
    "",
    "acme",
    "acme/",
    "/shop",
    "a/b/c",
    "a/..",
    "-a/b",
    "a-/b",
    "a/b c",
    "a/" + "x".repeat(101),
  ])
    expect(() => start([], { ...args, target })).toThrow();
});

test("status projects every declared read into a normalized state", () => {
  const ids = { task: REQUEST, run: "run_1" };
  const status = (...results: any[]) =>
    fixture.run({ operation: "status", args: { ids }, results });
  const items = {
    data: [
      { type: "message", role: "assistant", text: "Opened a fix." },
      { type: "tool_output", text: "raw tool output" },
      { type: "reasoning", text: "hidden" },
    ],
  };
  expect(status({ state: "DONE" }, items)).toEqual({
    done: { data: { status: "completed", summary: "Opened a fix." }, link: "" },
  });
  expect(status({ state: "NEEDS_INPUT" }, { data: [] })).toEqual({
    done: { data: { status: "waiting" }, link: "" },
  });
  expect(() => status({ state: "WEIRD" }, items)).toThrow();
  // Status never plans a request: the host already performed the reads.
  expect(() => status()).toThrow();
  expect(() => status({}, {}, {}, {})).toThrow("Invalid agent step");
  for (const bad of [
    { task: "../x" },
    {},
    { "Bad-Name": "x" },
    { a: "1", b: "2", c: "3", d: "4", e: "5" },
  ])
    expect(() =>
      fixture.run({ operation: "status", args: { ids: bad }, results: [{ state: "DONE" }] }),
    ).toThrow();
  expect(() =>
    fixture.run({ operation: "status", args: { ids, task_id: "x" }, results: [{ state: "DONE" }] }),
  ).toThrow();
});

test("launch arguments, bodies and results are checked", () => {
  expect(start([], { ...args, prompt: "é".repeat(4000) })).toHaveProperty("launch");
  for (const input of [
    {},
    { ...args, prompt: "" },
    { ...args, prompt: " " },
    { prompt: "x".repeat(4001), target: "a/b", request_id: REQUEST },
    { prompt: args.prompt, target: "a/b" },
    { ...args, request_id: "not-a-uuid" },
    { ...args, request_id: REQUEST.toUpperCase() },
    { ...args, extra: 1 },
  ])
    expect(() => start([], input)).toThrow("Invalid agent step");
  const plugin = (plan: any, project: any = () => ({ ids: { task: "t" }, status: "queued" })) =>
    defineAgentPlugin("sample", {
      start: { plan, project },
      status: { project: () => ({}) as any },
    });
  for (const body of [
    [],
    null,
    { prompt: "rewritten", repo: args.target },
    { prompt: args.prompt },
    { prompt: args.prompt, repo: args.target, n: Infinity },
    { prompt: args.prompt, repo: args.target, pad: "é".repeat(8192) },
  ])
    expect(() => plugin(() => body).run({ operation: "start", args, results: [] })).toThrow(
      "Invalid launch body",
    );
  for (const result of [
    { ids: { task: "t" }, status: "done" },
    { ids: { task: "a b" }, status: "queued" },
    { ids: {}, status: "queued" },
    { task_id: "t", status: "queued" },
    { ids: { task: "t" }, status: "queued", link: "http://insecure" },
    { ids: { task: "t" }, status: "queued", summary: "" },
    { ids: { task: "t" }, status: "queued", summary: "x".repeat(1501) },
    { ids: { task: "t" }, status: "queued", link: "https://" + "x".repeat(505) },
  ])
    expect(() =>
      plugin(
        () => args,
        () => result,
      ).run({ operation: "start", args, results: [{}] }),
    ).toThrow("Invalid agent result");
  expect(() => fixture.run({ operation: "cancel", args, results: [] })).toThrow();
  expect(STATUSES).toEqual(["queued", "running", "waiting", "completed", "failed", "cancelled"]);
});

test("contracts bind the shared setup key, one channel and one target", () => {
  expect(contract).toEqual({
    id: "agent_fixture",
    name: "Agent fixture",
    api: "https://agents.example",
    start: "/v1/tasks",
    status: ["/v1/tasks/{task}/runs/{run}", "/v1/tasks/{task}/runs/{run}/items"],
    headers: { "Fixture-Version": "tasks=v1" },
    web: "https://agents.example/tasks/",
    side_effects: "The agent may push a branch and open a pull request in the target repository.",
    target_format: "repository",
    auth: "agent_fixture_key",
    fields: { channel: "channel", target: "repository", expires: "expiresOn" },
  });
  // The key is the shared SDK API-key form. Setup holds no endpoint.
  expect(fixtureSetup.entry.auth).toEqual([
    expect.objectContaining({ id: "agent_fixture_key", kind: "apiKey" }),
  ]);
  expect(JSON.stringify(fixtureSetup.entry)).not.toContain("agents.example");
  expect(JSON.parse(agentManifest([contract]))).toEqual({ version: 1, agents: [contract] });
  expect(() => agentManifest([contract, contract])).toThrow();

  const good = {
    plugin: fixture,
    setup: fixtureSetup,
    name: "Sample",
    api: "https://api.sample.dev",
    start: "/v1/runs",
    status: ["/v1/runs/{run}"],
    web: "https://sample.dev/runs/",
    sideEffects: "Opens a pull request.",
    fields: { channel: "channel", target: "repository" },
    targetFormat: "repository" as const,
  };
  expect(defineAgent(good).fields).toEqual({ channel: "channel", target: "repository" });
  expect(defineAgent({ ...good, targetFormat: "slug" }).target_format).toBe("slug");
  expect(defineAgent(good).headers).toEqual({});
  // Nested paths with several remote IDs, and reviewed version headers.
  expect(
    defineAgent({
      ...good,
      status: ["/v1/agents/{agent}/runs/{run}", "/v1/agents/{agent}/runs/{run}/items"],
      headers: { "OpenAI-Beta": "agents=v1", Accept: "application/json" },
    }),
  ).toMatchObject({
    status: ["/v1/agents/{agent}/runs/{run}", "/v1/agents/{agent}/runs/{run}/items"],
    headers: { Accept: "application/json", "OpenAI-Beta": "agents=v1" },
  });
  const other = defineAgentPlugin("other", {
    start: { plan: (a) => ({ ...a }), project: () => ({ ids: { task: "t" }, status: "queued" }) },
    status: { project: () => ({ status: "running" }) },
  });
  for (const bad of [
    { api: "http://api.sample.dev" },
    { api: "https://api.sample.dev/v1" },
    { api: "https://user@api.sample.dev" },
    { start: "v1/runs" },
    { start: "//other.example" },
    { start: "/v1/../admin" },
    { start: "/v1/runs?x=1" },
    { start: "/v1/runs/" },
    // Status paths: whole-segment placeholders, 1-3 paths, at most 4 IDs.
    { status: "/v1/runs/{run}" },
    { status: [] },
    { status: ["/v1/runs"] },
    { status: ["/v1/runs/"] },
    { status: ["/v1/runs/{run}x"] },
    { status: ["/v1/runs/{Run}"] },
    { status: ["/v1/runs/{run}/{run}"] },
    { status: ["/v1/../{run}"] },
    { status: ["/v1//{run}"] },
    { status: ["/v1/runs/{run}?x=1"] },
    { status: ["/v1/{a}", "/v1/{a}", "/v1/{b}"] },
    { status: ["/v1/{a}", "/v2/{a}", "/v3/{a}", "/v4/{a}"] },
    { status: ["/{a}/{b}/{c}/{d}/{e}"] },
    // Headers: fixed, non-secret and never host-owned.
    { headers: { Authorization: "Bearer x" } },
    { headers: { "X-Api-Key": "x" } },
    { headers: { "X-Auth-Token": "x" } },
    { headers: { Cookie: "a=b" } },
    { headers: { Host: "evil.example" } },
    { headers: { "Content-Type": "text/plain" } },
    { headers: { "Idempotency-Key": "x" } },
    { headers: { "X-Forwarded-Host": "evil.example" } },
    { headers: { "Bad Name": "x" } },
    { headers: { "X-Version": "a\r\nX-Injected: 1" } },
    { headers: { "X-Version": "" } },
    { headers: { "X-Version": 1 } },
    { headers: { "X-Version": "v1", "x-version": "v2" } },
    { headers: { A: "1", B: "1", C: "1", D: "1", E: "1" } },
    { web: "https://sample.dev" },
    { web: "javascript:alert(1)/" },
    { sideEffects: "" },
    { name: "x".repeat(49) },
    { targetFormat: "url" },
    { plugin: other },
    { extra: true },
    // The channel must be the host's required Slack channel picker.
    { fields: { channel: "repository", target: "repository" } },
    { fields: { channel: "expiresOn", target: "repository" } },
    // The target must always be present. An optional field cannot be one.
    { fields: { channel: "channel", target: "expiresOn" } },
    { fields: { channel: "channel", target: "missing" } },
    { fields: { channel: "channel", target: "repository", expires: "channel" } },
    { fields: { channel: "channel", target: "repository", other: "x" } },
  ])
    expect(() => defineAgent({ ...good, ...(bad as any) })).toThrow("Invalid agent contract");
});

test("fixture tools use the host-fixed names and agents capability", () => {
  const manifest = JSON.parse(toolManifest([fixtureTools]));
  const tools = manifest.providers[0].tools;
  expect(tools.map((t: any) => [t.name, t.operation, t.access, t.capabilities])).toEqual([
    ["agent_fixture_start_task", "start", "write", ["agents"]],
    ["agent_fixture_task_status", "status", "read", ["agents"]],
  ]);
});

test("the checked-in Apps fixture matches the declared setup", async () => {
  const file = await Bun.file(`${import.meta.dir}/fixtures/agent/manifest.json`).text();
  expect(setupManifest([fixtureSetup])).toBe(file);
  const dir = await mkdtemp(join(tmpdir(), "hoot-agents-"));
  try {
    const output = join(dir, "agents.json");
    const build = Bun.spawnSync([process.execPath, "agent-build.ts", output, "--fixtures"], {
      cwd: import.meta.dir,
    });
    expect(build.exitCode).toBe(0);
    expect(await Bun.file(output).json()).toEqual({
      version: 1,
      agents: [contract],
      setup: JSON.parse(file),
    });
  } finally {
    await rm(dir, { recursive: true });
  }
});
