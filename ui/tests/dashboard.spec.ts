import { desktopViewport, expectPlainDashboard } from "./desktop-shell";
import { bundled } from "./bundled";
import { resolve } from "node:path";
import { expect, test as base, type Page } from "@playwright/test";
import type { Model, LoginSession, Settings } from "../src/types";

const flash = { id: "google/gemini-2.5-flash", name: "Gemini Flash", chat: true, tools: true };
const chat = { id: "deepseek/deepseek-r1", name: "DeepSeek R1", chat: true, tools: false };
const models: Model[] = [
  flash,
  chat,
  { id: "openai/text-embedding-3-small", name: "Text Embedding", chat: false, tools: false },
  { id: "example/untrusted", name: "<img src=x onerror=alert(1)>", chat: true, tools: false },
];
const channel = { id: "C123", name: "engineering" };
const empty: Settings = {
  revision: 1,
  active: false,
  openrouter: null,
  channel: null,
};
const configured: Settings = {
  reply_mode: "mentions",
  ...empty,
  revision: 3,
  openrouter: { model: flash.id, tools: true },
};
const live = { ...configured, revision: 4, channel: channel.id, active: true };

type Api = {
  role: LoginSession["role"];
  settings: Settings;
  queue: object;
  sandboxes: object;
  extraAdmin?: boolean;
  serveModelCatalog?: boolean;
  reverifyChannel?: boolean;
  /** Answers every read of the channel's write setting, in any order. */
  channelWrites?: string;
  expectPost: (path: string, body: object | null, response: object | null, status?: number) => void;
};

// Use the production bundle. No page request, including the Slack redirect,
// reaches the network. Each test declares its expected writes in order.
const test = base.extend<{ api: Api }>({
  api: async ({ page, baseURL }, use) => {
    const origin = new URL(baseURL!).origin;
    const failures: string[] = [];
    const writes: { path: string; body: object | null; response: object | null; status: number }[] =
      [];
    const api: Api = {
      role: "owner",
      settings: empty,
      queue: {
        limits: { member_open_runs: 8, channel_open_runs: 24 },
        totals: {
          running: 0,
          queued: 0,
          waiting: 0,
          paused: 0,
          stalled: 0,
          charged: 0,
          oldest_queued_ms: null,
          refused_last_hour: 0,
          refused_by_reason: { actor_budget: 0, channel_budget: 0 },
        },
        channels: [],
        runs: [],
        truncated: false,
      },
      sandboxes: { sandboxes: [], truncated: false },
      expectPost(path, body, response, status = response === null ? 204 : 200) {
        writes.push({ path: "/api/" + path, body, response, status });
      },
    };
    page.on("pageerror", (error) => failures.push(error.message));
    await page.route("**/*", async (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname;
      const reject = () => {
        failures.push("Unexpected request: " + req.method() + " " + url.origin + path);
        return route.abort();
      };
      if (url.origin !== origin) return reject();
      if (/^\/docs\/(installation|slack|openrouter|linear|datadog|github)$/.test(path)) {
        return route.fulfill({ path: resolve(process.cwd(), "dist", path.slice(6) + ".html") });
      }
      if (path === "/" || /^\/assets\/[\w-]+\.(css|png|js|woff2)$/.test(path)) {
        const file =
          path === "/assets/app.js"
            ? "dist/app.js"
            : path === "/"
              ? "../assets/index.html"
              : ".." + path;
        return route.fulfill({ path: resolve(process.cwd(), file) });
      }
      if (path === "/auth/slack") {
        api.role = "claim";
        return route.fulfill({
          contentType: "text/html",
          body: '<meta http-equiv="refresh" content="0;url=/">',
        });
      }
      if (path === "/api/settings/workspace-guidance" && req.method() === "POST") {
        const body = req.postDataJSON() as {
          revision: number;
          instructions?: string;
          clear?: boolean;
        };
        const current = api.settings.workspace_guidance ?? { revision: 1, instructions: "" };
        if (body.revision !== (current.revision ?? 1))
          return route.fulfill({
            status: 409,
            json: { error: "Workspace guidance changed elsewhere." },
          });
        api.settings = {
          ...api.settings,
          workspace_guidance: {
            revision: (current.revision ?? 1) + 1,
            instructions: body.clear ? "" : (body.instructions ?? ""),
          },
        };
        return route.fulfill({ json: api.settings.workspace_guidance });
      }
      if (req.method() === "POST") {
        if (path === "/api/models" && api.serveModelCatalog) {
          expect.soft(req.headers()["x-csrf-token"]).toBe("test-csrf");
          expect.soft(req.headers().origin).toBe(origin);
          expect.soft(req.postDataJSON()).toEqual({});
          return route.fulfill({ json: { models } });
        }
        if (path === "/api/channel/actions" && api.channelWrites && !req.postDataJSON().writes)
          return route.fulfill({ json: { writes: api.channelWrites } });
        if (path === "/api/channel" && api.reverifyChannel && writes.length === 0) {
          expect.soft(req.headers()["x-csrf-token"]).toBe("test-csrf");
          expect.soft(req.headers().origin).toBe(origin);
          expect.soft(req.postDataJSON()).toEqual({ channel: channel.id });
          return route.fulfill({ json: channel });
        }
        const next = writes.shift();
        if (!next || next.path !== path) return reject();
        expect.soft(req.headers()["x-csrf-token"]).toBe("test-csrf");
        expect.soft(req.headers().origin).toBe(origin);
        expect.soft(req.postData() ? req.postDataJSON() : null, path).toEqual(next.body);
        if (path === "/api/claim" && next.status === 204) api.role = "owner";
        return next.response === null
          ? route.fulfill({ status: next.status })
          : route.fulfill({ status: next.status, json: next.response });
      }
      if (path === "/api/session") {
        const { role } = api;
        const owner = { actor: "U123", name: "Maya Chen", role: "owner" };
        const identity = { role, team_id: "T123" };
        return route.fulfill({
          json:
            role === "anonymous"
              ? identity
              : {
                  ...owner,
                  ...identity,
                  team: "Northstar",
                  csrf: "test-csrf",
                  slack_role: role === "claim" ? "Workspace owner or admin" : "Workspace member",
                  admins:
                    role === "owner"
                      ? api.extraAdmin
                        ? [owner, { actor: "U2", name: "Sam Lee", role: "admin" }]
                        : [owner]
                      : [],
                },
        });
      }
      if (api.role !== "owner" && api.role !== "admin") return reject();
      if (path === "/api/workspace/recall")
        return route.fulfill({ json: { current: { runs: 0, tools: [] }, daily: [] } });
      if (path === "/api/workspace/usage" && route.request().method() === "GET")
        return route.fulfill({ json: { today: "2026-12-20", days: [] } });
      if (path === "/api/settings") return route.fulfill({ json: api.settings });
      if (path === "/api/workspace/costs")
        return route.fulfill({
          json: {
            month: "2026-12",
            budget: {
              revision: 0,
              channel_month_micros: null,
            },
            channels: [],
          },
        });
      if (path === "/api/workspace/queue") return route.fulfill({ json: api.queue });
      if (path === "/api/workspace/sandboxes") return route.fulfill({ json: api.sandboxes });
      if (path === "/api/apps/mcp-oauth-apps")
        return route.fulfill({ status: 404, json: { error: "Unavailable" } });
      if (path === "/api/apps/mcp-connections") return route.fulfill({ json: { connections: [] } });
      if (path === "/api/apps/installs")
        return route.fulfill({ json: { installed: [], pending: [], workers: [] } });
      if (path === "/api/apps/setup")
        return route.fulfill({
          json: {
            version: 1,
            connection: "shared",
            plugins: bundled.map((setup) => ({
              setup,
              active: true,
              connected: !!api.settings[setup.id as keyof Settings],
              needs_review: false,
              channels: api.settings.pending_sources?.some((id) => id === setup.id)
                ? [{ name: "engineering", active: true, approved: false }]
                : [],
              settings: {
                revision: api.settings.revision,
                auth: null,
                values: {},
                stored: {},
                credentials: {},
              },
            })),
          },
        });
      if (path === "/api/skills")
        return route.fulfill({ json: { scope: "workspace", skills: [] } });
      if (path === "/api/settings/github-webhook")
        return route.fulfill({
          json: {
            configured: false,
            endpoint_url: "https://hoot.example.com/webhooks/github",
            revision: 0,
            updated_by: null,
            updated_at: null,
          },
        });
      if (path === "/api/channels") return route.fulfill({ json: { channels: [channel] } });
      return reject();
    });
    await use(api);
    expect(failures).toEqual([]);
    expect(
      writes.map(({ path }) => path),
      "Expected requests never sent",
    ).toEqual([]);
  },
});

const button = (page: Page, name: RegExp) => page.getByRole("button", { name });

