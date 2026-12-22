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
const source = { org: "northstar", project: "checkout-api", environment: "production" };
const channel = { id: "C123", name: "engineering" };
const empty: Settings = {
  revision: 1,
  active: false,
  openrouter: null,
  sentry: null,
  channel: null,
};
const configured: Settings = {
  reply_mode: "mentions",
  ...empty,
  revision: 3,
  openrouter: { model: flash.id, tools: true },
  sentry: source,
};
const live = { ...configured, revision: 4, channel: channel.id, active: true };

type Api = {
  role: LoginSession["role"];
  settings: Settings;
  queue: object;
  extraAdmin?: boolean;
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
      if (/^\/docs\/(installation|slack|openrouter|sentry|linear|datadog|github)$/.test(path)) {
        return route.fulfill({ path: resolve(process.cwd(), "dist", path.slice(6) + ".html") });
      }
      if (path === "/" || /^\/assets\/[\w-]+\.(css|png|js)$/.test(path)) {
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
      if (path === "/api/settings") return route.fulfill({ json: api.settings });
      if (path === "/api/workspace/request-limits")
        return route.fulfill({
          json: {
            revision: 0,
            cost_micros: null,
            timeout_secs: null,
            max_cost_micros: 720_000,
            max_timeout_secs: 12,
            effective_cost_micros: 720_000,
            effective_timeout_secs: 12,
          },
        });
      if (path === "/api/workspace/queue") return route.fulfill({ json: api.queue });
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

test("a saved Sentry project stays paused until a verified channel is activated", async ({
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
  for (const provider of ["Slack", "OpenRouter", "Sentry", "Linear", "Datadog"]) {
    const link = page.getByRole("link", { name: new RegExp(provider + " setup guide") });
    await expect(link).toHaveAttribute("href", "/docs/" + provider.toLowerCase());
    await expect(link).toHaveAttribute("target", "_blank");
  }
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto("/docs/installation");
  for (const name of ["Installation", "Slack", "OpenRouter", "Sentry", "Linear", "Datadog"]) {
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

for (const provider of ["linear", "datadog"] as const) {
  test("activate a text-only model with only " + provider, async ({ page, api }) => {
    const target = provider === "linear" ? "All accessible projects" : "datadoghq.eu";
    api.settings = { ...empty, openrouter: { model: chat.id, tools: false }, [provider]: target };
    api.expectPost("channel", { channel: channel.id }, channel);
    api.expectPost(
      "settings/activate",
      { revision: 1, channel: channel.id },
      { ...api.settings, active: true, revision: 2, channel: channel.id },
    );
    await page.goto("/");
    await button(page, /Review and activate/).click();
    await expect(page.getByText(target, { exact: true })).toBeVisible();
    await page.getByRole("combobox", { name: "Internal public channel" }).selectOption(channel.id);
    await button(page, /Activate Hoot/).click();
    await expect(page.getByText("Hoot is live")).toBeVisible();
    await expect(
      page.getByText(provider === "linear" ? "@Hoot linear ENG-42" : "@Hoot datadog", {
        exact: true,
      }),
    ).toBeVisible();
  });
}

test("share one saved source with the active channel", async ({ page, api }) => {
  const saved: Settings = { ...live, datadog: "datadoghq.eu", pending_sources: ["datadog"] };
  api.settings = saved;
  api.expectPost("channel", { channel: channel.id }, channel);
  api.expectPost(
    "settings/activate",
    { revision: 4, channel: channel.id, add_source: "datadog" },
    { ...saved, pending_sources: [], revision: 5 },
  );
  api.expectPost("channel", { channel: channel.id }, channel);
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await button(page, /^Review channel access$/).click();
  await button(page, /Add Datadog to #engineering/).click();
  await expect(page.getByText(/Datadog added to #engineering/)).toBeVisible();
  await expect(page.getByText("#engineering", { exact: true }).first()).toBeVisible();
  await expect(page.getByText(/Not shared/)).toHaveCount(0);
});

test("an invitation preselects a second channel for explicit source approval", async ({
  page,
  api,
}) => {
  const ops = { id: "C456", name: "ops" };
  const first = { ...channel, active: true, reply_mode: "smart", pending_sources: [] };
  api.settings = { ...live, linear: "All accessible projects", channels: [first] };
  api.expectPost("channel", { channel: ops.id }, ops);
  api.expectPost(
    "settings/activate",
    { channel: ops.id, revision: 4, sources: ["sentry"] },
    {
      ...api.settings,
      channel: ops.id,
      revision: 5,
      channels: [
        first,
        { ...ops, active: true, reply_mode: "mentions", pending_sources: ["linear"] },
      ],
    },
  );
  await page.goto("/?setup_channel=C456");
  await expect(page.getByText("#ops · C456")).toBeVisible();
  await expect(page.getByText("C123 · smart")).toBeVisible();
  await page.getByRole("checkbox", { name: "Linear" }).uncheck();
  await button(page, /Activate Hoot →/).click();
  await expect(page.getByText("2 active · 2 configured")).toBeVisible();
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
  api.settings = { ...configured, sentry: null, plugins: [installed, second] };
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
  await expect(button(page, /Activate Hoot →/)).toBeDisabled();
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
  api.expectPost(
    "settings/activate",
    {
      revision: 4,
      channel: channel.id,
      plugin: { id: "sample", revision: 2, connection: 3, access: "read" },
    },
    { ...api.settings, plugins: [{ ...shared, write_channels: [] }], revision: 5 },
  );
  api.expectPost("channel", { channel: channel.id }, channel);
  await page.goto("/?setup_channel=C123");
  await expect(page.getByLabel("Sample access")).toHaveValue("write");
  await page.getByLabel("Sample access").selectOption("read");
  await button(page, /Save Sample access/).click();
  await expect(page.getByText(/Sample access updated for #engineering/)).toBeVisible();
  await expect(page.getByLabel("Sample access")).toHaveValue("read");
});

test("channel writes default to allowed but admins can require confirmation", async ({
  page,
  api,
}) => {
  api.settings = live;
  const available = ["tracker/create", "tracker/comment"];
  const read = { channel: channel.id };
  api.expectPost("channel", read, channel);
  api.expectPost("channel/actions", read, { available, version: "a", allow_all: true, tools: [] });
  api.expectPost(
    "channel/actions",
    { ...read, version: "a", allow_all: false, tools: [], after_outside: [] },
    { available, version: "b", allow_all: false, tools: [] },
  );
  api.expectPost(
    "channel/actions",
    { ...read, version: "b", allow_all: false, tools: [available[0]], after_outside: [] },
    { available, version: "c", allow_all: false, tools: [available[0]] },
  );
  api.expectPost(
    "channel/actions",
    { ...read, version: "c", allow_all: true, tools: [], after_outside: [] },
    { available, version: "d", allow_all: true, tools: [], after_outside: [] },
  );
  api.expectPost(
    "channel/actions",
    { ...read, version: "d", allow_all: true, tools: [], after_outside: [available[0]] },
    { available, version: "e", allow_all: true, tools: [], after_outside: [available[0]] },
  );
  await page.goto("/?setup_channel=C123");
  await button(page, /^Review write approvals$/).click();
  const save = button(page, /Save write approvals/);
  const confirm = page.getByRole("checkbox", { name: "Require confirmation for writes" });
  await expect(confirm).not.toBeChecked();
  await expect(save).toBeDisabled();
  if (process.env.HOOT_WRITE_DEFAULTS_SCREENSHOT) {
    await page.setViewportSize({ width: 1360, height: 1340 });
    await page.evaluate(() => window.scrollTo(0, 0));
    await page.screenshot({ path: process.env.HOOT_WRITE_DEFAULTS_SCREENSHOT });
  }
  await confirm.check();
  await save.click();
  await expect(save).toBeDisabled();
  await expect(confirm).toBeChecked();
  if (process.env.HOOT_WRITE_CONFIRMATION_SCREENSHOT) {
    await page.evaluate(() => window.scrollTo(0, 0));
    await page.screenshot({ path: process.env.HOOT_WRITE_CONFIRMATION_SCREENSHOT });
  }
  await page.getByRole("checkbox", { name: "tracker/create", exact: true }).check();
  await save.click();
  await expect(save).toBeDisabled();
  await confirm.uncheck();
  await save.click();
  await expect(page.getByText("Write approvals saved.")).toBeVisible();
  await expect(page.getByRole("checkbox", { name: "tracker/create", exact: true })).toHaveCount(0);
  // A run that holds outside content asks again unless the tool is excepted.
  const still = page.getByRole("checkbox", { name: "tracker/create after outside content" });
  await expect(still).not.toBeChecked();
  await still.check();
  await save.click();
  await expect(save).toBeDisabled();
  await expect(still).toBeChecked();
});

test("paid and delegated tools are listed apart and take no exception", async ({ page, api }) => {
  api.settings = live;
  const read = { channel: channel.id };
  api.expectPost("channel", read, channel);
  api.expectPost("channel/actions", read, {
    available: ["tracker/create", "agents/start_task"],
    always_ask: ["agents/start_task"],
    version: "a",
    allow_all: true,
    tools: [],
    after_outside: [],
  });
  await page.goto("/?setup_channel=C123");
  await button(page, /^Review write approvals$/).click();
  await expect(page.getByText(/Always confirmed, because they start paid/)).toContainText(
    "agents/start_task",
  );
  await expect(
    page.getByRole("checkbox", { name: "tracker/create after outside content" }),
  ).toBeVisible();
  await expect(page.getByRole("checkbox", { name: /agents\/start_task/ })).toHaveCount(0);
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
  const defaults = { mode: "mentions", mode_locked: false };
  api.settings = { ...live, channel_defaults: defaults };
  const changed = { mode: "smart_sleeping", mode_locked: false };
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

test("unsupported request controls explain their managed source", async ({ page, api }) => {
  api.settings = live;
  api.expectPost("models", {}, { models });
  await page.goto("/?settings=intelligence");
  await expect(page.getByRole("combobox", { name: "Reasoning effort" })).toBeDisabled();
  await expect(
    page.getByRole("combobox", { name: "Reasoning effort" }),
  ).toHaveAccessibleDescription(/not a workspace override/);
  await expect(page.getByRole("combobox", { name: "Chat timeout" })).toBeEnabled();
  await expect(page.getByRole("option", { name: "30 s (above server limit)" })).toBeDisabled();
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
  const status = availability.getByRole("combobox", { name: "Global status" });
  await expect(status).toHaveValue("paused");
  await expect(status).toBeDisabled();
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

test("managed security fields cannot be submitted", async ({ page, api }) => {
  api.settings = {
    ...live,
    runtime_policy: { thread_retention_days: 14, diagnostic_filter: "hoot=info" },
  };
  await page.goto("/?settings=security");
  const security = page.getByRole("region", { name: "Workspace security" });
  await expect(security.getByText("Writes need requester approval")).toBeVisible();
  await expect(security.getByText("New connections aren’t shared by default")).toBeVisible();
  await expect(security.locator("details, select")).toHaveCount(0);
  await page.goto("/?settings=advanced");
  const advanced = page.getByRole("region", { name: "Advanced workspace settings" });
  const retention = advanced.getByRole("combobox", { name: "Thread history" });
  await expect(retention).toBeDisabled();
  await expect(retention.locator("option:checked")).toHaveText("14 days");
  await expect(
    advanced.getByRole("combobox", { name: "Diagnostic detail" }).locator("option:checked"),
  ).toHaveText("hoot=info");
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
    ["/?settings=advanced", /Data and diagnostics/],
    ["/?activation", /Team replies/],
  ];
  for (const [url, text] of routes) {
    if (url.includes("intelligence")) api.expectPost("models", {}, { models: [] });
    if (url.includes("activation")) {
      await page.route("**/api/channel", (route) => route.fulfill({ json: channel }));
    }
    await page.goto(url);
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

test("interactive request limits show server ceilings and save the real revision", async ({
  page,
  api,
}) => {
  api.settings = live;
  api.expectPost("models", {}, { models });
  api.expectPost("models", {}, { models });
  let revision = 0;
  let cost: number | null = null;
  const endpoint = "**/api/workspace/request-limits";
  await page.route(endpoint, async (route) => {
    if (route.request().method() === "POST") {
      expect(route.request().postDataJSON()).toEqual({
        revision: 0,
        cost_micros: 250_000,
        timeout_secs: null,
      });
      revision += 1;
      cost = 250_000;
    }
    await route.fulfill({
      json: {
        revision,
        cost_micros: cost,
        timeout_secs: null,
        max_cost_micros: 720_000,
        max_timeout_secs: 12,
        effective_cost_micros: cost ?? 720_000,
        effective_timeout_secs: 12,
      },
    });
  });
  await page.goto("/?settings=intelligence");
  const limits = page.getByRole("region", { name: "Request limits" });
  await expect(limits.getByRole("option", { name: "30 s (above server limit)" })).toBeDisabled();
  const save = limits.getByRole("button", { name: "Save changes" });
  await expect(save).toBeDisabled();
  await limits.getByRole("combobox", { name: "Spend per request" }).selectOption("250000");
  await save.click();
  await expect(limits.getByRole("status")).toHaveText("Request limits saved.");
  await page.reload();
  await expect(limits.getByRole("combobox", { name: "Spend per request" })).toHaveValue("250000");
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
    ["Administrators", "administrators"],
    ["Security", "security"],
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

test("operator-configured independent reviewer is visible without changing the primary model", async ({
  page,
  api,
}) => {
  api.settings = {
    ...live,
    independent_review: {
      mode: "inherit",
      model: null,
      effective_model: "example/reviewer",
      default_model: "example/reviewer",
    },
  };
  api.expectPost("models", {}, { models });
  await page.setViewportSize(desktopViewport);
  await page.goto("/?settings=intelligence");
  const review = page.getByRole("region", { name: "Independent review" });
  await expect(review.getByText(/Currently using/)).toContainText("example/reviewer");
  await expect(review.getByRole("combobox", { name: "Review mode" })).toHaveValue("inherit");
  await expect(page.getByText("Currently saved: " + flash.id, { exact: true })).toBeVisible();
});

test("an admin picks the image model and sees the spend limits", async ({ page, api }) => {
  api.role = "admin";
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
  api.expectPost("models", {}, { models });
  api.expectPost("image-models", {}, { models: [{ id: "maker/painter", name: "Painter" }] });
  api.expectPost("settings/image-model", { revision: 4, model: "maker/painter" }, picked);
  api.expectPost("models", {}, { models }); // Primary picker after saving.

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

test("independent reviewer is off by default", async ({ page, api }) => {
  api.settings = {
    ...live,
    independent_review: {
      mode: "inherit",
      model: null,
      effective_model: null,
      default_model: null,
    },
  };
  api.expectPost("models", {}, { models });
  await page.goto("/?settings=intelligence");
  const review = page.getByRole("region", { name: "Independent review" });
  await expect(review.getByText("Currently off.", { exact: true })).toBeVisible();
  await expect(review.getByText("No operator model set.")).toBeVisible();
});

test("workspace admins can turn independent review off and choose a separate model", async ({
  page,
  api,
}) => {
  api.role = "admin";
  const inherited = {
    ...live,
    independent_review: {
      mode: "inherit" as const,
      model: null,
      effective_model: "example/reviewer",
      default_model: "example/reviewer",
    },
  };
  const off = {
    ...inherited,
    revision: 5,
    independent_review: {
      ...inherited.independent_review,
      mode: "off" as const,
      effective_model: null,
    },
  };
  const selected = {
    ...off,
    revision: 6,
    independent_review: {
      ...off.independent_review,
      mode: "selected" as const,
      model: chat.id,
      effective_model: chat.id,
    },
  };
  api.settings = inherited;
  api.expectPost("models", {}, { models });
  api.expectPost("settings/independent-review", { revision: 4, mode: "off" }, off);
  api.expectPost("models", {}, { models });
  api.expectPost("models", {}, { models }); // Reviewer's picker loads on request.
  api.expectPost(
    "settings/independent-review",
    { revision: 5, mode: "selected", model: chat.id },
    selected,
  );
  api.expectPost("models", {}, { models }); // Primary picker after saving.
  api.expectPost("models", {}, { models }); // Saved reviewer picker after saving.

  await page.setViewportSize(desktopViewport);
  await page.goto("/?settings=intelligence");
  const review = page.getByRole("region", { name: "Independent review" });
  const mode = review.getByRole("combobox", { name: "Review mode" });
  const save = review.getByRole("button", { name: "Save independent review" });
  await mode.selectOption("off");
  await save.click();
  await expect(review.getByText("Currently off.", { exact: true })).toBeVisible();
  await expect(mode).toHaveValue("off");
  await mode.selectOption("selected");
  await expect(save).toBeDisabled();
  await review.getByRole("button", { name: "Load models" }).click();
  await expect(review.getByRole("button", { name: /DeepSeek R1/ })).toBeVisible();
  await expect(review.getByRole("button", { name: /Gemini Flash/ })).toHaveCount(0);
  await review.getByRole("button", { name: /DeepSeek R1/ }).click();
  await save.click();
  await expect(review.getByText(/Currently using/)).toContainText(chat.id);
  await expect(mode).toHaveValue("selected");
  await expect(review.getByText(/Use explicit commands/)).toHaveCount(0);
  await expect(page.getByText("Currently saved: " + flash.id, { exact: true })).toBeVisible();
  await expect(save).toBeDisabled();
  if (process.env.HOOT_REVIEW_SCREENSHOT) {
    await review.scrollIntoViewIfNeeded();
    await page.screenshot({ path: process.env.HOOT_REVIEW_SCREENSHOT });
  }
});
