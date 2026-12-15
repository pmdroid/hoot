import { resolve } from "node:path";
import { expect, test as base, type Page } from "@playwright/test";
import type { Model, LoginSession, Settings, CredentialForm } from "../src/types";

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
        return route.fulfill({ status: 303, headers: { location: "/" } });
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
                  admins: role === "owner" ? [owner] : [],
                },
        });
      }
      if (api.role !== "owner" && api.role !== "admin") return reject();
      if (path === "/api/settings") return route.fulfill({ json: api.settings });
      // The bundled providers declare Apps setup, but until the host can read
      // for them their entries are inactive and the built-in cards stay.
      if (path === "/api/apps/setup")
        return route.fulfill({
          json: {
            version: 1,
            connection: "shared",
            plugins: ["datadog", "github", "linear", "sentry"].map((id) => ({
              setup: {
                id,
                revision: "0".repeat(64),
                display_name: "Generated " + id,
                summary: "Inactive entry.",
                category: "other",
                guide: ["Step."],
                auth: [],
                sections: [],
                sources: [],
                actions: [],
              },
              active: false,
              needs_review: false,
              settings: {
                revision: 0,
                schema_revision: null,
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
  await expect(button(page, /^Admins$/)).toHaveCount(0);
  api.expectPost("claim", null, null);
  await button(page, /Claim ownership/).click();
  await expect(page.getByText("Setup checklist")).toBeVisible();
  await expect(button(page, /^Admins$/)).toBeVisible();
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

test("saving the Sentry project leaves Hoot paused until a verified channel is activated", async ({
  page,
  api,
}) => {
  api.settings = { ...empty, revision: 2, openrouter: configured.openrouter };
  const key = "synthetic-sentry";
  api.expectPost(
    "settings/test",
    { provider: "sentry", revision: 2, key, target: "all" },
    {
      test_id: "source-proof",
      expires_in: 300,
      source: { org: "*", project: "*", environment: "*" },
    },
  );
  api.expectPost("settings/save", { test_id: "source-proof" }, configured);
  api.expectPost("channel", { channel: channel.id }, channel);
  api.expectPost("settings/activate", { channel: channel.id, revision: 3 }, live);
  api.expectPost("settings/pause", {}, { ...live, active: false, revision: 5 });
  await page.goto("/");
  await button(page, /Data sources/).click();
  await page
    .locator("section.panel")
    .filter({ has: page.getByRole("heading", { name: "Sentry", exact: true }) })
    .getByRole("button", { name: "Connect" })
    .click();
  await page.getByPlaceholder(/Paste a dedicated/).fill(key);
  await expect(
    page.getByPlaceholder(/Organization slug|Project slug|Environment name/),
  ).toHaveCount(0);
  await button(page, /Test connection/).click();
  await button(page, /Save connection/).click();
  await expect(page.getByText(/Sentry saved/)).toBeVisible();
  await expect(button(page, /Pause Hoot/)).toHaveCount(0);
  await button(page, /Review activation/).click();
  await page.getByRole("combobox", { name: "Internal public channel" }).selectOption(channel.id);
  await expect(page.getByText(/Full members in #engineering/)).toBeVisible();
  await expect(page.getByText(/@Hoot follow this channel/)).toBeVisible();
  await button(page, /Activate Hoot/).click();
  await expect(page.getByText("Hoot is live")).toBeVisible();
  await button(page, /Pause Hoot/).click();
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
    { test_id: "switch-proof", expires_in: 300, tools: false },
  );
  api.expectPost(
    "settings/save",
    { test_id: "switch-proof" },
    { ...live, revision: 5, openrouter: { model: chat.id, tools: false } },
  );
  await page.goto("/");
  await expect(page.getByText("Hoot is live")).toBeVisible();
  await expect(button(page, /^Admins$/)).toHaveCount(0);
  await button(page, /OpenRouter/).click();
  await button(page, /Gemini Flash/).click();
  await button(page, /DeepSeek R1/).click();
  await button(page, /Test model/).click();
  await button(page, /Save model/).click();
  await expect(page.getByText(/OpenRouter saved/)).toBeVisible();
  await expect(page.getByText(chat.id, { exact: true })).toBeVisible();
  await expect(button(page, /Pause Hoot/)).toBeVisible();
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
  await button(page, /^Apps$/).click();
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
  await button(page, /^Activation$/).click();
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

for (const expanded of [false, true]) {
  for (const provider of ["linear", "datadog"] as const) {
    test(
      (expanded ? "configure expanded tools for " : "configure and disconnect ") + provider,
      async ({ page, api }) => {
        api.settings = live;
        const dd = provider === "datadog";
        const name = dd ? "Datadog" : "Linear";
        const site = expanded ? "us3.datadoghq.com" : "datadoghq.eu";
        const target = dd ? site : "All accessible projects";
        api.expectPost(
          "settings/test",
          {
            revision: 4,
            provider,
            ...(dd ? { target } : {}),
            key: dd ? "api:app" : expanded ? "api:writer" : "api",
          },
          { test_id: "app-proof", expires_in: 300 },
        );
        api.expectPost(
          "settings/save",
          { test_id: "app-proof" },
          { ...configured, [provider]: target, revision: 5 },
        );
        api.expectPost(
          "settings/disconnect",
          { provider, revision: 5 },
          { ...configured, revision: 6 },
        );
        await page.goto("/");
        await button(page, /^Apps$/).click();
        const card = page
          .locator("section.panel")
          .filter({ has: page.getByRole("heading", { name, exact: true }) });
        await card.getByRole("button", { name: "Connect" }).click();
        await page.getByPlaceholder(/Paste a dedicated/).fill("api");
        if (dd) {
          await page.getByPlaceholder("Service account application key").fill("app");
          await page.getByLabel("Datadog site").selectOption(site);
          await expect(page.getByLabel("Monitor ID")).toHaveCount(0);
        } else {
          await expect(page.getByLabel("Project UUID")).toHaveCount(0);
          if (expanded) await page.getByLabel("Optional separate Linear write key").fill("writer");
        }
        await button(page, /Test connection/).click();
        await button(page, /Save connection/).click();
        await expect(card).toContainText(target);
        await card.getByRole("button", { name: "Manage" }).click();
        page.once("dialog", (dialog) => dialog.accept());
        await button(page, /Disconnect/).click();
        await expect(page.getByText(/disconnected/)).toBeVisible();
      },
    );
  }
}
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

test("connect a shared Linear app without entering API keys", async ({ page, api }) => {
  const project = "All accessible projects";
  api.settings = { ...live, linear_oauth_available: true };
  api.expectPost(
    "linear/authorize",
    { revision: 4, writes: false },
    { url: "https://linear.app/oauth/authorize?actor=app&state=test" },
  );
  await page.route("https://linear.app/oauth/authorize**", async (route) => {
    api.settings = {
      ...configured,
      linear_oauth_available: true,
      linear_oauth: true,
      linear: project,
      revision: 5,
    };
    await route.fulfill({
      status: 303,
      headers: { location: "https://hoot.local/?linear=connected" },
    });
  });
  await page.goto("/");
  await button(page, /^Apps$/).click();
  const card = page
    .locator("section.panel")
    .filter({ has: page.getByRole("heading", { name: "Linear", exact: true }) });
  await card.getByRole("button", { name: "Connect" }).click();
  await expect(page.getByLabel("Authentication")).toHaveValue("oauth");
  await expect(page.getByLabel("Allow confirmed issue changes")).not.toBeChecked();
  await expect(page.locator('input[type="password"]:visible')).toHaveCount(0);
  await expect(page.getByLabel("Project UUID")).toHaveCount(0);
  await button(page, /^Connect with Linear$/).click();
  await expect(page.getByText(/Linear app connected/)).toBeVisible();
  await expect(card).toContainText(project);
});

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
  await button(page, /^Apps$/).click();
  await button(page, /^Review channel access$/).click();
  await button(page, /Add Datadog to #engineering/).click();
  await expect(page.getByText(/Datadog added to #engineering/)).toBeVisible();
  await expect(page.getByText("#engineering", { exact: true }).first()).toBeVisible();
  await expect(page.getByText(/Not shared/)).toHaveCount(0);
});

test("GitHub App OAuth leaves a new installation pending channel review", async ({ page, api }) => {
  api.settings = { ...live, github_oauth_available: true };
  api.expectPost(
    "github/authorize",
    { owner: "acme", revision: 4 },
    { url: "https://github.com/login/oauth/authorize?state=test" },
  );
  await page.route("https://github.com/login/oauth/authorize**", async (route) => {
    api.settings = {
      ...live,
      github_oauth_available: true,
      github: "acme",
      pending_sources: ["github"],
      revision: 5,
    };
    await route.fulfill({
      status: 303,
      headers: { location: "https://hoot.local/?github=connected" },
    });
  });
  await page.goto("/");
  await button(page, /^Apps$/).click();
  const card = page
    .locator("section.panel")
    .filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) });
  await card.getByRole("button", { name: "Connect" }).click();
  await page.getByLabel("Organization or user login").fill("acme");
  await button(page, /^Connect with GitHub$/).click();
  await expect(card).toContainText("acme");
  await expect(card).toContainText("Not shared");
});

test("Sentry requests only ambiguous choices and clears them on token changes", async ({
  page,
  api,
}) => {
  api.settings = { ...empty, revision: 2, openrouter: configured.openrouter };
  const request = { provider: "sentry", revision: 2, key: "synthetic-token" };
  const scope = { org: source.org, project: source.project };
  api.expectPost("settings/test", request, {
    choose: "environment",
    options: ["production", "staging"],
    scope,
  });
  api.expectPost(
    "settings/test",
    { ...request, key: "another-token" },
    { choose: "environment", options: ["production", "staging"], scope },
  );
  api.expectPost(
    "settings/test",
    { ...request, key: "another-token", ...source },
    { test_id: "verified", expires_in: 300, source },
  );
  await page.goto("/");
  await button(page, /Data sources/).click();
  await page
    .locator("section.panel")
    .filter({ has: page.getByRole("heading", { name: "Sentry", exact: true }) })
    .getByRole("button", { name: "Connect" })
    .click();
  const token = page.getByPlaceholder(/Paste a dedicated/);
  const choice = page.getByRole("combobox", { name: "Environment" });
  await page.getByLabel("Sentry access").selectOption("one");
  await token.fill(request.key);
  await button(page, /Test connection/).click();
  await expect(choice).toHaveValue("");
  await expect(button(page, /Save connection/)).toHaveCount(0);
  await choice.selectOption("staging");
  await token.fill("another-token");
  await expect(choice).toHaveCount(0);
  await button(page, /Test connection/).click();
  await choice.selectOption("production");
  await button(page, /Test connection/).click();
  await expect(button(page, /Save connection/)).toBeVisible();
  await expect(page.getByText(/verified for northstar \/ checkout-api · production/)).toBeVisible();
});

test("GitHub App uses the installation without user OAuth credentials", async ({ page, api }) => {
  api.settings = { ...live, github_app_available: true };
  api.expectPost(
    "github/authorize",
    { revision: 4 },
    { url: "https://github.com/apps/hoot-team/installations/new?state=fake" },
  );
  await page.route("https://github.com/apps/hoot-team/installations/new**", async (route) => {
    api.settings = { ...live, github: "acme", pending_sources: ["github"], revision: 5 };
    await route.fulfill({
      status: 303,
      headers: { location: "https://hoot.local/?github=connected" },
    });
  });
  await page.goto("/");
  await button(page, /^Apps$/).click();
  const card = page
    .locator("section.panel")
    .filter({ has: page.getByRole("heading", { name: "GitHub", exact: true }) });
  await card.getByRole("button", { name: "Connect" }).click();
  await expect(page.locator("input")).toHaveCount(0);
  await button(page, /Log in with GitHub/).click();
  await expect(card).toContainText("acme");
  await expect(card).toContainText("Not shared");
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

const linearClient: CredentialForm = {
  provider: "linear",
  id: "linear",
  label: "Linear OAuth",
  source: "none",
  callback: "https://hoot.local/auth/linear/callback",
  fields: [
    { name: "client_id", label: "Client ID", kind: "text", max_bytes: 256 },
    { name: "client_secret", label: "Client secret", kind: "secret", max_bytes: 4096 },
  ],
};
const githubApp: CredentialForm = {
  provider: "github",
  id: "github_app",
  label: "GitHub App",
  source: "none",
  callback: "https://hoot.local/auth/github/callback",
  fields: [
    { name: "app_id", label: "App ID", kind: "text", max_bytes: 20 },
    { name: "slug", label: "App slug", kind: "text", max_bytes: 100 },
    { name: "owner", label: "Installation owner", kind: "text", max_bytes: 39 },
    { name: "private_key", label: "Private key", kind: "file", accept: ".pem", max_bytes: 8192 },
  ],
};
async function openApp(page: Page, name: string) {
  await page.goto("/");
  await button(page, /^Apps$/).click();
  const card = page
    .locator("section.panel")
    .filter({ has: page.getByRole("heading", { name, exact: true }) });
  await card.getByRole("button", { name: "Connect" }).click();
}

test("OAuth credentials are write-only and saving enables login immediately", async ({
  page,
  api,
}) => {
  api.settings = { ...live, credential_forms: [linearClient, githubApp] };
  api.expectPost(
    "settings/credentials",
    {
      revision: 4,
      id: linearClient.id,
      fields: { client_id: "client", client_secret: "test-only" },
    },
    {
      ...live,
      revision: 5,
      linear_oauth_available: true,
      credential_forms: [{ ...linearClient, source: "database" }],
    },
  );
  api.expectPost(
    "settings/credentials",
    { revision: 5, id: linearClient.id, fields: {} },
    { ...api.settings, revision: 6 },
  );
  await openApp(page, "Linear");
  await expect(button(page, /GitHub App credentials/)).toHaveCount(0);
  const toggle = button(page, /Linear OAuth credentials/);
  await toggle.click();
  await expect(page.getByText(linearClient.callback)).toBeVisible();
  const secret = page.getByLabel("Client secret");
  await expect(secret).toHaveAttribute("type", "password");
  await secret.fill("discarded");
  await toggle.click();
  await toggle.click();
  await expect(secret).toHaveValue("");
  await page.getByLabel("Client ID").fill("client");
  await secret.fill("test-only");
  await button(page, /^Save credentials$/).click();
  await expect(button(page, /^Connect with Linear$/)).toBeVisible();
  await expect(toggle).toContainText("Saved in Hoot");
  await toggle.click();
  await expect(secret).toHaveValue("");
  page.once("dialog", (dialog) => dialog.accept());
  await button(page, /^Delete saved credentials$/).click();
  await expect(toggle).toContainText("Set up");
  await expect(button(page, /^Connect with Linear$/)).toHaveCount(0);
});

test("GitHub upload enforces the size limit and sends base64 bytes to Hoot", async ({
  page,
  api,
}) => {
  api.settings = { ...live, credential_forms: [githubApp] };
  const pem = Buffer.from("synthetic + / =\r\n");
  api.expectPost(
    "settings/credentials",
    {
      revision: 4,
      id: githubApp.id,
      fields: {
        app_id: "123",
        slug: "hoot-team",
        owner: "acme",
        private_key: pem.toString("base64"),
      },
    },
    {
      ...live,
      revision: 5,
      github_app_available: true,
      credential_forms: [{ ...githubApp, source: "database" }],
    },
  );
  await openApp(page, "GitHub");
  await button(page, /GitHub App credentials/).click();
  const file = page.getByLabel(/Private key/);
  await expect(file).toHaveAttribute("accept", ".pem");
  for (const buffer of [Buffer.alloc(8193), pem]) {
    await page.getByLabel("App ID").fill("123");
    await page.getByLabel("App slug").fill("hoot-team");
    await page.getByLabel("Installation owner").fill("acme");
    await file.setInputFiles({ name: "fixture.pem", mimeType: "application/x-pem-file", buffer });
    await button(page, /^Save credentials$/).click();
    if (buffer !== pem) {
      await expect(page.getByRole("alert")).toContainText("8192 bytes");
      await expect(file).toHaveValue("");
    }
  }
  await expect(button(page, /Log in with GitHub/)).toBeVisible();
  await expect(file).toHaveCount(0);
});
