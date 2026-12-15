// Generated Apps screens against the PAS-3915 setup fixtures and the settings
// host API in packages/sdk/SETTINGS_API.md. The requests and responses below
// come from packages/sdk/fixtures/setup/api.json, which the Rust tests replay
// against the real host, so the renderer and host cannot drift apart. No
// plugin used here is registered anywhere in ui/src: every card and control
// comes from metadata.
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, test as base, type Page } from "@playwright/test";
import type { AppState, AppsResponse, PluginEntry, SetupManifest } from "../src/setup";

const fixtures = resolve(process.cwd(), "../packages/sdk/fixtures/setup");
const manifest: SetupManifest = JSON.parse(readFileSync(fixtures + "/manifest.json", "utf8"));
// The cloud agent fixture (PAS-3912): an API key, a target, an optional
// expiry and the host channel picker, with no agent-specific React.
const agent: PluginEntry = JSON.parse(
  readFileSync(resolve(process.cwd(), "../packages/sdk/fixtures/agent/manifest.json"), "utf8"),
).plugins[0];
const entry = (id: string) => structuredClone(manifest.plugins.find((p) => p.id === id)!);
const sample = entry("sample_agent");
const github = entry("github");
const REV = sample.revision;
const contract = JSON.parse(
  readFileSync(fixtures + "/api.json", "utf8").replaceAll("<setup.revision>", REV),
) as {
  exchanges: {
    method: string;
    path: string;
    status: number;
    request?: Record<string, any>;
    response?: Record<string, any>;
  }[];
};
// A plugin id the dashboard has never seen, with a supported schema.
const beacon: PluginEntry = {
  ...entry("sample_agent"),
  id: "beacon_ops",
  display_name: "Beacon Ops",
  summary: "Page the on-call rotation from an approved channel.",
  category: "observability",
  guide: ["Create a Beacon Ops token.", "Upload the signing certificate."],
  sources: [],
  sections: [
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
  ],
};

const api_ = (path: string) => path.replace(/^\/api\//, "");
/** One api.json exchange, with the sample entry in place of the `setup` placeholder. */
function exchange(index: number) {
  const ex = structuredClone(contract.exchanges[index]!);
  if (ex.response?.setup) ex.response.setup = sample;
  return { ...ex, path: api_(ex.path) };
}
const CANDIDATE = "6f1c2b9e-1d2a-4f60-9a51-2f0b8d3c7e10";

function state(setup: PluginEntry, saved?: Partial<AppState["settings"]>, active = true): AppState {
  return {
    setup,
    active,
    needs_review: false,
    settings: {
      revision: 0,
      schema_revision: null,
      auth: null,
      values: {},
      stored: {},
      credentials: {},
      ...saved,
    },
  };
}
/** The sample plugin as api.json's first save leaves it. */
const saved = () => structuredClone(exchange(4).response as AppState);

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
  set: (state: AppState) => void;
  /** Queue an expected POST. Every queued POST must arrive, in order, with this body. */
  expect: (post: Partial<Post> & { path: string; body: object | null }) => void;
};