test("Slack sign-in still requires explicit confirmation to become owner", async ({
  page,
  api,
}) => {
  api.role = "anonymous";
  await page.goto("/");
  await page.getByRole("link", { name: "Sign in with Slack" }).click();
  await expect(page.getByText("Become Hoot owner")).toBeVisible();
  await expect(page.getByRole("link", { name: "Settings" })).toHaveCount(0);
  api.expectPost("claim", null, null);
  await button(page, /Claim ownership/).click();
  await expect(page.getByText("Setup checklist")).toBeVisible();
  await expect(page.getByRole("link", { name: "Settings" })).toBeVisible();
});

test("a member without dashboard access cannot load workspace settings", async ({ page, api }) => {
  api.role = "denied";
  await page.goto("/");
  await expect(page.getByText("Dashboard access required")).toBeVisible();
  await expect(page.getByRole("navigation")).toHaveCount(0);
  await expect(button(page, /Claim ownership/)).toHaveCount(0);
});

test("catalog retry, model search and single-use credential verification", async ({
  page,
  api,
}) => {
  const key = "synthetic-openrouter";
  api.expectPost("models", { key: "expired" }, { error: "OpenRouter could not load models." }, 400);
  api.expectPost("models", { key }, { models });
  api.expectPost(
    "settings/test",
    { revision: 1, provider: "openrouter", key, model: flash.id },
    { test_id: "model-proof", expires_in: 300, tools: true },
  );
  api.expectPost(
    "settings/save",
    { test_id: "model-proof" },
    { ...empty, revision: 2, openrouter: configured.openrouter },
  );
  await page.goto("/");
  await button(page, /OpenRouter/).click();
  const secret = page.locator('input[type="password"]');
  await secret.fill("expired");
  await button(page, /Load models/).click();
  await expect(page.getByText(/OpenRouter could not load/)).toBeVisible();
  await secret.fill(key);
  await button(page, /Load models|Retry/).click();
  await expect(button(page, /Text Embedding/)).toBeDisabled();
  await expect(page.getByText(models[3]!.name, { exact: true })).toBeVisible();
  const search = page.getByPlaceholder(/Search by provider/);
  await search.fill("not-in-the-catalog");
  await expect(page.getByText(/No matches/)).toBeVisible();
  await search.fill(flash.id);
  await button(page, /Gemini Flash/).click();
  await button(page, /Test model/).click();
  await expect(button(page, /Save model/)).toBeVisible();
  await expect(secret).toHaveValue("");
  await button(page, /Save model/).click();
  await expect(page.getByText(/OpenRouter saved/)).toBeVisible();
  const storage = await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]));
  expect(storage).not.toContain(key);
});

