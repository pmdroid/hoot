// Generated Apps screens against the PAS-3915 setup fixtures and the host API
// exchanges in packages/sdk/fixtures/setup/apps-api.json. No plugin used here is
// registered anywhere in ui/src: every card and control comes from metadata.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, test as base, type Page } from "@playwright/test";
import type { AppsResponse, Connection, PluginEntry, SetupManifest } from "../src/setup";

const fixtures = resolve(process.cwd(), "../packages/sdk/fixtures/setup");
const manifest: SetupManifest = JSON.parse(readFileSync(fixtures + "/manifest.json", "utf8"));
const contract = JSON.parse(readFileSync(fixtures + "/apps-api.json", "utf8")) as {
  connections: Record<string, Connection>;
  exchanges: {
    method: string;
    path: string;
    status?: number;
    request?: object;
    response?: unknown;
  }[];
};
const entry = (id: string) => structuredClone(manifest.plugins.find((p) => p.id === id)!);
const sample = entry("sample_agent");
const github = entry("github");
// A plugin id the dashboard has never seen, with a supported schema.
const beacon: PluginEntry = {
  ...entry("sample_agent"),
  id: "beacon_ops",
  display_name: "Beacon Ops",
  summary: "Page the on-call rotation from an approved channel.",
  category: "observability",
  guide: ["Create a Beacon Ops token.", "Upload the signing certificate."],
};
beacon.sections = [
  {
    id: "signing",
    title: "Signing",
    fields: [
      {
        id: "certificate",
        kind: "file",
        label: "Signing certificate",
        accept: [".pem", ".crt"],
        max_bytes: 64,
        required: true,
      },
    ],
  },
];
beacon.sources = [];
const exchange = (index: number) => contract.exchanges[index]!;
const saved = contract.connections.sample_agent!;
const REV = sample.revision;

type Post = {
  path: string;
  body: object | null;
  response: unknown;
  status: number;
  delay?: number;
  after?: () => void;
};
type Api = {
  apps: AppsResponse;
  /** Queue an expected POST. Every queued POST must arrive, in order, with this body. */
  expect: (post: Partial<Post> & { path: string; body: object | null }) => void;
};

const test = base.extend<{ api: Api }>({
  api: async ({ page, baseURL }, use) => {
    const origin = new URL(baseURL!).origin;
    const failures: string[] = [];
    const posts: Post[] = [];
    const api: Api = {
      apps: { manifest: { version: 1, plugins: [sample, github, beacon] }, connections: {} },
      expect(post) {
        posts.push({ response: null, status: post.response === undefined ? 204 : 200, ...post });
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
      if (path === "/" || /^\/assets\/[\w-]+\.(css|png|js)$/.test(path)) {
        const file =
          path === "/assets/app.js"
            ? "dist/app.js"
            : path === "/"
              ? "../assets/index.html"
              : ".." + path;
        return route.fulfill({ path: resolve(process.cwd(), file) });
      }
      // The host's generic OAuth/App start route, after the provider, returns
      // to the deep link. Playwright does not route the target of a fulfilled
      // 3xx, so the stand-in callback navigates with a refresh instead.
      if (path === "/auth/apps/github/start")
        return route.fulfill({
          contentType: "text/html",
          body: '<meta http-equiv="refresh" content="0;url=/?app=github&connect=connected">',
        });
      if (req.method() === "POST") {
        const next = posts.shift();
        if (!next || "/api/" + next.path !== path) return reject();
        expect.soft(req.headers()["x-csrf-token"]).toBe("test-csrf");
        expect.soft(req.postData() ? req.postDataJSON() : null, path).toEqual(next.body);
        if (next.delay) await new Promise((r) => setTimeout(r, next.delay));
        next.after?.();
        try {
          return next.response === null
            ? await route.fulfill({ status: next.status })
            : await route.fulfill({ status: next.status, json: next.response });
        } catch {
          // The renderer aborted a superseded request.
          return;
        }
      }
      if (path === "/api/session")
        return route.fulfill({
          json: {
            actor: "U123",
            name: "Maya Chen",
            role: "owner",
            team_id: "T123",
            team: "Northstar",
            csrf: "test-csrf",
            slack_role: "Workspace owner",
            admins: [],
          },
        });
      if (path === "/api/settings")
        return route.fulfill({
          json: { revision: 1, active: true, openrouter: null, sentry: null, channel: "C123" },
        });
      if (path === "/api/apps") return route.fulfill({ json: api.apps });
      return reject();
    });
    await use(api);
    expect(failures).toEqual([]);
    expect(
      posts.map(({ path }) => path),
      "Expected requests never sent",
    ).toEqual([]);
  },
});