const test = base.extend<{ api: Api }>({
  api: async ({ page, baseURL }, use) => {
    const origin = new URL(baseURL!).origin;
    const failures: string[] = [];
    const posts: Post[] = [];
    const api: Api = {
      apps: {
        version: 1,
        connection: "shared",
        plugins: [state(sample), state(github, {}, false), state(beacon)],
      },
      set(next) {
        api.apps.plugins = api.apps.plugins.map((p) => (p.setup.id === next.setup.id ? next : p));
      },
      expect(post) {
        posts.push({ response: null, status: 200, ...post });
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
      // Playwright does not route the target of a fulfilled 3xx, so the
      // stand-in OAuth return navigates with a refresh instead.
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
      if (path === "/api/apps/setup") return route.fulfill({ json: api.apps });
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
  // Cards for every active manifest entry, including an id the dashboard never saw.
  for (const name of ["Sample Agent", "Beacon Ops"]) await expect(card(page, name)).toHaveCount(1);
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

  const tested = exchange(1);
  api.expect({ path: tested.path, body: tested.request!, response: tested.response });
  await page.getByRole("textbox", { name: /^API key/ }).fill("sk-example");
  await button(page, "Test connection").click();
  await expect(page.getByText(/^Connection works\. Save within 5 minutes/)).toBeVisible();

  // Keyboard only: open, move and choose. A source without inputs sends none.
  api.expect({
    path: "apps/setup/sample_agent/options",
    body: { schema_revision: REV, field: "organization", candidate: CANDIDATE },
    response: { options: [{ value: "acme", label: "Acme Inc" }], cursor: null },
  });
  await picker(page, "Organization").focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("option", { name: "Acme Inc" })).toBeVisible();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(picker(page, "Organization")).toContainText("Acme Inc");
  await expect(picker(page, "Organization")).toBeFocused();

  // A slow response for an older query never replaces the newer one. Inputs
  // are keyed by the id of the field that supplies them.
  const repos = { schema_revision: REV, field: "repository", inputs: { organization: "acme" } };
  api.expect({
    path: "apps/setup/sample_agent/options",
    body: { ...repos, candidate: CANDIDATE },
    response: { options: [{ value: "acme/stale", label: "acme/stale" }], cursor: null },
    delay: 700,
  });
  const search = exchange(2);
  api.expect({ path: search.path, body: search.request!, response: search.response });
  await picker(page, "Repository").click();
  await expect(page.getByText("Loading options…")).toBeVisible();
  await page.getByRole("combobox", { name: "Search repository" }).fill("api");
  await expect(page.getByRole("option", { name: /acme\/api-docs/ })).toBeVisible();
  await page.waitForTimeout(900);
  await expect(page.getByRole("option", { name: /acme\/stale/ })).toHaveCount(0);
  api.expect({
    path: search.path,
    body: { ...search.request!, cursor: "2" },
    response: { options: [{ value: "acme/api-gateway", label: "acme/api-gateway" }], cursor: null },
  });
  await button(page, "Load more").click();
  await expect(page.getByRole("option", { name: /acme\/api-gateway/ })).toBeVisible();
  await page.getByRole("option", { name: /^acme\/api(?!-)/ }).click();
  await expect(picker(page, "Repository")).toContainText("acme/api");

  // Conditional controls follow the toggle.
  await expect(page.getByLabel("Pull request title prefix")).toHaveCount(0);
  await page.getByRole("switch", { name: /Open a pull request/ }).check();
  await page.getByLabel("Pull request title prefix (optional)").fill("[hoot]");
  await page.getByLabel(/^Model/).selectOption("fast");
  await page.getByLabel(/Time limit in minutes/).fill("500");
  await page.getByLabel(/Webhook signing secret/).fill("whsec-example");

  const channels = exchange(3);
  api.expect({
    path: channels.path,
    body: { ...channels.request!, candidate: CANDIDATE },
    response: channels.response,
  });
  await picker(page, "Channel").click();
  await page.getByRole("option", { name: "#incidents" }).click();

  await button(page, "Connect").click();
  await expect(page.getByText("Time limit in minutes must be between 5 and 120.")).toBeVisible();
  await page.getByLabel(/Time limit in minutes/).fill("45");
  await shot(page, "setup-desktop");

  const save = exchange(4);
  api.expect({
    path: save.path,
    body: save.request!,
    response: save.response,
    after: () => api.set(save.response as AppState),
  });
  await button(page, "Connect").click();
  await expect(
    page.getByText(/Sample Agent settings saved\. Channel access is unchanged/),
  ).toBeVisible();
  await expect(page.getByText("Stored ••••", { exact: true })).toBeVisible();
  const storage = await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]));
  expect(storage).not.toContain("sk-example");
});

test("stored secrets stay masked, unsaved input is dropped on navigation, and rotation recovers from errors", async ({
  page,
  api,
}) => {
  const current = saved();
  api.set(current);
  await page.goto("/?app=sample_agent");
  await expect(page.getByRole("heading", { name: "Sample Agent", exact: true })).toBeVisible();
  await expect(picker(page, "Organization")).toContainText("acme");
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
  await page.getByRole("textbox", { name: /^API key/ }).fill("sk-rotated");
  await button(page, "Delete stored value").click();
  await expect(page.getByText("The stored value will be deleted when you save.")).toBeVisible();

  // Every shown value goes back; the key and the cleared secret are explicit.
  const rotate = {
    revision: 1,
    schema_revision: REV,
    auth: "sample_agent_key",
    values: current.settings.values,
    private: { webhookSecret: { action: "clear" } },
    credentials: { action: "replace", fields: { api_key: "sk-rotated" } },
  };
  const stale = exchange(6);
  api.expect({
    path: stale.path,
    body: rotate,
    status: stale.status,
    response: stale.response,
  });
  await button(page, "Save changes").click();
  await expect(page.getByText(stale.response!.error).first()).toBeVisible();

  // Recovery: the typed key is still in this view, so saving again works.
  const rotated = structuredClone(current);
  rotated.settings.revision = 2;
  rotated.settings.stored = { webhookSecret: false };
  api.expect({
    path: stale.path,
    body: rotate,
    response: rotated,
    after: () => api.set(rotated),
  });
  await button(page, "Save changes").click();
  await expect(page.getByText(/settings saved/)).toBeVisible();
  await expect(page.getByText("Not stored.")).toBeVisible();

  const disconnect = exchange(7);
  api.expect({
    path: disconnect.path,
    body: disconnect.request!,
    response: state(sample),
    after: () => api.set(state(sample)),
  });
  await button(page, "Disconnect").click();
  await expect(page.getByText(/Sample Agent disconnected/)).toBeVisible();
  await expect(page.getByRole("textbox", { name: /^API key/ })).toBeVisible();
});