test("a saved data source stays paused until a verified channel is activated", async ({
  page,
  api,
}) => {
  api.settings = configured;
  api.expectPost("channel", { channel: channel.id }, channel);
  api.expectPost("settings/activate", { channel: channel.id, revision: 3 }, live);
  api.expectPost("settings/pause", {}, { ...live, active: false, revision: 5 });
  await page.goto("/");
  await expect(button(page, /Pause Hoot/)).toHaveCount(0);
  await button(page, /Review and activate/).click();
  await page.getByRole("combobox", { name: "Internal public channel" }).selectOption(channel.id);
  await expect(page.getByText(/Full members in #engineering/)).toBeVisible();
  await expect(page.getByText(/@Hoot follow this channel/)).toBeVisible();
  await button(page, /Activate Hoot/).click();
  await expect(page.getByText("Hoot is live")).toBeVisible();
  await button(page, /Pause Hoot/).click();
  await page.getByRole("dialog").getByRole("button", { name: "Pause workspace" }).click();
  await expect(page.getByText(/Hoot is paused/)).toBeVisible();
});

test("OpenRouter keeps one card and restores the connection route on Back", async ({
  page,
  api,
}) => {
  api.settings = live;
  api.serveModelCatalog = true;
  await page.goto("/?connections");
  await page.locator('[data-connection="core:openrouter"]').click();
  await expect(page).toHaveURL(/connections&provider=openrouter$/);
  await expect(page.locator("h1")).toHaveText("OpenRouter");
  await expect(page.locator("main .panel")).toHaveCount(1);
  await expect(
    page.locator(".app-header").getByRole("button", { name: "Pause Hoot" }),
  ).toBeVisible();
  await expect(page.locator(".picker")).toContainText("Tool calls");
  await expect(page.getByText(/may charge for test calls/)).toBeVisible();
  const help = page.getByText("How model changes work");
  await help.click();
  await expect(page.getByRole("link", { name: /OpenRouter setup guide/ })).toBeVisible();
  await help.click();
  await page.setViewportSize({ width: 320, height: 700 });
  await page.getByRole("button", { name: "Replace", exact: true }).click();
  await expect(page.locator("form").getByText(/Replacing the API key pauses/)).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(320);
  await page.getByRole("button", { name: "Back to apps" }).click();
  await expect(page.locator("h1")).toHaveText("Connections");
  await page.goBack();
  await expect(page.locator("h1")).toHaveText("OpenRouter");
  await expect(page.getByText("Using saved API key")).toBeVisible();
});

test("admins can change the model without replacing the saved key or managing owners", async ({
  page,
  api,
}) => {
  api.role = "admin";
  api.settings = live;
  api.expectPost("models", {}, { models });
  api.expectPost(
    "settings/test",
    { revision: 4, provider: "openrouter", model: chat.id },
    { test_id: "switch-proof", expires_in: 300, tools: false, smart: false },
  );
  api.expectPost(
    "settings/save",
    { test_id: "switch-proof" },
    { ...live, revision: 5, openrouter: { model: chat.id, tools: false } },
  );
  await page.goto("/");
  await expect(page.getByText("Hoot is live")).toBeVisible();
  await expect(page.getByRole("link", { name: "Settings" })).toBeVisible();
  await button(page, /OpenRouter/).click();
  await button(page, /Gemini Flash/).click();
  await button(page, /DeepSeek R1/).click();
  await button(page, /Test model/).click();
  await expect(page.getByRole("alert")).toContainText("Smart mode test failed");
  await button(page, /Save model/).click();
  await expect(page.getByText(/OpenRouter saved/)).toBeVisible();
  await expect(page.getByRole("heading", { name: "Connections", exact: true })).toBeVisible();
  await expect(page.getByRole("region", { name: "OpenRouter" })).toContainText("Connected");
});

test("sign-in and Apps link to the embedded guides", async ({ page, api }) => {
  api.role = "anonymous";
  await page.goto("/");
  await expect(page.getByRole("link", { name: /Slack setup guide/ })).toHaveAttribute(
    "href",
    "/docs/slack",
  );
  api.role = "admin";
  await page.reload();
  await page.getByRole("link", { name: "Connections" }).click();
  for (const provider of ["Slack", "OpenRouter"]) {
    const link = page.getByRole("link", { name: new RegExp(provider + " setup guide") });
    await expect(link).toHaveAttribute("href", "/docs/" + provider.toLowerCase());
    await expect(link).toHaveAttribute("target", "_blank");
  }
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto("/docs/installation");
  for (const name of ["Installation", "Slack", "OpenRouter", "Linear", "Datadog"]) {
    await page.getByRole("navigation").getByRole("link", { name }).click();
    await expect(page.getByRole("heading", { level: 1 })).toContainText(
      name === "Installation" ? "Install Hoot" : name,
    );
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
    ).toBe(true);
  }
});

test("Connections explains the Slack working indicator scope without marking replies offline", async ({
  page,
  api,
}) => {
  api.settings = { ...live, slack_working_scope_missing: true };
  await page.goto("/?connections");
  const slack = page.getByRole("region", { name: "Slack", exact: true });
  await expect(slack.getByText("Status limited")).toBeVisible();
  await expect(slack).toContainText("Check the app’s bot scopes and reinstall it");
  api.settings = { ...live, slack_working_scope_missing: false };
  await page.reload();
  await expect(slack.getByText("Connected", { exact: true })).toBeVisible();
  await expect(slack.getByText("Status limited")).toHaveCount(0);
});

test("Connections and Settings are addressable and survive refresh", async ({ page, api }) => {
  api.settings = live;
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await expect(page).toHaveURL(/\?connections/);
  await expect(page.getByRole("heading", { level: 1, name: "Connections" })).toBeVisible();
  await page.reload();
  await expect(page.getByRole("heading", { level: 1, name: "Connections" })).toBeVisible();
  await page.getByRole("link", { name: "Settings" }).click();
  await expect(page).toHaveURL(/settings=general/);
  await expect(page.getByRole("heading", { name: "Channel defaults" })).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(/\?connections/);
  await expect(page.getByRole("heading", { level: 1, name: "Connections" })).toBeVisible();
});

test("same-key browser Back restores the destination after the URL changes", async ({
  page,
  api,
}) => {
  api.settings = live;
  await page.goto("/?settings=general");
  await expect(page.getByRole("heading", { name: "Channel defaults" })).toBeVisible();
  await page.evaluate(() => {
    // Reproduce a coalesced React Router commit: its key hasn't changed,
    // but the browser has actually moved to another history destination.
    const state = window.history.state;
    window.history.replaceState(state, "", "/?connections");
    window.history.pushState({ ...state, idx: state.idx + 1 }, "", "/?settings=general");
  });
  await page.goBack();
  await expect(page).toHaveURL(/\?connections/);
  await expect(page.getByRole("heading", { level: 1, name: "Connections" })).toBeVisible();
  await page.goForward();
  await expect(page).toHaveURL(/settings=general/);
  await expect(page.getByRole("heading", { name: "Channel defaults" })).toBeVisible();
});

test("failed Slack reauthentication hides a previous owner's dashboard", async ({ page, api }) => {
  api.role = "owner";
  await page.goto("/?auth=denied");
  await expect(page.getByRole("heading", { name: "Slack sign-in failed" })).toBeVisible();
  await expect(page.getByText(/Previous session/)).toBeVisible();
  await expect(page.getByRole("navigation")).toHaveCount(0);
  await expect(page).toHaveURL("/");
});

test("pause preempts a slow activation", async ({ page, api }) => {
  api.settings = configured;
  api.expectPost("channel", { channel: channel.id }, channel);
  api.expectPost("settings/pause", {}, { ...configured, revision: 4 });
  let finish!: () => void;
  const pending = new Promise<void>((resolve) => {
    finish = resolve;
  });
  await page.route("**/api/settings/activate", async (route) => {
    await pending;
    await route.fulfill({ json: live });
  });
  await page.goto("/");
  await button(page, /Review and activate/).click();
  await page.getByRole("combobox", { name: "Internal public channel" }).selectOption(channel.id);
  const sent = page.waitForRequest("**/api/settings/activate");
  await button(page, /Activate Hoot/).click();
  await sent;
  try {
    await button(page, /Cancel activation and pause Hoot/).click();
    await expect(page.getByText(/Hoot is paused/)).toBeVisible();
  } finally {
    finish();
  }
  await expect(page.getByText("Setup checklist")).toBeVisible();
  await expect(page.getByText("Hoot is live")).toHaveCount(0);
});

test("activate a model before sharing a native MCP connection", async ({ page, api }) => {
  api.settings = configured;
  api.expectPost("channel", { channel: channel.id }, channel);
  api.expectPost("settings/activate", { revision: 3, channel: channel.id }, live);
  await page.goto("/?setup_channel=C123");
  await expect(page.getByText("#engineering · C123")).toBeVisible();
  await button(page, /Activate Hoot →/).click();
  await expect(page.getByText("Hoot is live")).toBeVisible();
});

test("a setup link survives Slack login and still waits for activation", async ({ page, api }) => {
  api.role = "anonymous";
  api.settings = configured;
  await page.goto("/?setup_channel=C123");
  await page.getByRole("link", { name: "Sign in with Slack" }).click();
  api.expectPost("claim", null, null);
  api.expectPost("channel", { channel: channel.id }, channel);
  await button(page, /Claim ownership/).click();
  await expect(page.getByText("#engineering · C123")).toBeVisible();
  await expect(button(page, /Activate Hoot →/)).toBeEnabled();
});

const installed = {
  name: "Sample",
  plugin: "sample",
  revision: 2,
  connection: 3,
  channels: [],
  write_channels: [],
  writes: true,
  oauth: true,
};

test("activate a channel with just installed plugins and explicit access", async ({
  page,
  api,
}) => {
  const second = { ...installed, plugin: "queue", name: "Queue", writes: false, oauth: false };
  api.settings = { ...configured, plugins: [installed, second] };
  api.expectPost("channel", { channel: channel.id }, channel);
  api.expectPost(
    "settings/activate",
    {
      channel: channel.id,
      revision: 3,
      sources: [],
      plugins: [
        { id: "sample", revision: 2, connection: 3, access: "write" },
        { id: "queue", revision: 2, connection: 3, access: "read" },
      ],
    },
    { ...api.settings, active: true, channel: channel.id, revision: 4 },
  );
  await page.goto("/?setup_channel=C123");
  const share = page.getByRole("group", { name: "Share with this channel" });
  await expect(share.getByLabel("Sample access")).toHaveValue("disabled");
  await expect(button(page, /Activate Hoot →/)).toBeEnabled();
  await share.getByLabel("Sample access").selectOption("write");
  await expect(share.getByText(/Authorize writes in Apps/)).toBeVisible();
  await expect(share.getByLabel("Queue access").locator("option")).toHaveCount(2);
  await share.getByLabel("Queue access").selectOption("read");
  await button(page, /Activate Hoot →/).click();
  await expect(page.getByText("Hoot is live")).toBeVisible();
});

test("change installed plugin grants on an active channel", async ({ page, api }) => {
  const shared = { ...installed, channels: [channel.id], write_channels: [channel.id] };
  api.settings = { ...live, plugins: [shared] };
  api.expectPost("channel", { channel: channel.id }, channel);
  api.channelWrites = "ask";
  api.expectPost(
    "settings/activate",
    {
      revision: 4,
      channel: channel.id,
      plugin: { id: "sample", revision: 2, connection: 3, access: "read" },
    },
    { ...api.settings, plugins: [{ ...shared, write_channels: [] }], revision: 5 },
  );
  api.reverifyChannel = true;
  await page.goto("/?setup_channel=C123");
  await expect(page.getByLabel("Sample access")).toHaveValue("write");
  await page.getByLabel("Sample access").selectOption("read");
  await button(page, /Save Sample access/).click();
  await expect(page.getByText(/Sample access updated for #engineering/)).toBeVisible();
  await expect(page.getByLabel("Sample access")).toHaveValue("read");
});

test("one setting decides what writes do in a channel", async ({ page, api }) => {
  api.settings = live;
  const read = { channel: channel.id };
  api.expectPost("channel", read, channel);
  api.expectPost("channel/actions", read, { writes: "ask" });
  api.expectPost("channel/actions", { ...read, writes: "allow" }, { writes: "allow" });
  await page.goto("/?setup_channel=C123");
  const writes = page.getByRole("combobox", { name: "Writes" });
  await expect(writes).toHaveValue("ask");
  await expect(page.getByText("The person who asked confirms every change.")).toBeVisible();
  await writes.selectOption("allow");
  await expect(page.getByText("Write setting saved.")).toBeVisible();
  await expect(writes).toHaveValue("allow");
  await expect(page.getByText(/Changes run without a question/)).toBeVisible();
  if (process.env.HOOT_WRITES_SHOT) await page.screenshot({ path: process.env.HOOT_WRITES_SHOT });
});

test("a member never loads the connections inventory", async ({ page, api }) => {
  api.role = "denied";
  const asked: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("/api/apps/")) asked.push(request.url());
  });
  await page.goto("/?connections");
  await expect(page.getByText("Dashboard access required")).toBeVisible();
  expect(asked).toEqual([]);
});

test("all settings sections are addressable deep links", async ({ page, api }) => {
  api.settings = live;
  api.expectPost("models", {}, { models: [] });
  const sections: [string, string, RegExp][] = [
    ["general", "General", /Channel defaults/],
    ["intelligence", "Intelligence", /^OpenRouter$/],
    ["administrators", "Administrators", /Workspace roles/],
    ["security", "Security", /Tool permissions/],
    ["sandboxes", "Sandboxes", /Running sandboxes/],
    ["advanced", "Advanced", /Data and diagnostics/],
  ];
  for (const [id, label, heading] of sections) {
    await page.goto("/?settings=" + id);
    const nav = page.getByRole("navigation", { name: "Settings sections" });
    await expect(nav.getByRole("link", { name: label })).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("heading", { name: heading }).first()).toBeVisible();
  }
});

test("General saves new-channel defaults without editing existing channels", async ({
  page,
  api,
}) => {
  const defaults = { mode: "mentions", mode_locked: false, writes: "ask" as const };
  api.settings = { ...live, channel_defaults: defaults };
  const changed = { mode: "smart_sleeping", mode_locked: false, writes: "allow" };
  api.expectPost(
    "settings/channel-defaults",
    { revision: live.revision, ...changed },
    {
      ...live,
      revision: live.revision + 1,
      channel_defaults: changed,
    },
  );
  await page.goto("/?settings=general");
  await page.getByRole("combobox", { name: "Default participation" }).selectOption(changed.mode);
  await page.getByRole("combobox", { name: "Default writes" }).selectOption(changed.writes);
  // Participation is always admin-only, so the defaults offer no choice about it.
  await expect(page.getByRole("combobox", { name: "Who can change participation?" })).toHaveCount(
    0,
  );
  await expect(
    page.getByText(/Only Hoot admins can change a channel’s participation/),
  ).toBeVisible();
  await page.getByRole("button", { name: "Save channel defaults" }).click();
  await expect(page.getByText("Channel defaults saved.")).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Default participation" })).toHaveValue(
    changed.mode,
  );
  await expect(page.getByRole("button", { name: "Save channel defaults" })).toBeDisabled();
});