const button = (page: Page, name: string | RegExp) =>
  page.getByRole("button", { name, exact: typeof name === "string" });
const card = (page: Page, name: string) =>
  page.locator("section.panel").filter({ has: page.getByRole("heading", { name, exact: true }) });
const picker = (page: Page, label: string) =>
  page.getByRole("button", { name: new RegExp("^" + label + ":") });
const shot = (page: Page, name: string) =>
  page.screenshot({ path: "test-results/screenshots/" + name + ".png", fullPage: true });

test("a fixture-only plugin sets up dynamic options and saves without a frontend registration", async ({
  page,
  api,
}) => {
  await page.goto("/");
  await button(page, "Apps").click();
  // Cards for every manifest entry, including an id the dashboard never saw.
  for (const name of ["Sample Agent", "GitHub", "Beacon Ops"])
    await expect(card(page, name)).toHaveCount(1);
  await expect(card(page, "Beacon Ops")).toContainText("Observability");
  await card(page, "Sample Agent").getByRole("button", { name: "Connect" }).click();
  await expect(page).toHaveURL(/\/\?app=sample_agent$/);
  for (const step of sample.guide) await expect(page.getByText(step)).toBeVisible();
  await expect(picker(page, "Organization")).toBeDisabled();
  await expect(picker(page, "Organization")).toContainText("Test the connection to load options");
  await expect(picker(page, "Repository")).toContainText("Choose organization first");

  // Validation runs before anything is sent and focuses the first problem.
  await button(page, "Connect").click();
  await expect(page.getByText("API key is required.")).toBeVisible();
  await expect(page.getByText("Organization is required.")).toBeVisible();
  await expect(page.getByText("Channel is required.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: /^API key/ })).toBeFocused();

  const test1 = exchange(1);
  api.expect({ path: "apps/sample_agent/test", body: test1.request!, response: test1.response });
  await page.getByRole("textbox", { name: /^API key/ }).fill("sk-fixture-unsaved");
  await button(page, "Test connection").click();
  await expect(page.getByText("Connected to Acme Inc.")).toBeVisible();

  // Keyboard only: open, move and choose.
  const orgs = exchange(3);
  api.expect({ path: "apps/sample_agent/options", body: orgs.request!, response: orgs.response });
  await picker(page, "Organization").focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("option", { name: "Acme Inc" })).toBeVisible();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(picker(page, "Organization")).toContainText("Acme Inc");
  await expect(picker(page, "Organization")).toBeFocused();

  // A slow response for an older query never replaces the newer one.
  const repoBody = { revision: REV, field: "repository", inputs: { organization: "acme" } };
  api.expect({
    path: "apps/sample_agent/options",
    body: { ...repoBody, draft: "draft-7f3a" },
    response: { options: [{ value: "acme/stale", label: "acme/stale" }] },
    delay: 700,
  });
  const first = exchange(4);
  const next = exchange(5);
  api.expect({ path: "apps/sample_agent/options", body: first.request!, response: first.response });
  await picker(page, "Repository").click();
  await expect(page.getByText("Loading options…")).toBeVisible();
  await page.getByRole("combobox", { name: "Search repository" }).fill("api");
  await expect(page.getByRole("option", { name: /acme\/api-docs/ })).toBeVisible();
  await page.waitForTimeout(900);
  await expect(page.getByRole("option", { name: /acme\/stale/ })).toHaveCount(0);
  api.expect({ path: "apps/sample_agent/options", body: next.request!, response: next.response });
  await button(page, "Load more").click();
  await page.getByRole("option", { name: /acme\/api-gateway/ }).click();
  await expect(picker(page, "Repository")).toContainText("acme/api-gateway");

  // Conditional controls follow the toggle.
  await expect(page.getByLabel("Pull request title prefix")).toHaveCount(0);
  await page.getByRole("switch", { name: /Open a pull request/ }).check();
  await page.getByLabel("Pull request title prefix (optional)").fill("[hoot]");
  await page.getByLabel(/Time limit in minutes/).fill("500");

  const channels = exchange(6);
  api.expect({
    path: "apps/sample_agent/options",
    body: channels.request!,
    response: channels.response,
  });
  await picker(page, "Channel").click();
  await page.getByRole("option", { name: "#engineering" }).click();

  await button(page, "Connect").click();
  await expect(page.getByText("Time limit in minutes must be between 5 and 120.")).toBeVisible();
  await page.getByLabel(/Time limit in minutes/).fill("45");
  await shot(page, "setup-desktop");

  const save = exchange(8);
  const connection = { ...saved, settings_revision: 1, values: (save.request as never)["values"] };
  api.expect({
    path: "apps/sample_agent/save",
    body: save.request!,
    response: { connection },
    after: () => (api.apps.connections = { sample_agent: connection }),
  });
  await button(page, "Connect").click();
  await expect(
    page.getByText(/Sample Agent settings saved\. Channel access is unchanged/),
  ).toBeVisible();
  await expect(page.getByText("Stored ••••", { exact: true })).toBeVisible();
  await expect(page.getByText("Waiting for review")).toBeVisible();
  const storage = await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]));
  expect(storage).not.toContain("sk-fixture");
});

