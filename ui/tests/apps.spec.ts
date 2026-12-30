// Generated Apps screens against the PAS-3915 setup fixtures and the settings
// host API in packages/sdk/SETTINGS_API.md. The requests and responses below
// come from packages/sdk/fixtures/setup/api.json, which the Rust tests replay
// against the real host, so the renderer and host cannot drift apart. No
// plugin used here is registered anywhere in ui/src: every card and control
// comes from metadata.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { expect, test as base, type Page } from "@playwright/test";
import type { AppState, AppsResponse, PluginEntry, SetupManifest } from "../src/setup";

const fixtures = resolve(process.cwd(), "../packages/sdk/fixtures/setup");
const manifest: SetupManifest = JSON.parse(readFileSync(fixtures + "/manifest.json", "utf8"));
const entry = (id: string) => structuredClone(manifest.plugins.find((p) => p.id === id)!);
const sample = entry("sample_agent");
sample.icon = { path: "M12 1L23 12L12 23L1 12Z", color: "#8056E5" };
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
  pawsNotifications: "available" | "pending" | "connected";
  pawsNotificationProject?: string | null;
  repositoryChannels: Record<
    string,
    { name: string; repositories: string[] | null; revision: number }
  >;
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
      pawsNotifications: "available",
      repositoryChannels: {},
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
      if (path === "/" || /^\/assets\/[\w-]+\.(css|png|js|woff2)$/.test(path)) {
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
      if (path === "/api/workspace/usage" && route.request().method() === "GET")
        return route.fulfill({ json: { today: "2026-12-20", days: [] } });
      if (path === "/api/settings")
        return route.fulfill({
          json: {
            revision: 1,
            active: true,
            openrouter: null,
            channel: "C123",
            channels: Object.entries(api.repositoryChannels).map(([id, { name }]) => ({
              id,
              name,
            })),
          },
        });
      const repoPolicy = /^\/api\/channels\/([^/]+)\/github-cache$/.exec(path);
      if (repoPolicy && api.repositoryChannels[repoPolicy[1]]) {
        const { repositories, revision } = api.repositoryChannels[repoPolicy[1]];
        return route.fulfill({ json: { repositories, revision } });
      }
      if (path === "/api/apps/mcp-oauth-apps")
        return route.fulfill({ status: 404, json: { error: "Unavailable" } });
      if (path === "/api/apps/mcp-connections") return route.fulfill({ json: { connections: [] } });
      if (path === "/api/apps/installs")
        return route.fulfill({ json: { installed: [], pending: [], workers: [] } });
      if (path === "/api/apps/setup") return route.fulfill({ json: api.apps });
      if (/^\/api\/apps\/setup\/[^/]+\/mcp-tools\/approval$/.test(path))
        return route.fulfill({ json: { approval: null } });
      if (/^\/api\/apps\/setup\/[^/]+\/mcp-skills\/approved$/.test(path))
        return route.fulfill({ json: { approved: [] } });
      if (/^\/api\/apps\/(?:paws|queue)\/notifications$/.test(path))
        return route.fulfill({
          json: { state: api.pawsNotifications, projectId: api.pawsNotificationProject },
        });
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
  page
    .locator(".connections-list > section")
    .filter({ has: page.getByRole("heading", { name, exact: true }) });
const picker = (page: Page, label: string) =>
  page.getByRole("button", { name: new RegExp("^" + label + ":") });
const shot = (page: Page, name: string) =>
  page.screenshot({ path: "test-results/screenshots/" + name + ".png", fullPage: true });

test("Paws connects notifications using only a one-time code and reloads status", async ({
  page,
  api,
}) => {
  const archive = JSON.parse(
    readFileSync(resolve(process.cwd(), "../extensions/paws/paws.hoot"), "utf8"),
  ) as { "manifest.json": { setup: SetupManifest } };
  const paws = archive["manifest.json"].setup.plugins[0]!;
  api.apps.plugins.push(state(paws));
  await page.setViewportSize({ width: 1440, height: 1000 });
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await card(page, "Paws")
    .getByRole("button", { name: /set up|connect/i })
    .click();
  const drawer = page.getByRole("dialog", { name: "Manage Paws" });
  const notifications = drawer.getByRole("region", { name: "Paws notifications" });
  await expect(drawer.getByText("Issue actions", { exact: true })).toHaveCount(0);
  await expect(drawer.getByRole("heading", { name: "Channel access" })).toHaveCount(0);
  await expect(drawer.getByLabel("Paws integration token")).toHaveCount(0);
  await expect(drawer.getByRole("button", { name: "Test connection" })).toHaveCount(0);
  const code = notifications.getByLabel("One-time setup code");
  await expect(code).toHaveAttribute("type", "password");
  await expect(code).toHaveValue("");
  await shot(page, "paws-notifications-setup");
  const token = "paws-whs1.01ARZ3NDEKTSV4RRFFQ69G5FAV." + "a".repeat(43);
  const path = "apps/paws/notifications";
  await code.fill(" " + token + " ");
  api.expect({
    path,
    body: { setupToken: token },
    status: 409,
    response: { error: "Paws is still verifying the callback." },
    after: () => {
      api.pawsNotifications = "pending";
    },
  });
  await notifications.getByRole("button", { name: "Connect notifications" }).click();
  await expect(notifications.getByText("Paws is still verifying the callback.")).toBeVisible();
  await notifications.getByRole("button", { name: "Check connection" }).click();
  await expect(notifications.getByText("Setup pending")).toBeVisible();
  await expect(code).toHaveValue(" " + token + " ");
  api.expect({
    path,
    body: { setupToken: token },
    response: {
      workspaceId: "workspace",
      projectId: null,
      subscriptionId: "subscription",
      revision: 2,
    },
    after: () => {
      api.pawsNotifications = "connected";
      api.pawsNotificationProject = null;
    },
  });
  await notifications.getByRole("button", { name: "Retry connection" }).click();
  await expect(notifications.getByText("Connected", { exact: true })).toBeVisible();
  await expect(code).toHaveCount(0);
  await page.reload();
  await expect(notifications.getByText("Connected", { exact: true })).toBeVisible();
  await expect(code).toHaveCount(0);
  await expect(notifications.getByText(/all projects.*linked work/)).toBeVisible();
  await shot(page, "paws-notifications-workspace-connected");
});

test("a second reviewed declaration reuses notification setup without Paws naming", async ({
  page,
  api,
}) => {
  api.apps.plugins.push(
    state({
      ...entry("sample_agent"),
      id: "queue",
      display_name: "Queue",
      auth: [],
      actions: [],
      sections: [],
      sources: [],
      notification_setup: {
        protocol: "paws_project_webhook_v1",
        origin_operation: "verify_origin",
        title: "Queue updates",
        description: "Receive Queue delivery events.",
        instructions: "Copy a setup code from the Queue admin page.",
        action_credentials_label: "Queue actions",
      },
    }),
  );
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await card(page, "Queue")
    .getByRole("button", { name: /set up|connect/i })
    .click();
  const panel = page.getByRole("region", { name: "Queue updates" });
  await expect(panel.getByText("Receive Queue delivery events.")).toBeVisible();
  await expect(panel.getByText("Copy a setup code from the Queue admin page.")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Queue actions" })).toHaveCount(0);
  await expect(panel.getByLabel("One-time setup code")).toHaveValue("");
  await expect(panel.getByText(/Paws/)).toHaveCount(0);
  const code = "temporary-code-from-compatible-queue";
  await panel.getByLabel("One-time setup code").fill(code);
  api.expect({
    path: "apps/queue/notifications",
    body: { setupToken: code },
    response: { revision: 2 },
  });
  await panel.getByRole("button", { name: "Connect notifications" }).click();
  await expect(panel.getByText("Connected", { exact: true })).toBeVisible();
});

test("installed pixel icons render without a network request", async ({ page, api }) => {
  const app = api.apps.plugins.find((p) => p.setup.id === "beacon_ops")!;
  app.setup = {
    ...app.setup,
    icon: Buffer.from(new Uint8Array(64 * 64 * 4).fill(255)).toString("base64"),
  };
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  const canvas = card(page, "Beacon Ops").locator("canvas");
  await expect
    .poll(() =>
      canvas.evaluate(
        (node: HTMLCanvasElement) => node.getContext("2d")!.getImageData(0, 0, 1, 1).data[3],
      ),
    )
    .toBe(255);
});

test("a fixture-only plugin sets up dynamic options and saves without a frontend registration", async ({
  page,
  api,
}) => {
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  // Cards for every active manifest entry, including an id the dashboard never saw.
  for (const name of ["Sample Agent", "Beacon Ops"]) await expect(card(page, name)).toHaveCount(1);
  await expect(card(page, "Beacon Ops")).toContainText("Observability");
  await expect(card(page, "Beacon Ops").locator(".monogram")).toHaveText("B");
  await expect(card(page, "Sample Agent").locator('path[fill="#8056E5"]')).toHaveAttribute(
    "d",
    "M12 1L23 12L12 23L1 12Z",
  );
  await card(page, "Sample Agent").getByRole("button", { name: "Connect" }).click();
  await expect(page).toHaveURL(/connection=plugin(%3A|:)sample_agent/);
  await expect(
    page.locator(".connections-drawer-title").locator('path[fill="#8056E5"]'),
  ).toBeVisible();
  for (const step of sample.guide) await expect(page.getByText(step)).toBeVisible();
  await expect(picker(page, "Organization")).toBeDisabled();
  await expect(picker(page, "Organization")).toContainText("Test the connection to load options");
  await expect(picker(page, "Repository")).toContainText("Choose organization first");

  // Validation runs before anything is sent and focuses the first problem.
  await page
    .getByRole("dialog", { name: "Manage Sample Agent" })
    .getByRole("button", { name: "Connect", exact: true })
    .click();
  await expect(page.getByText("API key is required.")).toBeVisible();
  await expect(page.getByText("Organization is required.")).toBeVisible();
  await expect(page.getByText("Channel is required.")).toBeVisible();
  await expect(page.getByRole("textbox", { name: /^API key/ })).toBeFocused();

  const tested = exchange(1);
  const login = "https://auth.example.example/continue?code=example";
  api.expect({
    path: tested.path,
    body: tested.request!,
    response: { ok: false, authorization_urls: [login] },
  });
  await page.getByRole("textbox", { name: /^API key/ }).fill("sk-example");
  await button(page, "Test connection").click();
  const link = page.getByRole("link", { name: login });
  await expect(link).toHaveAttribute("href", login);
  await expect(link).toHaveAttribute("rel", "noopener noreferrer");
  api.expect({ path: tested.path, body: tested.request!, response: tested.response });
  await page.getByRole("textbox", { name: /^API key/ }).fill("sk-example");
  await button(page, "Test connection").click();
  await expect(page.getByText(/^Connection works\. Save within 5 minutes/)).toBeVisible();
  await expect(link).toHaveCount(0);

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

  await page
    .getByRole("dialog", { name: "Manage Sample Agent" })
    .getByRole("button", { name: "Connect", exact: true })
    .click();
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
  await page
    .getByRole("dialog", { name: "Manage Sample Agent" })
    .getByRole("button", { name: "Connect", exact: true })
    .click();
  await expect(page.getByText(/Sample Agent settings saved/)).toBeVisible();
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
  await page.getByRole("link", { name: "Connections" }).click();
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

test("inactive apps show as unavailable without a fallback", async ({ page, api }) => {
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await expect(card(page, "GitHub")).toHaveCount(1);
  await expect(card(page, "GitHub")).toContainText("cannot connect it yet");
  // An inactive entry with no built-in card is listed without an action.
  api.set(state(beacon, {}, false));
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await expect(card(page, "Beacon Ops")).toContainText("cannot connect it yet");
  await expect(card(page, "Beacon Ops").getByRole("button")).toHaveCount(0);
  await page.goto("/?app=beacon_ops");
  await expect(page.getByText(/not available on this Hoot server yet/)).toBeVisible();
});

test("OAuth and GitHub App choices drive fields, file checks and the connect redirect", async ({
  page,
  api,
}) => {
  api.set({ ...state(github), connected: false });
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
    path: "apps/setup/github/connect",
    body: {
      revision: 0,
      schema_revision: github.revision,
      auth: "github_app",
      values: { defaultRepository: "acme/api" },
      fields: {
        app_id: "12345",
        slug: "hoot-reader",
        owner: "acme",
        private_key: Buffer.from(pem).toString("base64"),
      },
    },
    response: { location: "/auth/apps/github/start" },
    after: () => api.set(connected),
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
    await page.getByRole("button", { name: "Menu" }).click();
    await page.getByRole("link", { name: "Connections" }).click();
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

for (const kind of ["npm", "local"]) {
  test(
    "review and install a new " + kind + " plugin without rebuilding Apps",
    async ({ page, api }) => {
      const bytes = readFileSync(resolve(process.cwd(), "../src/registry/queue.hoot"));
      const m = JSON.parse(bytes.toString())["manifest.json"];
      const candidate = {
        version: m.version,
        access: m.access.plugins[0],
        tools: m.tools.providers[0].tools,
        skills: m.skills.skills,
        auth: m.setup.plugins[0].auth,
      };
      const id = "attempt";
      const source = kind === "npm" ? "npm:@fixture/queue" : "Local archive";
      const response = {
        id,
        source,
        plugin: "queue",
        digest: "abc",
        action: "install",
        candidate,
        prior: null,
      };
      await page.goto("/");
      await page.getByRole("link", { name: "Connections" }).click();
      await button(page, "Add connection").click();
      await button(page, "Manage plugins").click();
      if (kind === "npm") {
        await page.getByLabel("Scoped npm package").fill("@fixture/queue");
      } else {
        await page.getByLabel("Package source").selectOption("local");
        await page.getByLabel("Local .hoot file").setInputFiles({
          name: "queue.hoot",
          mimeType: "application/octet-stream",
          buffer: bytes,
        });
      }
      const body =
        kind === "npm"
          ? { kind, name: "@fixture/queue", version: "" }
          : { kind, bytes: bytes.toString("base64") };
      api.expect({ path: "apps/stage", body, response: { id } });
      api.expect({ path: "apps/review", body: { id }, response });
      await button(page, "Review package").click();
      await expect(page.getByText(/Publisher identity unverified/)).toBeVisible();
      const capabilities = page.getByRole("region", { name: "What the plugin can do" });
      await expect(capabilities.getByText("overview", { exact: true })).toBeVisible();
      await expect(capabilities.getByText("Default", { exact: true })).toBeVisible();
      await expect(capabilities.getByText("triage", { exact: true })).toBeVisible();
      await expect(capabilities.getByText("Optional", { exact: true }).first()).toBeVisible();
      await expect(button(page, "Approve install")).toBeDisabled();
      await page.getByLabel(/I approve these capabilities/).check();
      api.expect({
        path: "apps/installs",
        body: { action: "approve", id, digest: "abc", approve_capabilities: true },
        response: { revision: 1 },
        after: () => api.apps.plugins.push(state(m.setup.plugins[0])),
      });
      await button(page, "Approve install").click();
      await expect(card(page, m.setup.plugins[0].display_name)).toBeVisible();
    },
  );
}

test("focused install review shows one destination and requires keyboard approval", async ({
  page,
  api,
  context,
}) => {
  // When available, exercise the actual Exa 1.1.0 ZIP-free release bundle; CI
  // runs identical generic UI coverage with an existing tracked archive.
  const archive = process.env.INSTALL_REVIEW_ARCHIVE;
  const bytes = readFileSync(archive ?? resolve(process.cwd(), "../src/registry/queue.hoot"));
  const data = JSON.parse(bytes.toString());
  const m = data["manifest.json"];
  const plugin = m.setup.plugins[0];
  const name = plugin.display_name;
  const digest = createHash("sha256").update(bytes).digest("hex");
  const id = "focused-review";
  const access = m.access.plugins[0];
  const candidate = {
    name,
    icon: plugin.icon ?? data["icon.rgba"],
    version: m.version,
    access,
    tools: m.tools.providers[0].tools,
    skills: m.skills.skills,
    bodies: m.skills.bodies,
    auth: plugin.auth,
    sections: plugin.sections,
  };
  await page.setViewportSize({ width: 1440, height: 1080 });
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await button(page, "Add connection").click();
  await button(page, "Manage plugins").click();
  await page.getByLabel("Package source").selectOption("local");
  await page.getByLabel("Local .hoot file").setInputFiles({
    name: plugin.id + ".hoot",
    mimeType: "application/octet-stream",
    buffer: bytes,
  });
  api.expect({
    path: "apps/stage",
    body: { kind: "local", bytes: bytes.toString("base64") },
    response: { id },
  });
  api.expect({
    path: "apps/review",
    body: { id },
    response: {
      id,
      source: "Local archive",
      plugin: plugin.id,
      digest,
      action: "install",
      candidate,
      prior: null,
    },
  });
  await button(page, "Review package").click();
  const heading = page.getByRole("heading", { level: 1, name: name + " " + m.version });
  await expect(heading).toBeFocused();
  await expect(page.getByRole("heading", { name: "Installed plugins" })).toHaveCount(0);
  await expect(button(page, "Pause Hoot")).not.toBeVisible();
  const destinations = page.getByRole("region", { name: "Destinations and credentials" });
  for (const origin of new Set(access.origins)) {
    await expect(destinations.getByText(String(origin), { exact: true })).toHaveCount(1);
  }
  if (archive) {
    await expect(destinations.getByText("Exa API key", { exact: true })).toBeVisible();
    await expect(destinations.getByText("https://mcp.exa.ai", { exact: true })).toBeVisible();
    await expect(destinations.getByText("Connection and Search · Reads data")).toBeVisible();
    await expect(destinations.getByText("POST /mcp · MCP web_search_exa")).toHaveCount(1);
    await expect(page.getByText("Read only", { exact: true })).toBeVisible();
  }
  await expect(page.getByText("No channel access on install", { exact: true })).toBeVisible();
  await expect(button(page, "Approve install")).toBeDisabled();
  if (process.env.INSTALL_REVIEW_SCREENSHOT) {
    await page.screenshot({
      path: process.env.INSTALL_REVIEW_SCREENSHOT,
      fullPage: true,
      animations: "disabled",
    });
  }
  await page.keyboard.press("Tab");
  await expect(page.locator(":focus")).toBeVisible();
  await button(page, "Copy fingerprint").focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("status").getByText("Fingerprint copied.")).toBeVisible();
  expect(await page.evaluate(() => navigator.clipboard.readText())).toBe(digest);
  const consent = page.getByRole("checkbox", { name: /I approve these capabilities/ });
  await consent.focus();
  await page.keyboard.press("Space");
  await expect(consent).toBeChecked();
  await expect(button(page, "Approve install")).toBeEnabled();
  await page.keyboard.press("Tab");
  await expect(button(page, "Approve install")).toBeFocused();
  api.expect({
    path: "apps/installs",
    body: { action: "approve", id, digest, approve_capabilities: true },
    response: { revision: 1 },
  });
  await page.keyboard.press("Enter");
  await expect(button(page, "Approve install")).toHaveCount(0);
});

test("a rejected package and stale review leave Apps intact", async ({ page, api }) => {
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await button(page, "Add connection").click();
  await button(page, "Manage plugins").click();
  await page.getByLabel("Scoped npm package").fill("@fixture/queue");
  const body = { kind: "npm", name: "@fixture/queue", version: "" };
  for (const [status, error] of [
    [400, "Bundle integrity failed"],
    [403, "Admin access required"],
    [409, "Review expired"],
  ] as const) {
    api.expect({ path: "apps/stage", body, status, response: { error } });
    await button(page, "Review package").click();
    await expect(page.getByText(error)).toBeVisible();
  }
  await button(page, "← Back to apps").click();
  await expect(card(page, "Beacon Ops")).toBeVisible();
});

test("installed app shows worker lag, refused channel access and rollback changes", async ({
  page,
  api,
}) => {
  const bytes = readFileSync(resolve(process.cwd(), "../src/registry/queue.hoot"));
  const m = JSON.parse(bytes.toString())["manifest.json"];
  const candidate = {
    version: m.version,
    access: m.access.plugins[0],
    tools: m.tools.providers[0].tools,
    skills: m.skills.skills,
    auth: m.setup.plugins[0].auth,
  };
  const prior = structuredClone(candidate);
  prior.access.origins.push("https://extra.example");
  const installed = {
    plugin: "queue",
    source: "Local archive",
    version: "2.0.0",
    revision: 2,
    state: "enabled",
    channels: [],
    writes: true,
    oauth: true,
    write_channels: [],
    previous: "first",
    connection: 1,
  };
  await page.route("**/api/apps/installs", (route) =>
    route.request().method() === "GET"
      ? route.fulfill({
          json: { pending: [], installed: [installed], workers: [{ queue: 1 }, null] },
        })
      : route.fallback(),
  );
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await expect(page.getByText("Installed plugins")).toHaveCount(0);
  await button(page, "Add connection").click();
  await button(page, "Manage plugins").click();
  await expect(page.getByRole("heading", { name: "Installed plugins" })).toBeVisible();
  await page.setViewportSize({ width: 375, height: 800 });
  await expect(page.getByText("Changes aren’t active everywhere yet")).toBeVisible();
  await expect(page.getByText(/1 pending activation/)).not.toBeVisible();
  await page.getByText("Technical details", { exact: true }).click();
  await expect(page.getByText(/1 pending activation/)).toContainText("1 incompatible");
  await button(page, "Close details").click();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth)).toBe(true);
  await page.getByLabel("Slack channel", { exact: true }).fill("C2");
  api.expect({
    path: "settings/activate",
    body: {
      revision: 1,
      channel: "C2",
      plugin: { id: "queue", revision: 2, connection: 1, access: "read" },
    },
    status: 403,
    response: { error: "Channel denied" },
  });
  page.once("dialog", (dialog) => dialog.accept());
  await expect(page.getByLabel("Channel access", { exact: true })).toHaveValue("read");
  await button(page, "Save channel access").click();
  await expect(page.getByText("Channel denied")).toBeVisible();
  await expect(page.getByText("No channel access")).toBeVisible();
  await expect(button(page, "Authorize writes with OAuth")).toBeVisible();
  for (const access of ["write", "disabled"]) {
    await page.getByLabel("Channel access", { exact: true }).selectOption(access);
    api.expect({
      path: "settings/activate",
      body: {
        revision: 1,
        channel: "C2",
        plugin: { id: "queue", revision: 2, connection: 1, access },
      },
      status: 403,
      response: { error: "Denied " + access },
    });
    page.once("dialog", (dialog) => dialog.accept());
    await button(page, "Save channel access").click();
    await expect(page.getByText("Denied " + access)).toBeVisible();
  }
  api.expect({
    path: "apps/stage",
    body: { kind: "rollback", plugin: "queue", digest: "first", revision: 2 },
    response: { id: "restore" },
  });
  api.expect({
    path: "apps/review",
    body: { id: "restore" },
    response: {
      id: "restore",
      action: "rollback",
      source: installed.source,
      plugin: "queue",
      digest: "first",
      candidate,
      prior,
      model: [
        {
          id: "provider:instructions",
          kind: "provider",
          group: "Provider notes",
          label: "Instructions added to every run that offers its tools",
          text: m.tools.providers[0].instructions,
          bytes: m.tools.providers[0].instructions.length,
          status: "changed",
          previous: "Older provider note.",
        },
        {
          id: "tool:queue_old:description",
          kind: "tool",
          group: "queue_old",
          label: "Description",
          text: null,
          bytes: 0,
          status: "removed",
          previous: "Text of a tool this version drops.",
        },
      ],
    },
  });
  await button(page, "Review rollback").click();
  await expect(page.getByText("Removed · Destination https://extra.example")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Text the model will see" })).toBeVisible();
  await expect(page.getByText("1 changed · 0 added · 1 removed")).toBeVisible();
  const instructions = page.locator('[data-model-text="provider:instructions"]');
  await expect(instructions.getByText("Changed", { exact: true })).toBeVisible();
  await expect(instructions.getByText("Older provider note.")).toBeVisible();
  await expect(instructions.getByText(m.tools.providers[0].instructions)).toBeVisible();
  const dropped = page.locator('[data-model-text="tool:queue_old:description"]');
  await expect(dropped.getByText("Removed", { exact: true })).toBeVisible();
  await expect(dropped.getByText("Text of a tool this version drops.")).toBeVisible();
  await expect(button(page, "Approve rollback")).toBeDisabled();
  await page.getByLabel(/I approve these capabilities/).check();
  api.expect({
    path: "apps/installs",
    body: { id: "restore", action: "approve", digest: "first", approve_capabilities: true },
    response: { revision: 3 },
    after: () => {
      installed.revision = 3;
    },
  });
  await button(page, "Approve rollback").click();
  await expect(page.getByText(/Committed revision 3/)).not.toBeVisible();
  await page.getByText("Technical details", { exact: true }).click();
  await expect(page.getByText(/Committed revision 3/)).toBeVisible();
});

test("discover a release source and review cached changes without activating them", async ({
  page,
  api,
}) => {
  const m = JSON.parse(readFileSync(resolve(process.cwd(), "../src/registry/queue.hoot"), "utf8"))[
    "manifest.json"
  ];
  const candidate = {
    version: m.version,
    access: m.access.plugins[0],
    tools: m.tools.providers[0].tools,
    skills: m.skills.skills,
    bodies: m.skills.bodies,
    sections: m.setup.plugins[0].sections,
    auth: m.setup.plugins[0].auth,
  };
  const prior = {
    ...candidate,
    sections: [{ id: "legacy" }],
    bodies: { "queue/overview": "Older guide" },
  };
  const source = "fixture:team/example";
  const item = {
    plugin: "queue",
    source,
    version: "0.9.0",
    revision: 1,
    channels: [],
    state: "enabled",
    update: { version: m.version, digest: "abc", notes: "Updated guide" },
  };
  await page.route("**/api/apps/installs", (route) =>
    route.fulfill({
      json: {
        pending: [],
        installed: [item],
        workers: [],
        sources: [{ id: "fixture", label: "Fixture releases", placeholder: "owner/repo" }],
        discovery: [{ ...item, name: "Example queue", tools: 2, runtime: ">=1 <2", digest: "xyz" }],
      },
    }),
  );
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await button(page, "Add connection").click();
  await button(page, "Manage plugins").click();
  await expect(page.getByRole("heading", { name: "Discover plugins" })).toBeVisible();
  const search = page.getByLabel("Search plugins");
  await search.fill("unknown");
  await expect(page.getByText("No matching plugins")).toBeVisible();
  await search.fill("team/example");
  await expect(page.getByText("2 tools", { exact: true })).toBeVisible();
  await expect(page.getByText(/Runtime/)).not.toBeVisible();
  await page.getByLabel("Package source").selectOption("fixture");
  await expect(page.getByPlaceholder("owner/repo")).toBeVisible();
  await expect(page.getByText("Updated guide")).toBeVisible();
  api.expect({
    path: "apps/stage",
    body: { kind: "update", plugin: "queue", revision: 1, digest: "abc" },
    response: { id: "next" },
  });
  api.expect({
    path: "apps/review",
    body: { id: "next" },
    response: {
      id: "next",
      plugin: "queue",
      action: "update",
      source,
      digest: "abc",
      candidate,
      prior,
      saved: true,
    },
  });
  await button(page, "Review update").click();
  await page.getByText("Setup fields and skill changes").click();
  await expect(page.getByText(/Older guide/)).toBeVisible();
  await button(page, "Close details").click();
  await expect(page.getByText(/Saved settings conflict/)).toBeVisible();
  await page.getByLabel(/I approve these capabilities/).check();
  await expect(button(page, "Approve update")).toBeDisabled();
});

test("registration details precede consent and metadata verification is explicit", async ({
  page,
  api,
}) => {
  const setup = entry("sample_agent");
  setup.sections = [];
  setup.sources = [];
  const registration = {
    source: "metadata" as const,
    issuer: "https://issuer.example",
    registration_endpoint: "https://issuer.example/register",
    token_endpoint_auth_method: "none" as const,
  };
  setup.auth = [
    {
      id: setup.id,
      label: "Public OAuth",
      kind: "oauth2",
      fields: [{ name: "client_id", label: "Client ID", kind: "text", max_bytes: 256 }],
      oauth: { registration, scopes: ["read", "offline_access"], write_scopes: ["write"] },
    },
  ];
  const callback = "https://hoot.local/auth/plugins/sample_agent/callback";
  api.set({ ...state(setup), connected: false, callback });
  await page.goto("/?app=sample_agent");
  for (const text of [
    "Issuer · " + registration.issuer,
    "Registration endpoint · " + registration.registration_endpoint,
    "Scopes · read, offline_access",
    "Additional write scopes · write",
    "Callback URL · " + callback,
  ])
    await expect(page.getByText(text, { exact: true })).toBeVisible();
  await expect(page.getByLabel("Client ID")).toHaveCount(0);
  api.expect({
    path: "apps/setup/sample_agent/verify-issuer",
    body: { schema_revision: REV },
    response: { registration_endpoint: registration.registration_endpoint },
  });
  await button(page, "Verify issuer metadata").click();
  await expect(
    page.getByText("Issuer metadata matches the reviewed registration endpoint."),
  ).toBeVisible();
  const path = "apps/setup/sample_agent/connect";
  const body = { revision: 0, schema_revision: REV, auth: setup.id, values: {}, callback };
  api.expect({
    path,
    body: { ...body, reviewed_client: false },
    status: 400,
    response: { error: "Automatic registration unavailable." },
  });
  await button(page, "Connect").click();
  await expect(page.getByText("Automatic registration unavailable.")).toBeVisible();
  await button(page, "Use manual setup").click();
  await page.getByLabel("Client ID").fill("existing");
  api.expect({
    path,
    body: { ...body, reviewed_client: true, fields: { client_id: "existing" } },
    status: 400,
    response: { error: "Manual login failed." },
  });
  page.once("dialog", (dialog) => void dialog.accept());
  await button(page, "Connect").click();
  await expect(page.getByText("Manual login failed.")).toBeVisible();
});

test("bundled and installed records merge into one connection", async ({ page, api }) => {
  expect(api.apps.plugins.filter((item) => item.setup.id === "sample_agent")).toHaveLength(1);
  await page.route("**/api/apps/installs", (route) =>
    route.fulfill({
      json: {
        installed: [
          {
            plugin: "sample_agent",
            version: "1.2.3",
            state: "enabled",
            source: "npm",
            connection: 3,
            channels: [],
            write_channels: [],
            writes: true,
            oauth: false,
          },
        ],
        pending: [],
        workers: [],
      },
    }),
  );
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await expect(card(page, "Sample Agent")).toHaveCount(1);
  await expect(card(page, "Sample Agent")).not.toContainText("v1.2.3");
  await card(page, "Sample Agent").getByRole("button", { name: "Manage" }).click();
  await expect(page.getByText("Version 1.2.3", { exact: true })).not.toBeVisible();
  await page.getByText("Technical details", { exact: true }).click();
  await expect(page.getByText("Version 1.2.3", { exact: true })).toBeVisible();
});

test("connection search matches display name and service", async ({ page, api }) => {
  expect(api.apps.plugins.length).toBeGreaterThan(1);
  api.set(state(sample));
  const last = "2026-12-20T09:00:00Z";
  await page.route("**/api/workspace/usage", (route) =>
    route.fulfill({
      json: {
        today: "2026-12-20",
        days: [],
        activity: { users: 1, hourly: [1], last: {}, as_of: "2026-12-20T09:10:00Z" },
        insights: {
          since: last,
          periods: {
            7: { total: null, channels: {}, apps: { sample_agent: { calls: 5, errors: 1, last } } },
          },
        },
      },
    }),
  );
  await page.goto("/?connections");
  await expect(card(page, "Sample Agent").locator(".app-activity")).toContainText(
    "5 calls · 20% errors · Last used 10 min ago",
  );
  const search = page.getByLabel("Search connections");
  await search.fill("Sample Agent");
  await expect(card(page, "Sample Agent")).toBeVisible();
  await expect(card(page, "GitHub")).toHaveCount(0);
  await search.fill("sample_agent");
  await expect(card(page, "Sample Agent")).toBeVisible();
  await search.fill("");
  await expect(card(page, "Sample Agent")).toContainText("0 channels");
  await search.fill("nothing-matches");
  await expect(page.getByText("No connections match.")).toBeVisible();
});

test("reconnect is distinct from disabled", async ({ page, api }) => {
  api.set({ ...state(sample), needs_review: true });
  await page.route("**/api/apps/installs", (route) =>
    route.fulfill({
      json: {
        installed: [
          {
            plugin: "beacon_ops",
            version: "0.1.0",
            state: "disabled",
            source: "npm",
            connection: 9,
            channels: [],
            write_channels: [],
            writes: false,
            oauth: false,
          },
        ],
        pending: [],
        workers: [],
      },
    }),
  );
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await expect(card(page, "Sample Agent")).toContainText("Reconnect");
  await expect(card(page, "Beacon Ops")).toContainText("Disabled");
});

test("manage keeps a stable connection destination across refresh", async ({ page, api }) => {
  expect(api.apps.plugins.some((item) => item.setup.id === "sample_agent")).toBe(true);
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await card(page, "Sample Agent").getByRole("button", { name: "Connect" }).click();
  await expect(page).toHaveURL(/connection=plugin(%3A|:)sample_agent/);
  await page.reload();
  await expect(page.getByRole("dialog", { name: "Manage Sample Agent" })).toBeVisible();
});

test("the connection drawer closes on Escape and restores focus", async ({ page, api }) => {
  expect(api.apps.plugins.length).toBeGreaterThan(0);
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  const manage = card(page, "Sample Agent").getByRole("button", { name: "Connect" });
  await manage.click();
  const drawer = page.getByRole("dialog", { name: "Manage Sample Agent" });
  await expect(drawer).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(drawer).toHaveCount(0);
  await expect(manage).toBeFocused();
});

test("the drawer selection survives refresh", async ({ page, api }) => {
  expect(api.apps.plugins.length).toBeGreaterThan(0);
  await page.goto("/?connections&connection=plugin%3Asample_agent");
  await expect(page.getByRole("dialog", { name: "Manage Sample Agent" })).toBeVisible();
});

test("uninstall cancellation retains the plugin", async ({ page, api }) => {
  const installed = {
    plugin: "queue",
    source: "Local archive",
    version: "2.0.0",
    revision: 2,
    state: "enabled",
    channels: [],
    writes: true,
    oauth: true,
    write_channels: [],
    previous: "first",
    connection: 1,
  };
  await page.route("**/api/apps/installs", (route) =>
    route.request().method() === "GET"
      ? route.fulfill({ json: { pending: [], installed: [installed], workers: [] } })
      : route.fallback(),
  );
  expect(api.apps.plugins.length).toBeGreaterThan(0);
  await page.goto("/");
  await page.getByRole("link", { name: "Connections" }).click();
  await button(page, "Add connection").click();
  await button(page, "Manage plugins").click();
  page.once("dialog", (dialog) => dialog.dismiss());
  await button(page, "Uninstall").click();
  await expect(button(page, "Uninstall")).toBeVisible();
});

test("customer app views prioritize branding, usage and named channel access", async ({
  page,
  api,
}) => {
  await page.setViewportSize({ width: 1440, height: 980 });
  api.set({
    ...state(sample, {
      revision: 4,
      auth: sample.auth[0].id,
      credentials: { [sample.auth[0].id]: true },
    }),
    connected: true,
    account: "Northstar Engineering",
  });
  const channels = [{ id: "C2", name: "engineering", active: true }];
  const sampleGrant = {
    plugin: sample.id,
    name: sample.display_name,
    icon: sample.icon,
    revision: 4,
    connection: 8,
    writes: false,
    oauth: false,
    channels: ["C2"],
    write_channels: [],
  };
  let accessRequests = 0;
  await page.route("**/api/settings", (route) =>
    route.fulfill({
      json: {
        revision: 1,
        active: true,
        openrouter: null,
        channel: "C2",
        channels,
        plugins: [sampleGrant],
      },
    }),
  );
  await page.route("**/api/channels/C2/access", (route) => {
    accessRequests++;
    return route.fulfill({
      json: { admin: true, entries: [{ plugin: sample.id, name: sample.display_name }] },
    });
  });
  await page.route("**/api/apps/installs", (route) =>
    route.request().method() !== "GET"
      ? route.fallback()
      : route.fulfill({
          json: {
            pending: [],
            discovery: [
              {
                plugin: "beacon_ops",
                name: "Beacon Ops",
                icon: sample.icon,
                version: "2.0.0",
                state: "enabled",
                source: "npm",
                runtime: "test-runtime",
                tools: 2,
                digest: "example-fingerprint",
              },
            ],
            installed: [
              {
                plugin: "beacon_ops",
                version: "2.0.0",
                revision: 4,
                state: "enabled",
                source: "npm",
                digest: "example-fingerprint",
                connection: 7,
                channels: ["C2"],
                write_channels: [],
                writes: false,
                oauth: false,
              },
            ],
            workers: [{ beacon_ops: 4 }],
          },
        }),
  );
  await page.goto("/?connections");
  const row = card(page, "Sample Agent");
  await expect(row).toContainText(sample.summary);
  await expect(row).toContainText("Northstar Engineering");
  await expect(row).toContainText("Connected");
  await expect(card(page, "Slack")).not.toContainText("T123");
  await expect(page.locator("details")).toHaveCount(0);
  await shot(page, "customer-connections-desktop");
  await row.getByRole("button", { name: "Manage", exact: true }).click();
  const drawer = page.getByRole("dialog", { name: "Manage Sample Agent" });
  await expect(drawer.getByText("Northstar Engineering", { exact: true })).toBeVisible();
  await expect(drawer.getByText("App ID · sample_agent")).not.toBeVisible();
  await expect(page.locator("details")).toHaveCount(0);
  const editAccess = drawer.getByRole("button", { name: "Edit access", exact: true });
  await expect(drawer.getByText("Read only", { exact: true })).toBeVisible();
  await expect(editAccess).not.toHaveAttribute("aria-expanded");
  expect(accessRequests).toBe(0);
  await shot(page, "customer-app-detail-desktop");
  await editAccess.click();
  const access = page.getByRole("dialog", { name: "Edit access for #engineering" });
  await expect(access.getByRole("combobox", { name: "Sample Agent channel access" })).toHaveValue(
    "read",
  );
  expect(accessRequests).toBe(1);
  await shot(page, "customer-app-channel-access-desktop");
  await access.getByRole("button", { name: "Close access editor" }).click();
  await expect(access).toHaveCount(0);
  await expect(editAccess).toBeFocused();
  await drawer.getByText("Technical details").click();
  const details = page.getByRole("dialog", { name: "Technical details" });
  await expect(details.getByText("App ID · sample_agent")).toBeVisible();
  await shot(page, "customer-app-technical-desktop");
  await page.keyboard.press("Escape");
  await expect(details).toHaveCount(0);
  await expect(drawer).toBeVisible();
  await expect(drawer.getByRole("button", { name: "Technical details" })).toBeFocused();

  await drawer.getByRole("button", { name: "Manage installation", exact: true }).click();
  const app = page.getByRole("article", { name: "Beacon Ops" });
  await expect(app.getByText("Account connected")).toBeVisible();
  await expect(
    page.getByRole("form", { name: "Install or update an app" }).getByLabel("Package source"),
  ).toBeVisible();
  await expect(app.getByText("Approved channels · #engineering (read only)")).toBeVisible();
  await expect(app.getByText("Committed revision 4")).not.toBeVisible();
  await expect(app.getByText(/example-fingerprint/)).not.toBeVisible();
  await expect(page.locator("details")).toHaveCount(0);
  await shot(page, "customer-installed-apps-desktop");
  await app.getByText("Technical details").click();
  await expect(details.getByText("Committed revision 4")).toBeVisible();
  await button(page, "Close details").click();

  await app.getByLabel("Slack channel", { exact: true }).fill("#engineering");
  api.expect({
    path: "settings/activate",
    body: {
      revision: 1,
      channel: "C2",
      plugin: { id: "beacon_ops", revision: 4, connection: 7, access: "read" },
    },
    response: {},
  });
  page.once("dialog", (dialog) => dialog.accept());
  await app.getByRole("button", { name: "Save channel access" }).click();
});

for (const [plugin, label] of [
  ["paws", "Paws server URL"],
  ["queue", "Queue service URL"],
]) {
  test(`configure and review the exact ${plugin} destination before installing a reusable archive`, async ({
    page,
    api,
  }) => {
    const bytes = Buffer.from(`portable ${plugin} archive fixture`);
    const origin = `https://${plugin}.example.test`;
    const template = {
      id: "raw",
      source: "Local archive",
      plugin,
      digest: createHash("sha256").update(bytes).digest("hex"),
      action: "install",
      destinationField: { label },
      candidate: {
        version: "1.3.0",
        access: {
          origins: ["https://plugin-destination.invalid"],
          operations: {},
          credential: { kind: "api_key", fields: [] },
        },
        tools: [],
        skills: [],
        auth: [],
      },
      prior: null,
    };
    const writeTool = {
      name: `${plugin}_create_issue`,
      description: "File a new issue in the approved project.",
      access: "write",
      capabilities: ["issues"],
      operation: "create_issue",
    };
    const bound = {
      ...template,
      id: "bound",
      digest: createHash("sha256").update(bytes).update(origin).digest("hex"),
      destinationField: null,
      evidence: { templateDigest: template.digest },
      candidate: {
        ...template.candidate,
        access: {
          ...template.candidate.access,
          origins: [origin],
          credential: { kind: "api_key", fields: [{ name: "secret", label: "Service key" }] },
          operations: {
            create_issue: { access: "write", method: "POST", route: "/issue", origin },
          },
        },
        tools: [writeTool],
      },
    };
    await page.goto("/");
    await page.getByRole("link", { name: "Connections" }).click();
    await button(page, "Add connection").click();
    await button(page, "Manage plugins").click();
    await page.getByLabel("Package source").selectOption("local");
    await page.getByLabel("Local .hoot file").setInputFiles({
      name: `${plugin}.hoot`,
      mimeType: "application/octet-stream",
      buffer: bytes,
    });
    api.expect({
      path: "apps/stage",
      body: { kind: "local", bytes: bytes.toString("base64") },
      response: { id: template.id },
    });
    api.expect({ path: "apps/review", body: { id: template.id }, response: template });
    await button(page, "Review package").click();
    await expect(button(page, "Approve install")).toHaveCount(0);
    await page.getByLabel(label).fill(origin);
    if (plugin === "paws" && process.env.PAWS_SETUP_SCREENSHOT)
      await page.screenshot({ path: process.env.PAWS_SETUP_SCREENSHOT, animations: "disabled" });
    api.expect({
      path: "apps/review",
      body: { id: template.id, destination: { origin, digest: template.digest } },
      response: bound,
    });
    await button(page, "Review destination").click();
    const destinations = page.getByRole("region", { name: "Destinations and credentials" });
    await expect(destinations.getByText(origin, { exact: true })).toHaveCount(1);
    await expect(destinations.getByText("Service key", { exact: true })).toBeVisible();
    await expect(destinations.getByText("Create Issue · Can make changes")).toBeVisible();
    await expect(
      page
        .getByRole("region", { name: "What the plugin can do" })
        .getByText("Can make changes")
        .first(),
    ).toBeVisible();
    await expect(page.getByText("Original archive SHA-256", { exact: true })).toBeVisible();
    if (plugin === "paws" && process.env.INSTALL_REVIEW_WRITE_SCREENSHOT) {
      await page.setViewportSize({ width: 1440, height: 1080 });
      await page.screenshot({
        path: process.env.INSTALL_REVIEW_WRITE_SCREENSHOT,
        fullPage: true,
        animations: "disabled",
      });
    }

    await expect(button(page, "Approve install")).toBeDisabled();
    await page.getByLabel(/I approve these capabilities/).check();
    api.expect({
      path: "apps/installs",
      body: { id: bound.id, digest: bound.digest, action: "approve", approve_capabilities: true },
      response: { revision: 1 },
    });
    await button(page, "Approve install").click();
    await expect(button(page, "Approve install")).toHaveCount(0);
  });
}

test("admin approves exact MCP skill text with an existing read prerequisite, then revokes", async ({
  page,
  api,
}) => {
  const app = saved();
  api.set({ ...app, mcp_skill_preview: true });
  await page.goto("/?app=sample_agent");
  const skills = page.getByRole("region", { name: "MCP skills" });
  await expect(skills.getByRole("heading", { name: "MCP skills" })).toBeVisible();
  const uri = "skill://example/incident-guide/SKILL.md";
  api.expect({
    path: "apps/setup/sample_agent/mcp-skills/list",
    body: { schema_revision: REV },
    response: {
      skills: [
        {
          uri,
          name: "incident-guide",
          description: "Read the incident response checklist.",
          reviewable: true,
        },
        {
          uri: "skill://example/tool-scripts/SKILL.md",
          name: "tool-scripts",
          description: "This manifest contains supporting files.",
          reviewable: false,
        },
      ],
    },
  });
  await skills.getByRole("button", { name: "Discover skills" }).click();
  await expect(skills.getByRole("button", { name: "Unsupported format" })).toBeDisabled();
  const text =
    '# Incident guide\n\nCheck the incident timeline before escalating.\n\n<img src="https://not-fetched.example.test/track.png">';
  const receipt = "11111111-1111-4111-8111-111111111111";
  const sha256 = "c".repeat(64);
  const tool = "sample_agent_lookup";
  api.expect({
    path: "apps/setup/sample_agent/mcp-skills/preview",
    body: { schema_revision: REV, uri },
    response: {
      preview: { uri, name: "incident-guide", sha256, instructions: text },
      receipt,
      read_tools: [{ name: tool }],
    },
  });
  await skills.getByRole("button", { name: "Preview skill" }).click();
  const preview = skills.getByRole("region", { name: "Verified skill preview" });
  await expect(preview.locator("pre")).toHaveText(text);
  await expect(preview.locator("img, script, a")).toHaveCount(0);
  await expect(preview.getByText("Not approved.", { exact: false })).toBeVisible();
  const approve = preview.getByRole("button", { name: "Approve this snapshot" });
  await expect(approve).toBeDisabled();
  await preview.getByLabel("Existing read tool required").selectOption(tool);
  await page.setViewportSize({ width: 1440, height: 1000 });
  await skills.screenshot({ path: "test-results/screenshots/mcp-skill-approve-desktop.png" });
  api.expect({
    path: "apps/setup/sample_agent/mcp-skills/approve",
    body: { receipt, sha256, read_tool: tool },
    response: { approved: [{ id: receipt, uri, name: "incident-guide", sha256, read_tool: tool }] },
  });
  await approve.click();
  await expect(preview).toHaveCount(0);
  const approved = skills.getByRole("region", { name: "Approved snapshots" });
  await expect(approved).toContainText("requires " + tool);
  api.expect({
    path: "apps/setup/sample_agent/mcp-skills/revoke",
    body: { id: receipt },
    response: { approved: [] },
  });
  await approved.getByRole("button", { name: "Revoke snapshot" }).click();
  await expect(approved).toHaveCount(0);
  await expect(skills.getByRole("status")).toHaveText("Snapshot revoked.");
});

test("admin previews the MCP tool catalog without granting access", async ({ page, api }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const app = saved();
  api.set(app);
  await page.goto("/?app=sample_agent");
  const catalog = page.getByRole("region", { name: "MCP tool catalog" });
  await expect(page.getByRole("heading", { name: app.setup.display_name })).toBeVisible();
  await expect(catalog).toHaveCount(0);
  api.set({ ...app, mcp_tool_preview: true });
  await page.reload();
  await expect(catalog.getByRole("heading", { name: "MCP tools" })).toBeVisible();
  const remoteImage = "https://not-fetched.example.test/tool.png";
  let remoteRequests = 0;
  await page.route(remoteImage, (route) => {
    remoteRequests++;
    return route.abort();
  });
  api.expect({
    path: "apps/setup/sample_agent/mcp-tools/preview",
    body: { schema_revision: REV },
    response: {
      tools: [
        {
          name: "list_incidents",
          description: "List recent incidents in an approved project.",
          input_schema: { type: "object", properties: { project: { type: "string" } } },
          untrusted_annotations: { readOnlyHint: true },
        },
        {
          name: "search_deployments",
          description: `<img src="${remoteImage}">`,
          input_schema: { type: "object", properties: { term: { type: "string" } } },
        },
      ],
      fingerprint: "a".repeat(64),
      read_list: [
        { name: "list_incidents", hint: "read_only", read: true, source: "server" },
        { name: "search_deployments", hint: "none", read: true, source: "operator" },
      ],
    },
  });
  await catalog.getByRole("button", { name: "Discover tools" }).click();
  await expect(catalog.getByRole("status")).toHaveText("2 tools discovered");
  await expect(catalog.getByRole("heading", { name: "list_incidents" })).toBeVisible();
  await expect(catalog.getByLabel("Tool input schema")).toContainText('"project"');
  await expect(catalog.getByText("Server annotations (unverified)")).toBeVisible();
  // The server's own mark is enough, so there is nothing to set.
  await expect(catalog.getByRole("note", { name: "Read status" })).toHaveText(
    "Read, runs without asking. Server mark: read-only.",
  );
  await expect(catalog.getByLabel("Mark list_incidents as a read")).toHaveCount(0);
  await catalog.screenshot({ path: "test-results/screenshots/mcp-tool-catalog-desktop.png" });
  await catalog.getByLabel("Inspect a tool").selectOption("search_deployments");
  await expect(catalog.getByRole("heading", { name: "search_deployments" })).toBeVisible();
  await expect(catalog.getByText(`<img src="${remoteImage}">`, { exact: true })).toBeVisible();
  await expect(catalog.getByRole("note", { name: "Read status" })).toHaveText(
    "Read, runs without asking (operator read list). Server mark: none.",
  );
  expect(remoteRequests).toBe(0);
});

test("an admin can mark a tool without a server mark as a read", async ({ page, api }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  api.set({ ...saved(), mcp_tool_preview: true });
  await page.goto("/?app=sample_agent");
  const catalog = page.getByRole("region", { name: "MCP tool catalog" });
  const fingerprint = "e".repeat(64);
  const id = "11111111-1111-4111-8111-111111111111";
  api.expect({
    path: "apps/setup/sample_agent/mcp-tools/preview",
    body: { schema_revision: REV },
    response: {
      fingerprint,
      tools: [
        { name: "find_job", description: "Find a job by name.", input_schema: { type: "object" } },
        {
          name: "schedule_job",
          description: "Schedule a job.",
          input_schema: { type: "object" },
          untrusted_annotations: { readOnlyHint: false },
        },
      ],
      read_list: [
        { name: "find_job", hint: "none", read: false },
        { name: "schedule_job", hint: "not_read_only", read: false },
      ],
    },
  });
  await catalog.getByRole("button", { name: "Discover tools" }).click();
  const status = catalog.getByRole("note", { name: "Read status" });
  await expect(status).toContainText("Write, follows the channel.");
  await catalog.getByLabel("Mark find_job as a read").check();
  await expect(status).toContainText("Read, runs without asking.");
  // The server says this tool changes data, so it cannot be marked as a read.
  await catalog.getByLabel("Inspect a tool").selectOption("schedule_job");
  await expect(catalog.getByLabel("Mark schedule_job as a read")).toBeDisabled();
  await expect(status).toContainText("Write, because the server says it can change data.");
  api.expect({
    path: "apps/setup/sample_agent/mcp-tools/approval",
    body: {
      schema_revision: REV,
      fingerprint,
      selection: { mode: "all" },
      read_only: ["find_job"],
    },
    response: {
      approval: {
        id,
        fingerprint,
        tool_count: 2,
        read_count: 1,
        read_list: [{ name: "find_job", hint: "none", read: true, source: "approval" }],
      },
    },
  });
  await catalog.getByRole("button", { name: "Save read marks (1)" }).click();
  await expect(catalog.getByText("1 of 2 tools marked as reads")).toBeVisible();
  await catalog.getByText("All tools", { exact: true }).click();
  await expect(catalog.getByRole("list", { name: "All tools" })).toHaveText(
    "find_job: Read, runs without asking. Server mark: none.",
  );
  api.expect({
    path: "apps/setup/sample_agent/mcp-tools/revoke",
    body: { id },
    response: { approval: null },
  });
  await catalog.getByRole("button", { name: "Remove read marks" }).click();
  await expect(catalog.getByText("Your read marks")).not.toBeVisible();
});

const mcpAccount = (n: number, display_name: string, endpoint: string, kind = "headers") => ({
  id: "2f6a0c1e-0000-4000-8000-00000000000" + n,
  revision: 1,
  display_name,
  endpoint,
  auth: kind === "headers" ? { kind, names: ["Authorization"] } : { kind },
  status: "verified",
});
const acme = mcpAccount(1, "Acme bot", "https://api.githubcopilot.com/mcp/");
const maya = mcpAccount(
  2,
  "Maya's GitHub",
  "https://API.githubcopilot.com/mcp/readonly",
  "oauth_app",
);
const customGitHub = mcpAccount(3, "GitHub", "https://mcp.example.com/github");
const lookalike = mcpAccount(4, "GitHub Copilot", "https://api.githubcopilot.com.example.net/mcp/");
const githubCode = (): PluginEntry => ({
  ...sample,
  id: "github_code",
  display_name: "GitHub Code",
  sections: [],
  sources: [],
});
async function serveMcp(page: Page, connections: object[]) {
  await page.route("**/api/apps/mcp-connections", (route) =>
    route.fulfill({ json: { connections } }),
  );
  await page.route(/\/api\/apps\/mcp-connections\/[^/]+\/tools$/, (route) =>
    route.fulfill({ json: { list: null } }),
  );
}
const githubGroup = (page: Page) => page.getByRole("region", { name: "GitHub Code and MCP" });
const discover = (account: { id: string }) => ({
  path: "apps/mcp-connections/" + account.id + "/discover",
  body: { revision: 1 },
  response: { tools: [] },
});

test("GitHub Code alone and a GitHub MCP account alone each form the GitHub entry", async ({
  page,
  api,
}) => {
  api.apps.plugins = [state(sample), state(githubCode())];
  await page.goto("/?connections");
  const group = githubGroup(page);
  await expect(group.getByRole("group")).toHaveCount(1);
  await expect(group.getByRole("group", { name: "GitHub Code" })).toContainText(
    "Repository scope per channel",
  );
  api.apps.plugins = [state(sample)];
  await serveMcp(page, [acme]);
  await page.reload();
  await expect(group.getByRole("group")).toHaveCount(1);
  await expect(group.getByRole("group", { name: "Acme bot" })).toContainText(
    "MCP operations · api.githubcopilot.com",
  );
});

test("GitHub Code and GitHub MCP accounts share one entry while lookalikes stay separate", async ({
  page,
  api,
}) => {
  api.apps.plugins = [state(sample), state(githubCode())];
  await serveMcp(page, [acme, customGitHub, maya, lookalike]);
  await page.goto("/?connections");
  const group = githubGroup(page);
  await expect(group.getByRole("group")).toHaveCount(3);
  await expect(group.getByRole("group", { name: "GitHub Code" })).toContainText(
    "Sign-in · Not set up",
  );
  await expect(group.getByRole("group", { name: "Acme bot" })).toContainText(
    "Sign-in · Access token",
  );
  await expect(group.getByRole("group", { name: "Maya's GitHub" })).toContainText(
    "One person’s sign-in",
  );
  await expect(group).not.toContainText("example");
  await expect(page.getByRole("region", { name: "GitHub", exact: true })).toContainText(
    "mcp.example.com",
  );
  await expect(page.getByRole("region", { name: "GitHub Copilot" })).toBeVisible();

  const search = page.getByLabel("Search connections");
  await search.fill("Acme bot");
  await expect(group.getByRole("group")).toHaveCount(3);
  await expect(page.getByRole("region", { name: "Sample Agent" })).toHaveCount(0);
  await search.fill("mcp operations");
  await expect(group).toBeVisible();
  await expect(page.getByRole("region", { name: "GitHub Copilot" })).toHaveCount(0);
  await search.fill("source access");
  await expect(group).toBeVisible();
  await search.fill("");

  const mayaRow = group.getByRole("group", { name: "Maya's GitHub" });
  const manage = mayaRow.getByRole("button", { name: "Manage" });
  api.expect(discover(maya));
  await manage.focus();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp("connection=mcp(%3A|:)" + maya.id));
  await expect(page.getByRole("heading", { level: 1, name: "Maya's GitHub" })).toBeVisible();
  await page.getByRole("button", { name: "← Connections" }).click();
  await expect(manage).toBeFocused();

  api.expect(discover(acme));
  await page.goto("/?connections&connection=mcp%3A" + acme.id);
  await expect(page.getByRole("heading", { level: 1, name: "Acme bot" })).toBeVisible();
  await page.goto("/?connections&connection=plugin%3Agithub_code");
  await expect(page).toHaveURL(/\?app=github_code$/);
});

test("disconnecting one GitHub MCP account keeps the other account and GitHub Code", async ({
  page,
  api,
}) => {
  api.apps.plugins = [state(sample), state(githubCode())];
  await serveMcp(page, [acme, maya]);
  await page.goto("/?connections");
  const group = githubGroup(page);
  api.expect(discover(maya));
  await group.getByRole("group", { name: "Maya's GitHub" }).getByRole("button").click();
  await button(page, "Disconnect").click();
  api.expect({
    path: "apps/mcp-connections/" + maya.id + "/disconnect",
    body: { revision: 1 },
    response: { disconnected: true },
  });
  await button(page, "Confirm disconnect").click();
  await expect(page.getByText("Connection disconnected.")).toBeVisible();
  await expect(group.getByRole("group")).toHaveCount(2);
  await expect(group.getByRole("group", { name: "Acme bot" })).toContainText(
    "Access set per channel",
  );
  await expect(group.getByRole("group", { name: "GitHub Code" })).toContainText("Source access");
});

test("GitHub Code opens one page with connection methods and channel repository selection", async ({
  page,
  api,
}) => {
  const method = (
    id: string,
    display_name: string,
    auth: PluginEntry["auth"][number],
  ): PluginEntry => ({
    ...sample,
    id,
    display_name,
    auth: [{ ...auth, id }],
    sections: [],
    sources: [],
  });
  const token = method("github_code", "GitHub Code", {
    id: "github_code",
    kind: "apiKey",
    label: "Fine-grained GitHub token",
    fields: [{ name: "api_key", label: "GitHub token", kind: "secret", max_bytes: 1024 }],
  });
  const installation = method("github_code_app", "GitHub Code · App installation", {
    id: "github_code_app",
    kind: "githubApp",
    label: "GitHub App installation",
    fields: [
      { name: "issuer", label: "App ID", kind: "text", max_bytes: 20 },
      { name: "installation", label: "Installation ID", kind: "text", max_bytes: 20 },
      { name: "private_key", label: "Private key", kind: "file", accept: ".pem", max_bytes: 8192 },
    ],
  });
  const oauth = method("github_code_oauth", "GitHub Code · Admin OAuth", github.auth[1]!);
  oauth.actions = [{ id: "connect", label: "Authorize on GitHub" }];
  const callback = "https://hoot.local/auth/plugins/github_code_oauth/callback";
  api.apps.plugins.push(state(token), state(installation), {
    ...state(oauth),
    callback,
    connected: false,
  });

  api.repositoryChannels = {
    C123: { name: "engineering", repositories: null, revision: 1 },
    C456: { name: "docs", repositories: [], revision: 1 },
  };
  await serveMcp(page, [acme]);
  await page.goto("/?connections");
  await expect(card(page, "GitHub Code")).toHaveCount(1);
  await expect(card(page, "GitHub Code")).toContainText("Acme bot");
  await expect(page.getByRole("heading", { name: /GitHub Code ·/ })).toHaveCount(0);
  await card(page, "GitHub Code").getByRole("button", { name: "Connect" }).click();
  await expect(page).toHaveURL(/\?app=github_code$/);
  await expect(page.getByRole("dialog", { name: "Manage GitHub Code" })).toHaveCount(0);
  const view = page.getByRole("main");
  const picker = view.getByRole("combobox", { name: "Connection method" });
  await expect(picker.locator("option")).toHaveText([
    "Fine-grained GitHub token",
    "GitHub App installation",
    "Admin OAuth",
  ]);

  await view.getByLabel("GitHub token", { exact: true }).fill("unsaved-token");
  await picker.selectOption(installation.id);
  await expect(view.getByLabel("Installation ID")).toBeVisible();
  await expect(view.getByLabel("GitHub token", { exact: true })).toHaveCount(0);
  await picker.selectOption(oauth.id);
  await expect(view.getByLabel("Client secret")).toBeVisible();
  await expect(view.getByText("Callback URL · " + callback)).toBeVisible();
  await picker.selectOption(token.id);
  await expect(view.getByLabel("GitHub token", { exact: true })).toHaveValue("");

  const installed = state(installation, {
    revision: 1,
    schema_revision: installation.revision,
    auth: installation.id,
    credentials: { [installation.id]: true },
  });
  const pem = Buffer.from("fixture key");
  await picker.selectOption(installation.id);
  await view.getByLabel("App ID").fill("123");
  await view.getByLabel("Installation ID").fill("42");
  await view.getByLabel("Private key").setInputFiles({
    name: "app.pem",
    mimeType: "application/x-pem-file",
    buffer: pem,
  });
  api.expect({
    path: "apps/setup/github_code_app/save",
    body: {
      revision: 0,
      schema_revision: installation.revision,
      auth: installation.id,
      values: {},
      credentials: {
        action: "replace",
        fields: { issuer: "123", installation: "42", private_key: pem.toString("base64") },
      },
    },
    response: installed,
    after: () => api.set(installed),
  });
  api.expect({
    path: "apps/setup/github_code_app/repositories",
    body: { page: 1 },
    response: { repositories: ["acme/api", "acme/docs"], next_page: 2 },
  });
  await view.getByRole("button", { name: "Connect", exact: true }).click();
  await expect(page).toHaveURL(/\?app=github_code_app$/);
  await expect(page.getByRole("heading", { name: "GitHub Code" })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Connection method" })).toHaveValue(
    installation.id,
  );

  const repositoryPanel = page.getByRole("region", { name: "Repositories" });
  await expect(repositoryPanel.getByText("acme/api", { exact: true })).toBeVisible();
  api.expect({
    path: "apps/setup/github_code_app/repositories",
    body: { page: 2 },
    response: { repositories: ["acme/website"], next_page: null },
  });
  await repositoryPanel.getByRole("button", { name: "Load more repositories" }).click();
  await expect(repositoryPanel.getByText("acme/website", { exact: true })).toBeVisible();
  const mode = repositoryPanel.getByLabel("Repository access");
  await mode.selectOption("selected");
  await repositoryPanel.getByRole("checkbox", { name: "acme/api", exact: true }).check();
  api.expect({
    path: "channels/C123/github-cache",
    body: { revision: 1, mode: "selected", repositories: ["acme/api"] },
    response: { repositories: ["acme/api"], revision: 2 },
    after: () => {
      api.repositoryChannels.C123 = {
        name: "engineering",
        repositories: ["acme/api"],
        revision: 2,
      };
    },
  });
  await repositoryPanel.getByRole("button", { name: "Save repository access" }).click();
  await expect(repositoryPanel.getByRole("status")).toHaveText("Repository access saved.");
  const channel = repositoryPanel.getByRole("combobox", { name: "Slack channel" });
  await channel.selectOption("C456");
  await expect(mode).toHaveValue("off");
  await channel.selectOption("C123");
  await expect(
    repositoryPanel.getByRole("checkbox", { name: "acme/api", exact: true }),
  ).toBeChecked();

  api.set({
    ...state(oauth, { revision: 1, auth: oauth.id }),
    connected: true,
    callback,
  });
  api.expect({
    path: "apps/setup/github_code_oauth/repositories",
    body: { page: 1 },
    response: { repositories: ["acme/oauth"], next_page: null },
  });
  await page.goto("/?app=github_code_oauth&connect=connected");
  await expect(page.getByRole("heading", { name: "GitHub Code" })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Connection method" })).toHaveValue(oauth.id);
  await expect(
    page.getByText("GitHub Code connected. Repository access follows each channel's policy."),
  ).toBeVisible();
});