test("General guidance saves, discards and refuses a stale overwrite", async ({ page, api }) => {
  api.settings = {
    ...live,
    workspace_guidance: { revision: 1, instructions: "Use the runbook." },
  };
  await page.goto("/?settings=general");
  const text = page.getByRole("textbox", { name: "Workspace guidance" });
  await expect(text).toHaveValue("Use the runbook.");
  await text.fill("New guidance");
  await page.getByRole("button", { name: "Save workspace guidance" }).click();
  await expect(page.getByText("Workspace guidance saved.")).toBeVisible();
  await text.fill("Discard me");
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(text).toHaveValue("New guidance");
  api.settings = {
    ...api.settings,
    workspace_guidance: { revision: 3, instructions: "Another admin saved this." },
  };
  await text.fill("Stale draft");
  await page.getByRole("button", { name: "Save workspace guidance" }).click();
  await expect(page.getByRole("alert")).toContainText("Workspace guidance changed elsewhere.");
  await expect(text).toHaveValue("Stale draft");
  await page.reload();
  await expect(page.getByRole("textbox", { name: "Workspace guidance" })).toHaveValue(
    "Another admin saved this.",
  );
});

test("the model picker searches provider and model ID with the keyboard", async ({ page, api }) => {
  api.settings = live;
  api.expectPost("models", {}, { models });
  await page.goto("/?settings=intelligence");
  await button(page, /Gemini Flash/).click();
  const search = page.getByPlaceholder(/Search by provider/);
  await search.type("deepseek");
  await page.keyboard.press("Enter");
  await expect(button(page, /DeepSeek R1/)).toBeVisible();
});

test("a failed test preserves the saved model", async ({ page, api }) => {
  api.settings = live;
  api.expectPost("models", {}, { models });
  api.expectPost(
    "settings/test",
    { revision: 4, provider: "openrouter", model: flash.id },
    { error: "OpenRouter rejected this request." },
    400,
  );
  await page.goto("/?settings=intelligence");
  await button(page, /Test model/).click();
  await expect(page.getByRole("alert")).toContainText("OpenRouter rejected this request.");
  const behavior = page
    .locator("section")
    .filter({ has: page.getByRole("heading", { name: "OpenRouter", exact: true }) });
  await expect(behavior.getByText("Currently saved: " + flash.id, { exact: true })).toBeVisible();
});

test("a proof expires before it can be saved", async ({ page, api }) => {
  api.settings = live;
  api.expectPost("models", {}, { models });
  api.expectPost(
    "settings/test",
    { revision: 4, provider: "openrouter", model: flash.id },
    { test_id: "short-proof", expires_in: 1, tools: true },
  );
  await page.goto("/?settings=intelligence");
  await button(page, /Test model/).click();
  await expect(page.getByText(/This test expired/)).toBeVisible({ timeout: 5000 });
  await expect(button(page, /Save model/)).toHaveCount(0);
});

test("admin role changes stage a confirmation and cancel preserves membership", async ({
  page,
  api,
}) => {
  api.extraAdmin = true;
  await page.goto("/?settings=administrators");
  const role = page.getByRole("combobox", { name: "Role for Sam Lee" });
  await expect(role).toBeVisible();
  await role.selectOption("remove");
  await expect(page.getByText("Remove admin?", { exact: true })).toBeVisible();
  await expect(page.getByText(/^This ends their dashboard sessions immediately/)).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();
  await expect(page.getByRole("combobox", { name: "Role for Sam Lee" })).toBeVisible();
});

test("transferring ownership requires a fresh Slack sign-in", async ({ page, api }) => {
  api.extraAdmin = true;
  await page.goto("/?settings=administrators");
  await page.getByRole("combobox", { name: "Role for Sam Lee" }).selectOption("transfer");
  await expect(page.getByText("Transfer ownership?")).toBeVisible();
  await expect(page.getByRole("link", { name: /Sign in again/ })).toHaveAttribute(
    "href",
    "/auth/slack",
  );
});

test("only the owner can open the administrators controls", async ({ page, api }) => {
  api.role = "admin";
  await page.goto("/?settings=administrators");
  await expect(page.getByText("Only the workspace owner can manage administrators.")).toBeVisible();
  await expect(page.getByRole("button", { name: "Look up member" })).toHaveCount(0);
});

test("removing an admin performs only the confirmed write", async ({ page, api }) => {
  api.extraAdmin = true;
  await page.goto("/?settings=administrators");
  await page.getByRole("combobox", { name: "Role for Sam Lee" }).selectOption("remove");
  api.expectPost("admins", { action: "remove", actor: "U2" }, null);
  await page.getByRole("button", { name: "Remove admin" }).click();
  await expect(page.getByText("Dashboard roles updated.")).toBeVisible();
});

test("a stale owner loses privileged access", async ({ page, api }) => {
  api.extraAdmin = true;
  await page.goto("/?settings=administrators");
  await page.getByRole("combobox", { name: "Role for Sam Lee" }).selectOption("remove");
  api.expectPost(
    "admins",
    { action: "remove", actor: "U2" },
    { error: "Dashboard access required." },
    403,
  );
  await page.getByRole("button", { name: "Remove admin" }).click();
  await expect(page.getByText("Dashboard access required.")).toBeVisible();
});

test("advanced settings show availability without activating a paused channel", async ({
  page,
  api,
}) => {
  api.settings = { ...live, active: false };
  await page.goto("/?settings=advanced");
  const availability = page.getByRole("region", { name: "Workspace availability" });
  await expect(availability.getByText("Workspace paused")).toBeVisible();
  await expect(availability.getByRole("combobox")).toHaveCount(0);
  await expect(availability.getByText(/Workspace pause currently deactivates/)).toBeVisible();
  await expect(availability.getByRole("button", { name: "Resume Hoot" })).toHaveCount(0);
});