test("stored secrets stay masked, unsaved input is dropped on navigation, and rotation recovers from errors", async ({
  page,
  api,
}) => {
  api.apps.connections = { sample_agent: saved };
  await page.goto("/?app=sample_agent");
  await expect(page.getByRole("heading", { name: "Sample Agent", exact: true })).toBeVisible();
  await expect(page.getByText("Acme Inc").first()).toBeVisible();
  await expect(picker(page, "Organization")).toContainText("Acme Inc");
  await expect(page.getByText("Stored ••••. Leave empty to keep it.")).toBeVisible();
  // No input carries a stored value.
  for (const input of await page.locator("input[type=password]").all())
    await expect(input).toHaveValue("");

  await page.getByLabel(/Webhook signing secret/).fill("whsec-unsaved");
  await button(page, "Apps").click();
  await card(page, "Sample Agent").getByRole("button", { name: "Manage" }).click();
  await expect(page.getByLabel(/Webhook signing secret/)).toHaveValue("");

  page.on("dialog", (dialog) => dialog.accept());
  await button(page, "Rotate credentials").click();
  await page.getByRole("textbox", { name: /^API key/ }).fill("sk-fixture-rotated");
  await button(page, "Delete stored value").click();
  await expect(page.getByText("The stored value will be deleted when you save.")).toBeVisible();

  const rotate = exchange(9);
  const rejected = exchange(10);
  api.expect({
    path: "apps/sample_agent/save",
    body: rotate.request!,
    status: 400,
    response: rejected.response,
  });
  await button(page, "Save changes").click();
  await expect(
    page.getByText("acme/api is no longer reachable with this key.").first(),
  ).toBeVisible();
  await expect(picker(page, "Repository")).toHaveAttribute("aria-invalid", "true");

  // Recovery: the typed key is still in this view, so saving again works.
  api.expect({
    path: "apps/sample_agent/save",
    body: rotate.request!,
    response: { connection: { ...saved, settings_revision: 8, stored: ["api_key"] } },
    after: () =>
      (api.apps.connections = {
        sample_agent: { ...saved, settings_revision: 8, stored: ["api_key"] },
      }),
  });
  await button(page, "Save changes").click();
  await expect(page.getByText(/settings saved/)).toBeVisible();
  await expect(page.getByText("Not stored.")).toBeVisible();

  api.expect({
    path: "apps/sample_agent/disconnect",
    body: { revision: REV, settings_revision: 8 },
    after: () => (api.apps.connections = {}),
  });
  await button(page, "Disconnect").click();
  await expect(page.getByText(/Sample Agent disconnected/)).toBeVisible();
  await expect(page.getByRole("textbox", { name: /^API key/ })).toBeVisible();
});

test("OAuth and GitHub App connections use generic host actions and file fields", async ({
  page,
  api,
}) => {
  await page.goto("/?app=github");
  await expect(page.getByRole("heading", { name: "GitHub", exact: true })).toBeVisible();
  // The auth choice decides which fields show.
  await expect(page.getByLabel(/Default repository/)).toBeVisible();
  await page.getByRole("radio", { name: /GitHub user OAuth/ }).check();
  await expect(page.getByLabel(/Default repository/)).toHaveCount(0);
  await expect(page.getByLabel("Client secret")).toBeVisible();
  await page.getByRole("radio", { name: /GitHub App/ }).check();

  await page.getByLabel("App ID").fill("12345");
  await page.getByLabel("App slug").fill("hoot-reader");
  await page.getByLabel("Installation owner").fill("acme");
  const key = page.getByLabel("Private key");
  await key.setInputFiles({ name: "key.txt", mimeType: "text/plain", buffer: Buffer.from("x") });
  await page.getByLabel(/Default repository/).fill("not a repository");
  await button(page, "Save and connect").click();
  await expect(page.getByText("Private key must be a .pem file.")).toBeVisible();
  await expect(page.getByText("Default repository is not in the expected format.")).toBeVisible();
  const pem = "-----BEGIN RSA PRIVATE KEY-----\nfixture\n-----END RSA PRIVATE KEY-----\n";
  await key.setInputFiles({
    name: "app.pem",
    mimeType: "application/x-pem-file",
    buffer: Buffer.from(pem),
  });
  await page.getByLabel(/Default repository/).fill("acme/api");
  await shot(page, "github-app-desktop");

  const connection: Connection = {
    status: "connected",
    setup_revision: github.revision,
    settings_revision: 1,
    auth: "github_app",
    values: { defaultRepository: "acme/api" },
    stored: ["app_id", "slug", "owner", "private_key"],
    channels: [],
  };
  api.expect({
    path: "apps/github/save",
    body: {
      revision: github.revision,
      settings_revision: null,
      auth: "github_app",
      values: { defaultRepository: "acme/api" },
      credentials: {
        app_id: "12345",
        slug: "hoot-reader",
        owner: "acme",
        private_key: Buffer.from(pem).toString("base64"),
      },
      secrets: {},
    },
    response: { connection },
    after: () => (api.apps.connections = { github: { ...connection, account: "acme" } }),
  });
  const install = exchange(12);
  api.expect({ path: "apps/github/connect", body: install.request!, response: install.response });
  await button(page, "Save and connect").click();
  // The host redirect lands back on the deep link with the result.
  await expect(page.getByText(/^Connected\. Saving did not share this app/)).toBeVisible();
  await expect(page).toHaveURL(/\/\?app=github$/);
  await expect(page.getByText("No channel can use this app yet.")).toBeVisible();
  await expect(button(page, "Install or update App")).toBeVisible();
});