test("entries the host cannot serve yet keep the built-in card or show as unavailable", async ({
  page,
  api,
}) => {
  await page.goto("/");
  await button(page, "Apps").click();
  // GitHub's entry is inactive, so the built-in GitHub card stays and is the only one.
  await expect(card(page, "GitHub")).toHaveCount(1);
  await expect(card(page, "GitHub")).toContainText("Explore repositories");
  // An inactive entry with no built-in card is listed without an action.
  api.set(state(beacon, {}, false));
  await page.goto("/");
  await button(page, "Apps").click();
  await expect(card(page, "Beacon Ops")).toContainText("cannot connect it yet");
  await expect(card(page, "Beacon Ops").getByRole("button")).toHaveCount(0);
  await page.goto("/?app=beacon_ops");
  await expect(page.getByText(/not available on this Hoot server yet/)).toBeVisible();
});

test("OAuth and GitHub App choices drive fields, file checks and the connect redirect", async ({
  page,
  api,
}) => {
  api.set(state(github));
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

  const connected = state(github, {
    revision: 1,
    schema_revision: github.revision,
    auth: "github_app",
    values: { defaultRepository: "acme/api" },
  });
  api.expect({
    path: "apps/setup/github/save",
    body: {
      revision: 0,
      schema_revision: github.revision,
      auth: "github_app",
      values: { defaultRepository: "acme/api" },
      credentials: {
        action: "replace",
        fields: {
          app_id: "12345",
          slug: "hoot-reader",
          owner: "acme",
          private_key: Buffer.from(pem).toString("base64"),
        },
      },
    },
    response: connected,
    after: () => api.set(connected),
  });
  api.expect({
    path: "apps/setup/github/connect",
    body: { revision: 1, schema_revision: github.revision, auth: "github_app" },
    response: { location: "/auth/apps/github/start" },
  });
  await button(page, "Save and connect").click();
  // The host redirect lands back on the deep link with the result.
  await expect(page.getByText(/^Connected\. Saving did not share this app/)).toBeVisible();
  await expect(page).toHaveURL(/\/\?app=github$/);
  await expect(button(page, "Install or update App")).toBeVisible();
});

test("a connect action never leaves the dashboard origin", async ({ page, api }) => {
  api.set(
    state(github, {
      revision: 4,
      schema_revision: github.revision,
      auth: "github_oauth",
    }),
  );
  api.expect({
    path: "apps/setup/github/connect",
    body: { revision: 4, schema_revision: github.revision, auth: "github_oauth" },
    response: { location: "//evil.example/steal" },
  });
  await page.goto("/?app=github");
  await button(page, "Authorize again").click();
  await expect(page.getByText("Hoot returned an invalid connection address.")).toBeVisible();
  await expect(page).toHaveURL(/\/\?app=github$/);
});