test("advanced settings list the queue without message content", async ({ page, api }) => {
  api.settings = live;
  api.queue = {
    limits: { member_open_runs: 8, channel_open_runs: 24 },
    totals: {
      running: 1,
      queued: 2,
      waiting: 0,
      paused: 0,
      stalled: 0,
      charged: 3,
      oldest_queued_ms: 125_000,
      refused_last_hour: 4,
      refused_by_reason: { actor_budget: 3, channel_budget: 1 },
    },
    channels: [
      {
        channel: "C1",
        name: "incidents",
        running: 1,
        queued: 2,
        waiting: 0,
        paused: 0,
        stalled: 0,
        charged: 3,
        oldest_queued_ms: 125_000,
        refused_last_hour: 4,
      },
    ],
    runs: [
      {
        id: "0190a000-0000-7000-8000-000000000001",
        reference: "0190a000",
        channel: "C1",
        actor: "U2",
        stage: "read",
        state: "running",
        kind: "mention",
        attempts: 1,
        charged: true,
        age_ms: 42_000,
      },
    ],
    truncated: false,
  };
  await page.goto("/?settings=advanced");
  const queue = page.getByRole("region", { name: "Queue" });
  await expect(queue.getByText("1 running, 2 queued")).toBeVisible();
  await expect(
    queue.getByText(/Refused in the last hour: 4 \(3 member limit, 1 channel limit\)/),
  ).toBeVisible();
  const channels = queue.getByRole("table", { name: "Channels" });
  await expect(channels.getByRole("row", { name: /#incidents/ })).toContainText("3 of 24");
  const run = queue
    .getByRole("table", { name: "Open requests" })
    .getByRole("row", { name: /0190a000/ });
  await expect(run).toContainText("Mention");
  await expect(run).toContainText("Running");
  await expect(run).toContainText("42 s");
  await expect(queue.getByRole("button", { name: "Refresh" })).toBeEnabled();
});

test("sandbox settings show each running VM and what it uses", async ({ page, api }) => {
  api.settings = live;
  const gib = 2 ** 30;
  const vm = {
    host: "sandbox-1",
    channel: "C1",
    channel_name: "incidents",
    mode: "scratch",
    state: "running",
    reporting: true,
    idle_left_ms: null,
    vcpus: 2,
    memory_limit_bytes: 2.25 * gib,
    disk_limit_bytes: 8 * gib,
  };
  api.sandboxes = {
    sandboxes: [
      {
        ...vm,
        id: "0190b000-0000-4000-8000-000000000001",
        actor: "U2",
        kind: "implementer",
        age_ms: 25 * 60_000,
        left_ms: 95 * 60_000,
        cpu_percent: 63.4,
        memory_bytes: 1.5 * gib,
        disk_bytes: 700 * 2 ** 20,
      },
      {
        ...vm,
        id: "0190c000-0000-4000-8000-000000000002",
        actor: "U3",
        kind: "preview",
        age_ms: 12 * 60_000,
        left_ms: 48 * 60_000,
        idle_left_ms: 29 * 60_000,
        cpu_percent: null,
        memory_bytes: 0.5 * gib,
        disk_bytes: null,
      },
      {
        ...vm,
        id: "0190d000-0000-4000-8000-000000000003",
        host: "sandbox-2",
        channel: "C9",
        channel_name: null,
        actor: null,
        kind: "chat",
        reporting: false,
        age_ms: 7 * 60_000,
        left_ms: null,
        vcpus: null,
        cpu_percent: null,
        memory_bytes: null,
        memory_limit_bytes: null,
        disk_bytes: null,
        disk_limit_bytes: null,
      },
    ],
    truncated: false,
  };
  await page.goto("/?settings=sandboxes");
  const section = page.getByRole("region", { name: "Running sandboxes" });
  const table = section.getByRole("table", { name: "Sandbox VMs" });
  const job = table.getByRole("row", { name: /0190b000/ });
  for (const text of [
    "Background job",
    "#incidents",
    "25 min",
    "1 h 35 min",
    "63% of 2 CPUs",
    "1.5 GiB of 2.3 GiB",
    "700 MiB of 8 GiB",
    "sandbox-1",
  ])
    await expect(job).toContainText(text);
  const preview = table.getByRole("row", { name: /0190c000/ });
  await expect(preview).toContainText("Preview link");
  await expect(preview).toContainText("48 min (29 min if not visited)");
  const silent = table.getByRole("row", { name: /0190d000/ });
  await expect(silent).toContainText("Not reporting");
  await expect(silent).toContainText("C9");
  await expect(section.getByText(/its host stopped or lost the database/)).toBeVisible();

  api.sandboxes = { sandboxes: [], truncated: false };
  await section.getByRole("button", { name: "Refresh" }).click();
  await expect(section.getByText("No sandbox is running.")).toBeVisible();
});

test("managed security fields cannot be submitted", async ({ page, api }) => {
  api.settings = {
    ...live,
    runtime_policy: { thread_retention_days: 14, diagnostic_filter: "hoot=info" },
  };
  await page.goto("/?settings=security");
  const security = page.getByRole("region", { name: "Workspace security" });
  await expect(security.getByText("Each channel decides about writes")).toBeVisible();
  await expect(security.getByText("New connections aren’t shared by default")).toBeVisible();
  await expect(security.locator("details, select")).toHaveCount(0);
  await page.goto("/?settings=advanced");
  const advanced = page.getByRole("region", { name: "Advanced workspace settings" });
  await expect(advanced.getByRole("combobox")).toHaveCount(0);
  await expect(advanced.getByRole("term")).toHaveText(["Thread history", "Diagnostic detail"]);
  await expect(advanced.getByRole("definition")).toHaveText(["14 days", "hoot=info"]);
  await expect(advanced.getByText(/Retention is deployment-managed/)).toBeVisible();
});

test("members cannot invoke privileged security mutations", async ({ page, api }) => {
  api.role = "denied";
  await page.goto("/?settings=security");
  await expect(page.getByText("Dashboard access required")).toBeVisible();
  await expect(page.getByRole("button", { name: "Pause Hoot" })).toHaveCount(0);
});

test("historical workspace links refresh to a safe page", async ({ page, api }) => {
  api.settings = live;
  const routes: [string, RegExp][] = [
    ["/?connections", /^Connections/],
    ["/?settings=general", /Channel defaults/],
    ["/?settings=intelligence", /^OpenRouter$/],
    ["/?settings=administrators", /Workspace roles/],
    ["/?settings=security", /Tool permissions/],
    ["/?settings=sandboxes", /Running sandboxes/],
    ["/?settings=advanced", /Data and diagnostics/],
    ["/?activation", /Team replies/],
  ];
  for (const [url, text] of routes) {
    const catalog = url.includes("intelligence")
      ? page.waitForResponse("**/api/models")
      : undefined;
    if (catalog) api.expectPost("models", {}, { models: [] });
    if (url.includes("activation")) {
      await page.route("**/api/channel", (route) => route.fulfill({ json: channel }));
    }
    await page.goto(url);
    await catalog;
    await expect(page.getByText(text).first()).toBeVisible();
  }
});

test("workspace pages fit a phone", async ({ page, api }) => {
  api.settings = live;
  await page.setViewportSize({ width: 390, height: 844 });
  for (const url of ["/?connections", "/?settings=general", "/?settings=security"]) {
    await page.goto(url);
    expect(
      await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth),
      url,
    ).toBe(true);
  }
});

test("keyboard navigation reaches the workspace destinations", async ({ page, api }) => {
  api.settings = live;
  await page.goto("/?settings=general");
  const labels: string[] = [];
  for (let i = 0; i < 30 && !(labels.includes("Connections") && labels.includes("Settings")); i++) {
    await page.keyboard.press("Tab");
    const name = await page.evaluate(() => document.activeElement?.textContent?.trim() ?? "");
    if (name) labels.push(name);
  }
  expect(labels).toContain("Connections");
  expect(labels).toContain("Settings");
});

test("costs show each channel and save the workspace budget", async ({ page, api }) => {
  api.settings = live;
  const row = {
    today_micros: 0,
    last_month_micros: 0,
    unpriced: 0,
    reserved_micros: 300_000,
    overage: false,
    month_budget: null,
  };
  let budget = {
    revision: 0,
    channel_month_micros: null as number | null,
  };
  await page.route("**/api/workspace/costs", async (route) => {
    if (route.request().method() === "POST") {
      const sent = route.request().postDataJSON();
      expect(sent).toEqual({ ...budget, channel_month_micros: 50_000_000 });
      budget = { ...sent, revision: 1 };
    }
    await route.fulfill({
      json: {
        month: "2026-12",
        budget,
        channels: [
          {
            ...row,
            channel: "C1",
            name: "product",
            month_micros: 4_200_000,
            questions: 10,
            unpriced: 2,
          },
          {
            ...row,
            channel: "C2",
            name: null,
            month_micros: 4_000,
            questions: 1,
            month_budget: 0,
          },
        ],
      },
    });
  });
  await page.goto("/?settings=costs");
  const costs = page.getByRole("region", { name: "Costs by channel" });
  const product = costs.getByRole("row", { name: /#product/ });
  await expect(product.getByRole("cell")).toHaveText([
    "$0.00",
    "$4.20",
    "$0.00",
    "10",
    "$0.30",
    "No limit",
    "No limit",
  ]);
  await expect(costs.getByRole("row", { name: /C2/ })).toContainText("under $0.01");
  await expect(costs).toContainText("exact price for 2 requests");
  const settings = page.getByRole("region", { name: "Budget", exact: true });
  await expect(settings.getByRole("combobox", { name: /per question/ })).toHaveCount(0);
  await settings
    .getByRole("combobox", { name: "Monthly budget per channel" })
    .selectOption("50000000");
  await expect(settings.getByRole("status")).toHaveText("Saved.");
  await expect(product).toContainText("$50");
  await expect(product).toContainText("$45.50");
  // The channel's own "no limit" wins over the workspace budget.
  await expect(costs.getByRole("row", { name: /C2/ })).toContainText("No limit");
});

test("desktop shell stays plain across Connections and Workspace Settings", async ({
  page,
  api,
}) => {
  api.role = "admin";
  api.settings = live;
  await page.setViewportSize(desktopViewport);
  await page.goto("/?connections");
  await expect(page.getByRole("heading", { name: "Connections", exact: true })).toBeVisible();
  await expectPlainDashboard(page);
  const navigation = page.getByRole("navigation", { name: "Primary" });
  await navigation.getByRole("link", { name: "Settings", exact: true }).click();
  const tabs = page.getByRole("navigation", { name: "Settings sections" });
  for (const [label, slug] of [
    ["General", "general"],
    ["Intelligence", "intelligence"],
    ["Costs", "costs"],
    ["Administrators", "administrators"],
    ["Security", "security"],
    ["Sandboxes", "sandboxes"],
    ["Advanced", "advanced"],
  ] as const) {
    if (slug === "intelligence") api.expectPost("models", {}, { models: [] });
    const link = tabs.getByRole("link", { name: label, exact: true });
    await link.click();
    await expect(page).toHaveURL(new RegExp("settings=" + slug));
    await expect(link).toHaveAttribute("aria-current", "page");
    await expectPlainDashboard(page);
    if (slug === "administrators") {
      await expect(
        page.getByText("Only the workspace owner can manage administrators."),
      ).toBeVisible();
    }
  }
});

test("workspace network accepts a new exact HTTPS domain", async ({ page, api }) => {
  api.settings = {
    ...live,
    workspace_network: { revision: 1, origins: [], available_origins: [] },
  };
  await page.goto("/?settings=security");
  const network = page.getByRole("region", { name: "Network restrictions" });
  await network.getByRole("radio", { name: "Only selected destinations" }).check();
  const domain = network.getByLabel("HTTPS domain");
  await domain.fill("*.example.com");
  await domain.press("Enter");
  await expect(network.getByRole("alert")).toContainText("public domain");
  await domain.fill("HTTPS://API.Example.COM/");
  await network.getByRole("button", { name: "Add domain" }).click();
  await expect(network.getByRole("checkbox", { name: "api.example.com" })).toBeChecked();
  const change = { revision: 1, origins: ["https://api.example.com"] };
  api.expectPost("workspace/network/preview", change, { revision: 1 });
  api.expectPost("workspace/network", change, { revision: 2 });
  await network.getByRole("button", { name: "Review changes" }).click();
  await expect(network.getByText("Allow only api.example.com")).toBeVisible();
  await network.getByRole("button", { name: "Save workspace rules" }).click();
  await expect(network.getByRole("status")).toContainText("saved");
});

test("workspace network changes require an explicit mode and a preview", async ({ page, api }) => {
  const linear = "https://api.linear.app";
  const github = "https://api.github.com";
  api.settings = {
    ...live,
    workspace_network: { revision: 3, origins: [linear], available_origins: [linear, github] },
  };
  await page.goto("/?settings=security");
  const network = page.getByRole("region", { name: "Network restrictions" });
  await expect(network.getByRole("radio", { name: "Only selected destinations" })).toBeChecked();
  await expect(network.locator("details, select")).toHaveCount(0);
  await network.getByRole("checkbox", { name: "api.linear.app" }).uncheck();
  await expect(network.getByRole("button", { name: "Review changes" })).toBeDisabled();
  await expect(
    network.getByText("Choose at least one available destination", { exact: false }),
  ).toBeVisible();

  await network.getByRole("radio", { name: "All approved app destinations" }).check();
  api.expectPost(
    "workspace/network/preview",
    { revision: 3, origins: [] },
    {
      revision: 3,
      added_origins: [github],
    },
  );
  api.expectPost("workspace/network", { revision: 3, origins: [] }, { revision: 4 });
  await network.getByRole("button", { name: "Review changes" }).click();
  await expect(network.getByText("Now allowed: api.github.com")).toBeVisible();
  await expect(network.getByText(/revision 3/i)).toHaveCount(0);
  await network.getByRole("button", { name: "Save workspace rules" }).click();
  await expect(network.getByRole("status")).toHaveText("Workspace network rules saved.");
  await expect(network.getByRole("checkbox", { name: "api.github.com" })).toBeVisible();
  await expect(network.getByRole("checkbox", { name: "api.github.com" })).toBeDisabled();

  await network.getByRole("radio", { name: "Only selected destinations" }).check();
  await network.getByRole("checkbox", { name: "api.github.com" }).check();
  api.expectPost(
    "workspace/network/preview",
    { revision: 4, origins: [github] },
    { error: "changed" },
    409,
  );
  await network.getByRole("button", { name: "Review changes" }).click();
  await expect(network.getByRole("alert")).toContainText("Workspace rules changed");
  await expect(network.getByRole("checkbox", { name: "api.github.com" })).toBeChecked();
  await expect(network.getByRole("button", { name: "Save workspace rules" })).toHaveCount(0);
});

test("the operator's council model is visible without changing the primary model", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    council: {
      mode: "inherit",
      model: null,
      effective_model: "example/reviewer",
      default_model: "example/reviewer",
    },
  };
  api.expectPost("models", {}, { models });
  await page.setViewportSize(desktopViewport);
  await page.goto("/?settings=intelligence");
  const council = page.getByRole("region", { name: "Council" });
  await expect(council.getByText(/Currently using/)).toContainText("example/reviewer");
  await expect(council.getByRole("combobox", { name: "Council" })).toHaveValue("inherit");
  await expect(page.getByText("Currently saved: " + flash.id, { exact: true })).toBeVisible();
});

test("admins can give the Implementer a tool-capable model", async ({ page, api }) => {
  api.role = "admin";
  api.serveModelCatalog = true;
  const inherited = {
    ...live,
    implementer: { mode: "inherit" as const, model: null, effective_model: flash.id },
  };
  const selected = {
    ...inherited,
    revision: 5,
    implementer: { mode: "selected" as const, model: flash.id, effective_model: flash.id },
  };
  api.settings = inherited;
  api.expectPost(
    "settings/implementer",
    { revision: 4, mode: "selected", model: flash.id },
    selected,
  );

  await page.setViewportSize(desktopViewport);
  await page.goto("/?settings=intelligence");
  const implementer = page.getByRole("region", { name: "Implementer model" });
  await expect(implementer.getByText(/Currently using/)).toContainText(flash.id);
  const mode = implementer.getByRole("combobox", { name: "Implementer model" });
  const save = implementer.getByRole("button", { name: "Save Implementer model" });
  await expect(mode).toHaveValue("inherit");
  await expect(save).toBeDisabled();
  await mode.selectOption("selected");
  await expect(save).toBeDisabled();
  await implementer.getByRole("button", { name: "Load models" }).click();
  await expect(implementer.getByRole("button", { name: /Gemini Flash/ })).toBeVisible();
  // Text-only models cannot run the Implementer's tools, so they are not offered.
  await expect(implementer.getByRole("button", { name: /DeepSeek R1/ })).toHaveCount(0);
  await implementer.getByRole("button", { name: /Gemini Flash/ }).click();
  await save.click();
  await expect(mode).toHaveValue("selected");
  await expect(save).toBeDisabled();
});

test("an admin picks the image model and sees the spend limits", async ({ page, api }) => {
  api.role = "admin";
  api.serveModelCatalog = true;
  const off = {
    ...live,
    image_generation: { model: null, price_cap_micro_usd: 100_000, per_channel_per_day: 20 },
  };
  const picked = {
    ...off,
    revision: 5,
    image_generation: { ...off.image_generation, model: "maker/painter" },
  };
  api.settings = off;
  api.expectPost("image-models", {}, { models: [{ id: "maker/painter", name: "Painter" }] });
  api.expectPost("settings/image-model", { revision: 4, model: "maker/painter" }, picked);

  await page.setViewportSize(desktopViewport);
  await page.goto("/?settings=intelligence");
  const images = page.getByRole("region", { name: "Image generation" });
  await expect(images.getByText("Currently off. No image model is picked.")).toBeVisible();
  await expect(images.getByText(/up to \$0\.10 for one picture, and 20 pictures/)).toBeVisible();
  await images.getByRole("button", { name: "Choose an image model" }).click();
  const model = images.getByRole("combobox", { name: "Image model" });
  await expect(model).toHaveValue("");
  await expect(images.getByRole("button", { name: "Save image model" })).toBeDisabled();
  await model.selectOption("maker/painter");
  await images.getByRole("button", { name: "Save image model" }).click();
  await expect(images.getByText(/Currently using/)).toContainText("maker/painter");
});

test("the council uses the chat model by default", async ({ page, api }) => {
  api.settings = {
    ...live,
    council: {
      mode: "inherit",
      model: null,
      effective_model: flash.id,
      default_model: null,
    },
  };
  api.serveModelCatalog = true;
  await page.goto("/?settings=intelligence");
  const council = page.getByRole("region", { name: "Council" });
  await expect(council.getByText(/Currently using/)).toContainText(flash.id);
  await expect(council.getByText("The default is your chat model.")).toBeVisible();
});

test("workspace admins can turn the council off and choose its model", async ({ page, api }) => {
  api.role = "admin";
  api.serveModelCatalog = true;
  const inherited = {
    ...live,
    council: {
      mode: "inherit" as const,
      model: null,
      effective_model: "example/reviewer",
      default_model: "example/reviewer",
    },
  };
  const off = {
    ...inherited,
    revision: 5,
    council: {
      ...inherited.council,
      mode: "off" as const,
      effective_model: null,
    },
  };
  const selected = {
    ...off,
    revision: 6,
    council: {
      ...off.council,
      mode: "selected" as const,
      model: chat.id,
      effective_model: chat.id,
    },
  };
  api.settings = inherited;
  api.expectPost("settings/council", { revision: 4, mode: "off" }, off);
  api.expectPost("settings/council", { revision: 5, mode: "selected", model: chat.id }, selected);

  await page.setViewportSize(desktopViewport);
  await page.goto("/?settings=intelligence");
  const council = page.getByRole("region", { name: "Council" });
  const mode = council.getByRole("combobox", { name: "Council" });
  const save = council.getByRole("button", { name: "Save council" });
  await mode.selectOption("off");
  await save.click();
  await expect(council.getByText("Currently off.", { exact: true })).toBeVisible();
  await expect(mode).toHaveValue("off");
  await mode.selectOption("selected");
  await expect(save).toBeDisabled();
  await council.getByRole("button", { name: "Load models" }).click();
  await expect(council.getByRole("button", { name: /DeepSeek R1/ })).toBeVisible();
  await expect(council.getByRole("button", { name: /Gemini Flash/ })).toBeVisible();
  await council.getByRole("button", { name: /DeepSeek R1/ }).click();
  await save.click();
  await expect(council.getByText(/Currently using/)).toContainText(chat.id);
  await expect(mode).toHaveValue("selected");
  await expect(council.getByText(/Use explicit commands/)).toHaveCount(0);
  await expect(page.getByText("Currently saved: " + flash.id, { exact: true })).toBeVisible();
  await expect(save).toBeDisabled();
  if (process.env.HOOT_COUNCIL_SCREENSHOT) {
    await council.scrollIntoViewIfNeeded();
    await page.screenshot({ path: process.env.HOOT_COUNCIL_SCREENSHOT });
  }
});

test("workspace overview measures the selected UTC window and opens real destinations", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    channels: [{ ...channel, active: true, reply_mode: "mentions", pending_sources: [] }],
  };
  const daily = {
    channel: channel.id,
    day: "2026-12-20",
    questions: 3,
    requests: 5,
    micros: 450000,
    unpriced: 0,
  };
  await page.route("**/api/workspace/usage", (route) =>
    route.fulfill({
      json: {
        today: daily.day,
        days: [
          daily,
          { ...daily, day: "2026-12-14", unpriced: 1 },
          { ...daily, day: "2026-12-13" },
        ],
      },
    }),
  );
  await page.goto("/");
  await expectPlainDashboard(page);
  await expect(page.getByRole("heading", { name: "Workspace overview" })).toBeVisible();
  const nav = page.getByRole("navigation", { name: "Primary" });
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  await expect(page.locator(".metric-questions strong")).toHaveText("6");
  await expect(page.locator(".metric-requests strong")).toHaveText("10");
  await expect(page.locator(".metric-micros strong")).toHaveText("$0.90");
  await expect(page.getByText(/estimated or missing prices/)).toBeVisible();
  await page.getByLabel("Reporting period").selectOption("1");
  await expect(page.locator(".metric-micros strong")).toHaveText("$0.45");
  await expect(page.getByText(/estimated or missing prices/)).toHaveCount(0);
  await page.locator(".metric-questions").click();
  await expect(page).toHaveURL(/\?usage&metric=questions/);
  await expect(page.getByRole("heading", { name: "Questions by channel" })).toBeVisible();
  await page.locator(".metric-micros").click();
  await expect(page.getByRole("heading", { name: "Spend by channel" })).toBeVisible();
  await expect(page.locator(".breakdown")).toContainText("$0.45");
  await page.route("**/api/workspace/activity", (route) =>
    route.fulfill({
      json: {
        as_of: "2026-12-20T00:02:00Z",
        events: [
          {
            channel: channel.id,
            started_at: "2026-12-20T00:00:00Z",
            category: "mention",
            status: "complete",
          },
        ],
      },
    }),
  );
  await nav.getByRole("link", { name: "Recent activity" }).click();
  await expect(page.locator(".usage-event")).toContainText("2 min ago");
  await expect(page.locator(".usage-event")).toContainText("#engineering");
  await page.getByRole("button", { name: "Daily totals" }).click();
  await expect(page).toHaveURL(/\?activity&daily/);
  await expect(page.locator(".usage-event")).toHaveCount(1);
  await page.getByLabel("Filter by channel").selectOption(channel.id);
  await expect(page.locator(".usage-event")).toContainText("3 questions");
  await page.getByRole("button", { name: "Toggle sidebar" }).click();
  await nav.getByRole("link", { name: "Usage & costs" }).click();
  await expect(page.getByRole("heading", { name: "Usage & costs" })).toBeVisible();
  await page.getByRole("button", { name: "Toggle sidebar" }).click();
  await page.getByRole("button", { name: "Manage pinned channels" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "#engineering" }).click();
  await page.getByRole("button", { name: "Done", exact: true }).click();
  await page.reload();
  await expect(nav.getByText("Pinned channels")).toBeVisible();
  await page.keyboard.press("Control+k");
  await page.getByRole("searchbox").fill("network");
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/settings=security/);
});