test("a connect action never leaves the dashboard origin", async ({ page, api }) => {
  api.apps.connections = {
    github: {
      status: "connected",
      setup_revision: github.revision,
      settings_revision: 4,
      auth: "github_oauth",
      values: {},
      stored: ["client_id", "client_secret"],
      channels: [],
    },
  };
  api.expect({
    path: "apps/github/connect",
    body: { revision: github.revision, settings_revision: 4, auth: "github_oauth" },
    response: { location: "//evil.example/steal" },
  });
  await page.goto("/?app=github");
  await button(page, "Authorize again").click();
  await expect(page.getByText("Hoot returned an invalid connection address.")).toBeVisible();
  await expect(page).toHaveURL(/\/\?app=github$/);
});

test("dropdowns show inaccessible, failure, retry and empty states", async ({ page, api }) => {
  api.apps.connections = { sample_agent: saved };
  const denied = exchange(7);
  const org = { revision: REV, field: "organization", inputs: {} };
  api.expect({
    path: "apps/sample_agent/options",
    body: denied.request!,
    status: 403,
    response: denied.response,
  });
  api.expect({
    path: "apps/sample_agent/options",
    body: org,
    status: 502,
    response: { error: "Sample Agent did not respond. Try again." },
  });
  api.expect({ path: "apps/sample_agent/options", body: org, response: { options: [] } });
  await page.goto("/?app=sample_agent");
  await picker(page, "Organization").click();
  await expect(page.getByText(/cannot read these options/)).toBeVisible();
  await button(page, "Retry").click();
  await expect(page.getByText("Sample Agent did not respond. Try again.")).toBeVisible();
  await button(page, "Retry").click();
  await expect(page.getByText("No options available.")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(picker(page, "Organization")).toBeFocused();
  // Changing the organization clears the dependent repository.
  await button(page, "Clear organization").click();
  await expect(picker(page, "Repository")).toContainText("Choose organization first");
});

test("unknown manifest versions and unsupported entries fail closed", async ({ page, api }) => {
  const future = structuredClone(beacon);
  future.id = "future_app";
  future.display_name = "Future App";
  (future.sections[0]!.fields[0] as { kind: string }).kind = "colorPicker";
  api.apps.manifest.plugins.push(future);
  await page.goto("/?app=future_app");
  await expect(
    page.getByText(/Future App needs a newer Hoot dashboard \(field kind colorPicker\)/),
  ).toBeVisible();
  await button(page, "Back to Apps").click();
  await expect(card(page, "Future App")).toContainText("Unavailable");
  await expect(card(page, "Future App").getByRole("button")).toHaveCount(0);

  api.apps = { manifest: { version: 2, plugins: [] }, connections: {} };
  await page.goto("/?app=sample_agent");
  await expect(page.getByText(/version this dashboard cannot read/)).toBeVisible();
});

test.describe("mobile", () => {
  test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  test("the generated setup screen fits a phone", async ({ page, api }) => {
    api.apps.connections = { sample_agent: saved };
    await page.goto("/");
    await button(page, "Apps").click();
    await shot(page, "apps-mobile");
    await card(page, "Sample Agent").getByRole("button", { name: "Manage" }).click();
    await expect(picker(page, "Organization")).toContainText("Acme Inc");
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);
    await shot(page, "setup-mobile");
  });
});