test("dropdowns show inaccessible, failure, retry and empty states", async ({ page, api }) => {
  api.set(saved());
  const org = { schema_revision: REV, field: "organization" };
  const path = "apps/setup/sample_agent/options";
  api.expect({
    path,
    body: org,
    status: 403,
    response: { error: "You can't do that." },
  });
  api.expect({
    path,
    body: org,
    status: 502,
    response: { error: "The service could not be reached or returned an unexpected result." },
  });
  api.expect({ path, body: org, response: { options: [], cursor: null } });
  await page.goto("/?app=sample_agent");
  await picker(page, "Organization").click();
  await expect(page.getByText(/cannot read these options/)).toBeVisible();
  await button(page, "Retry").click();
  await expect(page.getByText(/could not be reached/)).toBeVisible();
  await button(page, "Retry").click();
  await expect(page.getByText("No options available.")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(picker(page, "Organization")).toBeFocused();
  // Changing the organization clears the dependent repository.
  await button(page, "Clear organization").click();
  await expect(picker(page, "Repository")).toContainText("Choose organization first");
});

test("unknown versions and unsupported entries fail closed", async ({ page, api }) => {
  const future = structuredClone(beacon);
  future.id = "future_app";
  future.display_name = "Future App";
  (future.sections[0]!.fields[0] as { kind: string }).kind = "colorPicker";
  api.apps.plugins.push(state(future));
  await page.goto("/?app=future_app");
  await expect(
    page.getByText(/Future App needs a newer Hoot dashboard \(field kind colorPicker\)/),
  ).toBeVisible();
  await button(page, "Back to Apps").click();
  await expect(card(page, "Future App")).toContainText("Unavailable");
  await expect(card(page, "Future App").getByRole("button")).toHaveCount(0);

  api.apps = { version: 2, connection: "shared", plugins: [] };
  await page.goto("/?app=sample_agent");
  await expect(page.getByText(/version this dashboard cannot read/)).toBeVisible();
});

test.describe("mobile", () => {
  test.use({ viewport: { width: 390, height: 844 }, isMobile: true, hasTouch: true });
  test("the generated setup screen fits a phone", async ({ page, api }) => {
    api.set(saved());
    await page.goto("/");
    await button(page, "Apps").click();
    await shot(page, "apps-mobile");
    await card(page, "Sample Agent").getByRole("button", { name: "Manage" }).click();
    await expect(picker(page, "Organization")).toContainText("acme");
    const overflow = await page.evaluate(
      () => document.documentElement.scrollWidth - document.documentElement.clientWidth,
    );
    expect(overflow).toBeLessThanOrEqual(0);
    await shot(page, "setup-mobile");
  });
});

test("a cloud agent plugin is configured with the generic renderer and never shows its key", async ({
  page,
  api,
}) => {
  api.apps.plugins.push(state(agent));
  await page.goto("/");
  await button(page, "Apps").click();
  await expect(card(page, "Agent fixture")).toContainText("Agents");
  await card(page, "Agent fixture").getByRole("button", { name: "Connect" }).click();
  await expect(page).toHaveURL(/\/\?app=agent_fixture$/);
  for (const step of agent.guide) await expect(page.getByText(step)).toBeVisible();

  // Default off: nothing is saved until the key, target and channel are set.
  await button(page, "Connect").click();
  await expect(page.getByText("API key is required.")).toBeVisible();
  await expect(page.getByText("Repository is required.")).toBeVisible();
  await expect(page.getByText("Channel is required.")).toBeVisible();

  const key = page.getByRole("textbox", { name: /^API key/ });
  await expect(key).toHaveAttribute("type", "password");
  await key.fill("sk-agent-unsaved");
  await page.getByLabel(/^Repository/).fill("acme/shop");
  await page.getByLabel(/Key expires on/).fill("2999-12-31");
  api.expect({
    path: "apps/setup/agent_fixture/options",
    body: { schema_revision: agent.revision, field: "channel" },
    response: { options: [{ value: "C123", label: "#engineering" }] },
  });
  await picker(page, "Channel").click();
  await page.getByRole("option", { name: "#engineering" }).click();

  const values = { repository: "acme/shop", expiresOn: "2999-12-31", channel: "C123" };
  const connected = state(agent, {
    revision: 1,
    schema_revision: agent.revision,
    auth: "agent_fixture_key",
    values,
    credentials: { agent_fixture_key: true },
  });
  api.expect({
    path: "apps/setup/agent_fixture/save",
    body: {
      revision: 0,
      schema_revision: agent.revision,
      auth: "agent_fixture_key",
      values,
      credentials: { action: "replace", fields: { api_key: "sk-agent-unsaved" } },
    },
    response: connected,
    after: () => api.set(connected),
  });
  await button(page, "Connect").click();
  await expect(page.getByText(/Agent fixture settings saved/)).toBeVisible();
  await expect(page.getByText("Stored ••••", { exact: true })).toBeVisible();
  await expect(page.getByText("sk-agent-unsaved")).toHaveCount(0);
  for (const input of await page.locator("input[type=password]").all())
    await expect(input).toHaveValue("");
  const storage = await page.evaluate(() => JSON.stringify([localStorage, sessionStorage]));
  expect(storage).not.toContain("sk-agent");

  // Removal is the generic disconnect, with the plugin's own confirmation.
  page.once("dialog", (dialog) => {
    expect(dialog.message()).toContain("Hoot deletes the key");
    return dialog.accept();
  });
  api.expect({
    path: "apps/setup/agent_fixture/disconnect",
    body: { revision: 1 },
    response: state(agent),
    after: () => api.set(state(agent)),
  });
  await button(page, "Disconnect").click();
  await expect(page.getByText(/Agent fixture disconnected/)).toBeVisible();
});