test("usage failure leaves navigation usable and retries without manufacturing totals", async ({
  page,
  api,
}) => {
  api.settings = live;
  await page.route(
    "**/api/workspace/usage",
    (route) => route.fulfill({ status: 503, json: { error: "Unavailable" } }),
    { times: 1 },
  );
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto("/");
  await expect(page.getByRole("alert")).toContainText("Usage data is unavailable");
  await expect(page.locator(".usage-metric")).toHaveCount(0);
  await page.getByRole("button", { name: "Retry" }).click();
  await expect(page.locator(".metric-requests strong")).toHaveText("0");
  await expect(page.getByText("No usage in this period.")).toBeVisible();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
    true,
  );
  await page.getByRole("button", { name: "Menu", exact: true }).click();
  await page.getByRole("link", { name: "Connections", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Connections", exact: true })).toBeVisible();
});

test("a connected app opens its own drawer from the overview and survives refresh", async ({
  page,
  api,
}) => {
  const plugin = {
    plugin: "incident_reports",
    name: "Incident reports",
    connection: 42,
    revision: 1,
    channels: [],
    write_channels: [],
    writes: false,
    oauth: false,
  };
  api.settings = { ...live, plugins: [plugin] };
  await page.route("**/api/apps/installs", (route) =>
    route.fulfill({
      json: {
        installed: [{ ...plugin, state: "enabled", version: "1.0.0" }],
        pending: [],
        workers: [],
      },
    }),
  );
  await page.goto("/");
  await page.getByRole("button", { name: /Incident reports/ }).click();
  const drawer = page.getByRole("dialog", { name: "Manage Incident reports" });
  await expect(drawer).toBeVisible();
  await page.reload();
  await expect(drawer).toBeVisible();
  await drawer.getByRole("button", { name: "Close", exact: true }).click();
  await page.getByRole("link", { name: "Overview", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Workspace overview" })).toBeVisible();
});

test("the compact overview keeps the 24-hour user count separate from period totals", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    channels: [{ ...channel, active: true, reply_mode: "mentions", pending_sources: [] }],
    pending_sources: ["openrouter"],
  };
  await page.route("**/api/workspace/usage", (route) =>
    route.fulfill({
      json: {
        today: "2026-12-20",
        days: [
          {
            day: "2026-12-20",
            channel: channel.id,
            questions: 8,
            requests: 12,
            micros: 123000,
            unpriced: 0,
          },
        ],
        activity: {
          users: 3,
          hourly: [2, 1, 1],
          last: { C123: "2026-12-20T15:27:00Z" },
          as_of: "2026-12-20T15:30:00Z",
        },
      },
    }),
  );
  await page.goto("/");
  const people = page.getByRole("button", { name: /Active users/ });
  await expect(people.locator("strong")).toHaveText("3");
  await expect(people).toContainText("Last 24 hours");
  await page.getByLabel("Reporting period").selectOption("30");
  await expect(people.locator("strong")).toHaveText("3");
  await expect(page.locator("button.usage-line")).toContainText("3 min ago");
  for (const width of [1440, 1024, 390, 320]) {
    await page.setViewportSize({ width, height: 844 });
    await expectPlainDashboard(page);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    );
    await expect(page.locator(".app-header")).toHaveCSS("height", width > 760 ? "65px" : "58px");
    const panels = page.locator(".overview-columns > section");
    const left = await panels.first().boundingBox();
    const right = await panels.last().boundingBox();
    expect(width > 760 ? left!.y === right!.y : left!.y < right!.y).toBe(true);
  }
  await page.getByRole("button", { name: "Notifications" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("waiting for channel approval");
  await page.keyboard.press("Escape");
  await page.setViewportSize(desktopViewport);
  await page.getByRole("button", { name: "Help & resources" }).click();
  await expect(dialog.getByRole("link", { name: /Setup guides/ })).toBeVisible();
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: /Maya Chen, Workspace owner/i }).click();
  await expect(dialog.getByRole("button", { name: "Sign out" })).toBeVisible();
});

test("settings navigation precedes the editor on phones and stays compact on desktop", async ({
  page,
  api,
}) => {
  api.settings = live;
  await page.goto("/?settings=general");
  const nav = page.getByRole("navigation", { name: "Settings sections" });
  const defaults = page.getByRole("region", { name: "Workspace defaults" });
  await expect(defaults).toBeVisible();
  await page.setViewportSize({ width: 1440, height: 960 });
  expect(await nav.evaluate((el) => el.clientHeight)).toBeLessThan(360);
  for (const width of [320, 390]) {
    await page.setViewportSize({ width, height: 720 });
    expect(await nav.evaluate((el) => el.getBoundingClientRect().bottom)).toBeLessThanOrEqual(
      await defaults.evaluate((el) => el.getBoundingClientRect().top),
    );
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(width);
  }
  await nav.evaluate((el) => el.setAttribute("data-routing-test", "mounted"));
  await nav.getByRole("link", { name: "Security" }).click();
  await expect(page.getByRole("navigation", { name: "Breadcrumb" })).toContainText("Security");
  await expect(nav).toHaveAttribute("data-routing-test", "mounted");
  await expect(page.getByRole("region", { name: "Network restrictions" })).toBeVisible();
});

test("usage switches metrics and saves channel and default monthly limits", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    channels: [{ ...channel, active: true, reply_mode: "mentions", pending_sources: [] }],
  };
  const budget = { revision: 1, channel_month_micros: 50000000 };
  const row = { channel: channel.id, name: channel.name, month_budget: null as number | null };
  await page.route("**/api/workspace/usage", (route) =>
    route.fulfill({
      json: {
        today: "2026-12-20",
        days: [],
        activity: {
          users: 2,
          by_channel: { [channel.id]: 2 },
          hourly: [2],
          last: {},
          as_of: "2026-12-20T00:00:00Z",
        },
      },
    }),
  );
  await page.route("**/api/workspace/costs", (route) => {
    if (route.request().method() === "POST") {
      expect(route.request().postDataJSON()).toEqual({
        revision: 1,
        channel_month_micros: 10000000,
      });
      budget.channel_month_micros = 10000000;
    }
    return route.fulfill({ json: { budget, channels: [row] } });
  });
  await page.route("**/api/channels/" + channel.id + "/budget", (route) => {
    expect(route.request().postDataJSON()).toEqual({ month_micros: 25000000 });
    row.month_budget = 25000000;
    return route.fulfill({ json: { budget, channels: [row] } });
  });
  await page.goto("/?usage&metric=micros");
  await expect(page.locator(".metric-micros")).toHaveAttribute("aria-pressed", "true");
  await page.locator(".metric-requests").click();
  await expect(page.locator(".breakdown")).toContainText("2 users");
  const limit = page.getByLabel("engineering monthly budget");
  await limit.selectOption("25000000");
  await expect(limit).toHaveValue("25000000");
  const defaults = page.getByLabel("Default budget");
  await defaults.selectOption("10000000");
  await expect(defaults).toHaveValue("10000000");
  await page.getByRole("button", { name: "View monthly cost ledger" }).click();
  await expect(page).toHaveURL(/settings=costs/);
});

test("recall metrics distinguish eligible runs, calls and successful lookups", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    channels: [{ ...channel, active: true, reply_mode: "mentions", pending_sources: [] }],
  };
  const sample = {
    eligible: 100,
    used: 20,
    calls: 30,
    hits: 18,
    empty: 9,
    errors: 3,
    timeouts: 0,
    refused: 0,
    truncated: 0,
    p95: 120,
  };
  const current = {
    runs: 100,
    automatic: 77,
    matched: 8,
    searched: 16,
    linkable: 12,
    cited: 5,
    unknown: 0,
    tools: [{ ...sample, used: 24 }, sample, { ...sample, used: 8 }],
  };
  await page.route("**/api/workspace/recall?*", (route) => {
    const q = new URL(route.request().url()).searchParams;
    return route.fulfill({
      json: {
        today: "2026-12-20",
        current: q.get("background") === "true" ? { ...current, runs: 0 } : current,
        previous: { ...current, tools: current.tools.map((t) => ({ ...t, used: 12 })) },
        daily: [
          [12, 3, 2, 0],
          [18, 4, 4, 2],
          [0, 0, 0, 0],
          [15, 4, 3, 1],
          [17, 3, 1, 1],
          [16, 4, 4, 2],
          [22, 6, 6, 2],
        ],
        groups: [
          {
            runs: 66,
            median: 2350,
            p95: 4200,
            tokens: 1350,
            measured: 66,
            priced: 66,
            micros: 1730,
          },
          {
            runs: 14,
            median: 2890,
            p95: 7100,
            tokens: 1810,
            measured: 14,
            priced: 13,
            micros: 2150,
          },
          {
            runs: 10,
            median: 3450,
            p95: 7800,
            tokens: 2280,
            measured: 10,
            priced: 10,
            micros: 2930,
          },
          { runs: 10, median: 4190, p95: 9320, tokens: 2890, measured: 10, priced: 0, micros: 0 },
        ],
      },
    });
  });
  await page.goto("/?activity&daily");
  const section = page.getByRole("region", { name: "Agent recall" });
  await expect(section.getByText("20%", { exact: true })).toBeVisible();
  await expect(section.getByText("66.7%")).toBeVisible();
  await expect(section.getByText(/18 \/ 27 successful calls/)).toBeVisible();
  await expect(section.getByText(/8 \/ 16/)).toBeVisible();
  await expect(section.getByRole("img")).toHaveCount(7);
  await section.getByText("Compare time, tokens and cost").click();
  await expect(section.getByText("0 / 10", { exact: true })).toBeVisible();
  if (process.env.HOOT_RECALL_SCREENSHOT) {
    await page.setViewportSize({ width: 1360, height: 1450 });
    await section.screenshot({ path: process.env.HOOT_RECALL_SCREENSHOT });
  }
  await page.getByLabel("Recall tool").selectOption("0");
  await expect(section.getByText("24%", { exact: true })).toBeVisible();
  await page.setViewportSize({ width: 375, height: 812 });
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
    true,
  );
  await page.getByLabel("Run type").selectOption("true");
  await expect(section.getByText("No recorded runs for this selection.")).toBeVisible();
});

test("recorded insights drive activity, distinct users and app performance", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    channels: [{ ...channel, active: true, reply_mode: "mentions", pending_sources: [] }],
  };
  const last = "2026-12-20T09:00:00Z";
  const as_of = "2026-12-20T09:03:00Z";
  const period = (users: number) => {
    const total = { users, previous: 2, runs: 4, successes: 3, average_ms: 2400, last };
    return {
      total,
      channels: { C123: total },
      apps: {
        github: { calls: 4, errors: 1, last },
        github_code_app: { calls: 3, errors: 0, last },
        github_code_oauth: { calls: 2, errors: 1, last },
      },
    };
  };
  await page.route("**/api/workspace/usage", (route) =>
    route.fulfill({
      json: {
        today: "2026-12-20",
        days: [
          {
            channel: channel.id,
            day: "2026-12-20",
            questions: 4,
            micros: 400000,
            requests: 5,
            unpriced: 0,
          },
        ],
        activity: { users: 1, by_channel: { C123: 1 }, hourly: [1], last: { C123: last }, as_of },
        insights: {
          since: "2026-11-30T10:00:00Z",
          daily: { 0: 1 },
          periods: { 1: period(1), 7: period(3), 30: period(4) },
        },
      },
    }),
  );
  await page.route("**/api/workspace/activity", (route) =>
    route.fulfill({
      json: {
        as_of,
        events: [
          {
            channel: channel.id,
            category: "mention",
            status: "complete",
            duration_ms: 2400,
            started_at: last,
            action: { app: "github", kind: "pull_request", outcome: "ok" },
          },
        ],
      },
    }),
  );
  await page.goto("/");
  const event = page.locator(".usage-event").first();
  await expect(event).toContainText("Looked up pull requests");
  await expect(event).toContainText("GitHub");
  await expect(event).toContainText("2.4 s");
  await expect(page.locator(".metric-requests strong")).toHaveText("3");
  await expect(page.locator(".metric-requests")).toContainText("50%");
  await page.locator(".metric-requests").click();
  await expect(page.locator(".breakdown")).toContainText("3 users");
  const perf = page.getByRole("region", { name: "Performance" });
  await expect(perf).toContainText("$0.10");
  await expect(perf).toContainText("75%");
  await expect(perf).toContainText("2.4 s");
  await expect(page.getByRole("region", { name: "App usage" })).toContainText("25%");
  const code = page.locator(".app-stats").filter({ hasText: "GitHub Code" });
  await expect(code).toHaveCount(1);
  await expect(code).toContainText("20%");
  await page.getByLabel("Reporting period").selectOption("30");
  await expect(page.locator(".metric-requests")).toContainText("Since 2026-11-30");
  await expect(page.locator(".breakdown")).toContainText("4 users");
  await page.setViewportSize({ width: 320, height: 700 });
  await expect.poll(() => page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
});
