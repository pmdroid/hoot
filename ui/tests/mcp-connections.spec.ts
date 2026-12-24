import { expect, test, type Page } from "@playwright/test";
import { resolve } from "node:path";
import starters from "../../src/settings/mcp-starters.json" with { type: "json" };

const path = "/api/apps/mcp-connections";
const id = "89115c67-ecc6-4c04-9ad7-3cae62563458";
const saved = {
  id,
  revision: 1,
  display_name: "Example search",
  endpoint: "https://mcp.exa.ai/mcp",
  auth: { kind: "headers", names: ["x-api-key"] },
  status: "saved",
};

const toolsPath = path + "/" + id + "/tools";
const approvalId = "89115c67-ecc6-4c04-9ad7-3cae62563459";
const grantId = "89115c67-ecc6-4c04-9ad7-3cae6256345a";
const previewHash = "a".repeat(64);

async function dashboard(
  page: Page,
  available = true,
  withOAuth = false,
  catalog?: { conflict?: boolean },
  withInstalled = false,
) {
  const errors: string[] = [];
  const apps: unknown[] = [];
  let nativeOAuth:
    | {
        id: string;
        revision: number;
        timestamp?: string;
        display_name: string;
        endpoint: string;
        auth: object;
        status: string;
        discovery?: "tools" | "empty" | "failed";
        icon?: { color: string; path: string };
      }
    | undefined;
  let persisted: typeof nativeOAuth;
  let discoveryResult: "tools" | "empty" | "failed" = "tools";
  // The server's saved list. It exists after the first discovery.
  let listed = false;
  const settings: Record<string, string> = {};
  let policy: object = { tools: {} };
  let shared = false;
  const unusable: string[] = [];
  const reviews: Record<string, string> = {};
  const toolList = () =>
    listed
      ? {
          id: approvalId,
          revision: 1,
          policy,
          tools: [
            {
              name: "search_docs",
              description: "Search the synthetic documentation index.",
              hint: "read_only",
            },
            { name: "lookup_page", description: "<script>do_not_run()</script>", hint: "none" },
          ].map((tool) => ({
            ...tool,
            usable: !unusable.includes(tool.name),
            review: reviews[tool.name] ?? null,
            setting: settings[tool.name] ?? null,
            access:
              settings[tool.name] ??
              (reviews[tool.name] ? "off" : tool.hint === "read_only" ? "read" : "write"),
          })),
        }
      : null;
  let conflict = catalog?.conflict;
  let dcrPosts = 0;
  const oauthPath = "/api/apps/mcp-oauth-apps";
  const writes: { path: string; body: unknown }[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/*", async (route) => {
    const request = route.request();
    const { origin, pathname } = new URL(request.url());
    if (
      withOAuth &&
      origin === "https://oauth.example.test" &&
      pathname === "/authorize" &&
      nativeOAuth?.status === "needs_authorization"
    ) {
      nativeOAuth.status = "authorized";
      return route.fulfill({
        contentType: "text/html",
        body: '<meta http-equiv="refresh" content="0;url=https://hoot.local/?connections&native_mcp_oauth=connected">',
      });
    }
    if (origin !== "https://hoot.local") {
      errors.push("Unexpected external request " + origin);
      return route.abort();
    }
    if (pathname === "/" || /^\/assets\/[\w-]+\.(css|png|js)$/.test(pathname)) {
      const file =
        pathname === "/"
          ? "../assets/index.html"
          : pathname === "/assets/app.js"
            ? "dist/app.js"
            : ".." + pathname;
      return route.fulfill({ path: resolve(file) });
    }
    if (pathname === "/api/session")
      return route.fulfill({
        json: {
          actor: "U123",
          name: "Maya Chen",
          role: "owner",
          team_id: "T123",
          team: "Northstar",
          csrf: "fixture-csrf",
          slack_role: "Workspace owner",
          admins: [],
        },
      });
    if (pathname === "/api/settings")
      return route.fulfill({
        json: {
          revision: 1,
          active: true,
          openrouter: null,
          channel: "C123",
          channels: catalog ? [{ id: "C123", name: "engineering" }] : [],
        },
      });
    if (pathname === "/api/apps/installs")
      return route.fulfill({
        json: {
          installed: withInstalled
            ? [
                {
                  plugin: "example_queue",
                  name: "Example Queue",
                  version: "1.0.0",
                  state: "enabled",
                  source: "Local archive",
                  connection: 27,
                  channels: [],
                  write_channels: [],
                  writes: false,
                  oauth: false,
                },
              ]
            : [],
          pending: [],
          workers: [],
        },
      });
    if (pathname === "/api/apps/setup")
      return route.fulfill({ json: { version: 1, connection: "shared", plugins: [] } });
    if (pathname === "/api/apps/mcp-starters" && request.method() === "GET")
      return route.fulfill({ json: { starters } });
    if (pathname === oauthPath + "/discover" && request.method() === "POST") {
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      const body = request.postDataJSON();
      if (body.resource === "https://example.test/mcp") {
        return route.fulfill({
          json: {
            resource: body.resource,
            issuer: "https://oauth.example.test/",
            authorization_endpoint: "https://oauth.example.test/authorize",
            token_endpoint: "https://oauth.example.test/token",
            resource_metadata_url: "https://example.test/metadata",
            scopes_supported: ["read:docs", "read:search"],
            registration_endpoint: "https://oauth.example.test/register",
          },
        });
      }
      return route.fulfill({
        status: 400,
        json: {
          error:
            "Allow https://oauth.example.test in Network restrictions, then retry OAuth discovery.",
        },
      });
    }
    if (pathname === oauthPath + "/register-public-client" && request.method() === "POST") {
      dcrPosts++;
      const body = request.postDataJSON();
      writes.push({ path: pathname, body });
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      expect.soft(dcrPosts).toBe(1);
      return route.fulfill({
        status: 409,
        json: { error: "Provider outcome unknown. Hoot will not send the request again." },
      });
    }
    if (pathname === oauthPath) {
      if (!withOAuth) return route.fulfill({ status: 404, json: { error: "Unavailable" } });
      const template = "https://hoot.local/auth/mcp/{id}/callback";
      if (request.method() === "GET")
        return route.fulfill({ json: { redirect_uri_template: template, applications: apps } });
      const draft = request.postDataJSON();
      writes.push({ path: pathname, body: draft });
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      const record = {
        id: draft.id,
        revision: 1,
        display_name: draft.display_name,
        resource: draft.resource,
        redirect_uri: template.replace("{id}", draft.id),
      };
      apps.push(record);
      return route.fulfill({ json: record });
    }
    if (pathname === path && request.method() === "GET") {
      return available
        ? route.fulfill({
            json: { connections: persisted ? [persisted] : nativeOAuth ? [nativeOAuth] : [] },
          })
        : route.fulfill({ status: 404, json: { error: "Unavailable" } });
    }
    if (pathname === "/api/channels/C123/native-mcp") {
      if (request.method() === "POST") {
        const body = request.postDataJSON();
        writes.push({ path: pathname, body });
        shared = body.approval !== null;
      }
      return route.fulfill({
        json: {
          scope_revision: 7,
          grants: shared ? [{ id: grantId, approval: approvalId, connection: id }] : [],
        },
      });
    }
    if (pathname === toolsPath && request.method() === "GET")
      return route.fulfill({ json: { list: toolList() } });
    if (catalog && request.method() === "POST" && pathname === toolsPath) {
      const body = request.postDataJSON();
      writes.push({ path: pathname, body });
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      if (conflict || body.id !== approvalId) {
        conflict = false;
        return route.fulfill({ status: 409, json: { error: "Tools changed" } });
      }
      if (body.policy) policy = body.policy;
      if (body.tool?.setting) settings[body.tool.name] = body.tool.setting;
      else if (body.tool) delete settings[body.tool.name];
      return route.fulfill({ json: { list: toolList() } });
    }
    if (withOAuth && pathname === path + "/" + id + "/oauth" && request.method() === "POST") {
      writes.push({ path: pathname, body: request.postDataJSON() });
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      // Like the server, starting sign-in keeps the saved revision.
      return route.fulfill({
        json: {
          url: "https://oauth.example.test/authorize?state=synthetic",
          revision: nativeOAuth?.revision,
        },
      });
    }
    if (
      request.method() === "POST" &&
      (pathname === path ||
        pathname === path + "/" + id + "/disconnect" ||
        pathname === path + "/" + id + "/discover")
    ) {
      writes.push({ path: pathname, body: request.postDataJSON() });
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      if (pathname.endsWith("/discover")) {
        if (persisted) persisted.discovery = discoveryResult;
        listed ||= discoveryResult === "tools";
        if (discoveryResult === "failed")
          return route.fulfill({ status: 400, json: { error: "Discovery failed" } });
        return route.fulfill({
          json: {
            fingerprint: previewHash,
            tools:
              discoveryResult === "empty"
                ? []
                : [
                    {
                      name: "search_docs",
                      description: "Search the synthetic documentation index.",
                      input_schema: { type: "object", properties: { query: { type: "string" } } },
                    },
                    {
                      name: "lookup_page",
                      description: "<script>do_not_run()</script>",
                      input_schema: { type: "object", properties: { page_id: { type: "string" } } },
                    },
                  ],
          },
        });
      }
      if (pathname !== path) {
        persisted = undefined;
        nativeOAuth = undefined;
        return route.fulfill({ json: { disconnected: true } });
      }
      const { display_name, endpoint, auth } = request.postDataJSON();
      const connection = {
        id,
        revision: 1,
        display_name,
        endpoint,
        auth,
        status: auth.kind === "oauth_app" ? "needs_authorization" : "saved",
        icon: starters.find((candidate) =>
          candidate.endpoints.some((site) => site.url === endpoint),
        )?.icon,
      };
      if (auth.kind === "oauth_app") nativeOAuth = connection;
      if (catalog) persisted = connection;
      return route.fulfill({ json: { connection } });
    }
    errors.push("Unexpected request " + request.method() + " " + pathname);
    return route.abort();
  });
  await page.setViewportSize({ width: 1440, height: 985 });
  await page.goto("/?connections");
  await expect(page.getByRole("heading", { name: "Connections", level: 1 })).toBeVisible();
  return {
    errors,
    writes,
    unusable,
    reviews,
    setDiscovery: (outcome: typeof discoveryResult) => {
      discoveryResult = outcome;
    },
  };
}

async function manageSaved(page: Page, name: string) {
  const card = page.getByRole("region", { name, exact: true });
  await expect(card).toHaveClass(/connection-row/);
  await card.getByRole("button", { name: "Manage", exact: true }).click();
  return page.getByRole("article", { name });
}

async function directory(page: Page) {
  await page.getByRole("button", { name: "Add connection", exact: true }).click();
  await page.getByRole("button", { name: "MCP server", exact: true }).click();
  return page.getByRole("dialog", { name: "Add MCP server" });
}

test("loads starters only from the backend and can retry an unavailable catalog", async ({
  page,
}) => {
  const log = await dashboard(page);
  let requests = 0;
  await page.route("**/api/apps/mcp-starters", (route) => {
    expect(route.request().method()).toBe("GET");
    requests++;
    if (requests === 1) return route.fulfill({ status: 503, json: { error: "Unavailable" } });
    return route.fulfill({
      json: {
        starters: [
          {
            ...starters[0],
            id: "test-catalog-server",
            name: "Backend-only server",
            endpoints: [{ label: "Fixture", url: "https://catalog.example.test/mcp" }],
          },
        ],
      },
    });
  });
  const dialog = await directory(page);
  await expect(dialog.getByRole("alert")).toContainText("Could not load starter servers");
  await expect(dialog.getByRole("button", { name: "Add a custom MCP server" })).toBeEnabled();
  await dialog.getByRole("button", { name: "Retry", exact: true }).click();
  await dialog.getByRole("button", { name: "Set up Backend-only server" }).click();
  await expect(dialog.getByLabel("Server URL")).toHaveValue("https://catalog.example.test/mcp");
  expect(requests).toBe(2);
  expect(log.writes).toEqual([]);
  expect(log.errors).toEqual([]);
});

test("opens the Apps directory, reuses a starter, and saves without activating tools", async ({
  page,
}) => {
  const log = await dashboard(page, true, false, undefined, true);
  const dialog = await directory(page);
  for (const name of ["Linear", "Datadog", "Sentry", "GitHub", "Exa"]) {
    const item = dialog.getByRole("button", { name: "Set up " + name });
    await expect(item).toBeVisible();
    await expect(item.locator("svg")).toHaveCount(1);
  }
  if (process.env.HOOT_MCP_DIRECTORY_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_DIRECTORY_SHOT });
  await dialog.getByRole("searchbox", { name: "Search MCP servers" }).fill("exa");
  await expect(dialog.getByRole("button", { name: "Set up Linear" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Set up Exa" }).click();
  await expect(dialog.getByLabel("Server URL")).toHaveValue(saved.endpoint);
  await expect(dialog.getByRole("option", { name: /OAuth.*not available/i })).toBeDisabled();
  if (process.env.HOOT_MCP_SETUP_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_SETUP_SHOT });
  await dialog.getByLabel("Connection name").fill(saved.display_name);
  await dialog.locator('input[type="password"]').fill("synthetic-key");
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  await expect(dialog).toHaveCount(0);
  const row = page.getByRole("article", { name: saved.display_name });
  await expect(row.getByText("Tools discovered", { exact: true })).toBeVisible();
  await expect(
    row.getByRole("region", { name: "Tools", exact: true }).getByText("1 read · 1 write"),
  ).toBeVisible();
  if (process.env.HOOT_AUTO_TOOLS_SHOT)
    await page.screenshot({ path: process.env.HOOT_AUTO_TOOLS_SHOT });
  await expect(page.getByText("synthetic-key")).toHaveCount(0);
  expect(log.writes).toEqual([
    {
      path,
      body: {
        display_name: saved.display_name,
        endpoint: saved.endpoint,
        auth: { kind: "headers", names: ["x-api-key"] },
        credentials: { "x-api-key": "synthetic-key" },
      },
    },
    { path: path + "/" + id + "/discover", body: { revision: 1 } },
  ]);
  await row.getByText("Advanced", { exact: true }).click();
  const preview = row.getByRole("region", { name: "Discovered tool preview" });
  await expect(preview.getByText("2 tools discovered")).toBeVisible();
  await expect(preview.locator("pre")).toContainText('"query"');
  if (process.env.HOOT_MCP_PREVIEW_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_PREVIEW_SHOT });
  await preview.getByLabel("Tool metadata").selectOption({ label: "lookup_page" });
  await expect(preview.getByText("<script>do_not_run()</script>", { exact: true })).toBeVisible();
  await expect(preview.locator("script")).toHaveCount(0);
  await row.getByRole("button", { name: "Disconnect", exact: true }).click();
  expect(log.writes).toHaveLength(2);
  expect(log.writes[1]).toEqual({ path: path + "/" + id + "/discover", body: { revision: 1 } });
  await row.getByRole("button", { name: "Confirm disconnect" }).click();
  await expect(page.getByText("Connection disconnected.")).toBeVisible();
  await expect(row).toHaveCount(0);
  expect(log.writes[2]).toEqual({ path: path + "/" + id + "/disconnect", body: { revision: 1 } });
  expect(log.errors).toEqual([]);
});

test("discovery status survives reload and does not brand custom endpoints", async ({ page }) => {
  const log = await dashboard(page, true, false, {});
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Set up Exa" }).click();
  await dialog.locator('input[type="password"]').fill("synthetic-key");
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  const row = page.getByRole("region", { name: "Exa", exact: true });
  await expect(
    page.getByRole("article", { name: "Exa" }).getByText("Tools discovered", { exact: true }),
  ).toBeVisible();
  await page.goto("/?connections");
  await expect(row.getByText("Tools discovered", { exact: true })).toBeVisible();
  const exa = starters.find((starter) => starter.id === "exa");
  expect(exa).toBeDefined();
  await expect(row.locator('path[fill="#1018EB"]')).toHaveAttribute("d", exa!.icon.path);
  if (process.env.HOOT_MCP_DISCOVERY_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_DISCOVERY_SHOT });

  log.setDiscovery("empty");
  const empty = await manageSaved(page, "Exa");
  await expect(empty.getByText("No tools found", { exact: true })).toBeVisible();
  await page.goto("/?connections");
  await expect(row.getByText("No tools found", { exact: true })).toBeVisible();

  log.setDiscovery("failed");
  const failed = await manageSaved(page, "Exa");
  await expect(failed.getByText("Discovery failed", { exact: true })).toBeVisible();
  await page.goto("/?connections");
  await expect(row.getByText("Discovery failed", { exact: true })).toBeVisible();

  const custom = await directory(page);
  await custom.getByRole("button", { name: "Add a custom MCP server" }).click();
  await custom.getByLabel("Connection name").fill("Exa-looking custom server");
  await custom.getByLabel("Server URL").fill("https://mcp.exa.ai/custom");
  await custom.getByLabel("Authentication").selectOption("none");
  await custom.getByRole("button", { name: "Save server settings" }).click();
  await expect(
    page
      .getByRole("region", { name: "Exa-looking custom server", exact: true })
      .locator('path[fill="#1018EB"]'),
  ).toHaveCount(0);
  expect(log.errors).toEqual([]);
});

test("custom setup sends only validated inputs and clears secrets if the destination changes", async ({
  page,
}) => {
  const log = await dashboard(page);
  const dialog = await directory(page);
  await dialog.getByRole("searchbox").fill("not-in-starters");
  await expect(dialog.getByText("No starter server matches.")).toBeVisible();
  await dialog.getByRole("button", { name: "Add a custom MCP server" }).click();
  await expect(dialog.getByRole("heading", { name: "Custom MCP server" })).toBeFocused();
  await dialog.getByLabel("Connection name").fill("Example tools");
  await dialog.getByLabel("Server URL").fill("https://example.test/mcp?token=unsafe");
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  await expect(dialog.getByRole("alert")).toContainText("HTTPS server URL");
  expect(log.writes).toHaveLength(0);
  await dialog.getByLabel("Server URL").fill("https://example.test/mcp");
  await dialog.getByLabel("Authentication").selectOption("headers");
  await dialog.getByLabel("Header name 1").fill("Host");
  await dialog.getByLabel("Header value 1").fill("synthetic-old");
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  await expect(dialog.getByRole("alert")).toContainText("Reserved headers");
  await dialog.getByLabel("Server URL").fill("https://example.invalid/servers/mcp");
  await expect(dialog.getByLabel("Header value 1")).toHaveValue("");
  await dialog.getByLabel("Header name 1").fill("Authorization");
  await dialog.getByLabel("Header value 1").fill("Bearer synthetic-new");
  await dialog.getByRole("button", { name: "Add header" }).click();
  await dialog.getByLabel("Header name 2").fill("x-application-key");
  await dialog.getByLabel("Header value 2").fill("synthetic-second");
  if (process.env.HOOT_MCP_CUSTOM_SHOT) {
    await dialog.getByLabel("Header value 1").clear();
    await dialog.getByLabel("Header value 2").clear();
    await page.screenshot({ path: process.env.HOOT_MCP_CUSTOM_SHOT });
    await dialog.getByLabel("Header value 1").fill("Bearer synthetic-new");
    await dialog.getByLabel("Header value 2").fill("synthetic-second");
  }
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("1 read · 1 write")).toBeVisible();
  expect(log.writes).toEqual([
    {
      path,
      body: {
        display_name: "Example tools",
        endpoint: "https://example.invalid/servers/mcp",
        auth: { kind: "headers", names: ["authorization", "x-application-key"] },
        credentials: {
          authorization: "Bearer synthetic-new",
          "x-application-key": "synthetic-second",
        },
      },
    },
    { path: path + "/" + id + "/discover", body: { revision: 1 } },
  ]);
  expect(log.errors).toEqual([]);
});

test("can browse older servers without advertising a working form", async ({ page }) => {
  const log = await dashboard(page, false);
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Set up Datadog" }).click();
  await expect(dialog.getByLabel("Endpoint region")).toBeVisible();
  await expect(
    dialog.getByText("Saving MCP server settings isn’t available right now."),
  ).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Save server settings" })).toBeDisabled();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("button", { name: "Add connection", exact: true })).toBeFocused();
  expect(log.writes).toEqual([]);
  expect(log.errors).toEqual([]);
});

test("regional Datadog and its two header presets stay distinct", async ({ page }) => {
  const log = await dashboard(page);
  const dialog = await directory(page);
  await dialog.getByRole("searchbox").fill("observability");
  await expect(dialog.getByRole("button", { name: "Set up Sentry" })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Set up Linear" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Set up Datadog" }).click();
  await dialog.getByLabel("Endpoint region").selectOption({ label: "EU1" });
  await dialog.getByLabel("Authentication").selectOption("legacy-keys");
  await dialog.getByLabel("Datadog API key", { exact: true }).fill("synthetic-dd-api");
  await dialog.getByLabel("Datadog application key", { exact: true }).fill("synthetic-dd-app");
  await expect(dialog.locator('input[type="password"]')).toHaveCount(2);
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("1 read · 1 write")).toBeVisible();
  expect(log.writes).toEqual([
    {
      path,
      body: {
        display_name: "Datadog",
        endpoint: "https://mcp.datadoghq.eu/v1/mcp",
        auth: { kind: "headers", names: ["dd-api-key", "dd-application-key"] },
        credentials: { "dd-api-key": "synthetic-dd-api", "dd-application-key": "synthetic-dd-app" },
      },
    },
    { path: path + "/" + id + "/discover", body: { revision: 1 } },
  ]);
  expect(log.errors).toEqual([]);
});

test("automatic public registration needs a click and leaves uncertain results recoverable manually", async ({
  page,
}) => {
  const log = await dashboard(page, true, true);
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Add a custom MCP server" }).click();
  await dialog.getByLabel("Server URL").fill("https://example.test/mcp");
  await dialog.getByLabel("Authentication").selectOption("oauth");
  await dialog.getByRole("button", { name: "Set up OAuth app" }).click();
  await dialog.getByRole("button", { name: "Discover OAuth settings" }).click();
  const register = dialog.getByRole("button", { name: "Register public client at provider" });
  await expect(register).toBeVisible();
  expect(log.writes).toHaveLength(0);
  await dialog.getByLabel("OAuth app name").fill("Example public client");
  await dialog.getByRole("checkbox", { name: "read:docs" }).check();
  if (process.env.HOOT_DCR_MCP_OAUTH_SHOT) {
    await register.scrollIntoViewIfNeeded();
    await page.screenshot({ path: process.env.HOOT_DCR_MCP_OAUTH_SHOT });
  }
  await register.click();
  await expect(dialog.getByRole("alert")).toContainText("Hoot will not send the request again");
  await expect(register).toBeDisabled();
  await expect(dialog.getByLabel("Public client ID")).toBeEditable();
  expect(log.writes).toHaveLength(1);
  expect(log.writes[0]?.body).toMatchObject({
    scopes: ["read:docs"],
    registration_endpoint: "https://oauth.example.test/register",
  });
  expect(log.writes[0]?.body).not.toHaveProperty("client_id");
});

test("discovers OAuth metadata before choosing scopes or registering a public client", async ({
  page,
}) => {
  const log = await dashboard(page, true, true);
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Add a custom MCP server" }).click();
  await dialog.getByLabel("Connection name").fill("Example OAuth");
  await dialog.getByLabel("Server URL").fill("https://example.test/mcp");
  await dialog.getByLabel("Authentication").selectOption("oauth");
  await dialog.getByRole("button", { name: "Set up OAuth app" }).click();
  await dialog.getByRole("button", { name: "Discover OAuth settings" }).click();
  await expect(dialog.getByLabel("Authorization endpoint")).toHaveValue(
    "https://oauth.example.test/authorize",
  );
  await expect(dialog.getByLabel("Scopes", { exact: true })).toHaveValue("");
  await expect(dialog.getByRole("checkbox", { name: "read:docs" })).not.toBeChecked();
  expect(log.writes).toHaveLength(0);
  await dialog.getByRole("checkbox", { name: "read:docs" }).check();
  await dialog.getByLabel("Public client ID").fill("example-public-client");
  await dialog.getByLabel("OAuth app name").fill("Example public client");
  await dialog.getByRole("button", { name: "Save OAuth app" }).click();
  await expect(dialog.getByLabel("Registered OAuth app")).toBeVisible();
  expect(log.writes[0]?.body).toMatchObject({
    application: {
      scopes: ["read:docs"],
      resource_metadata_url: "https://example.test/metadata",
    },
  });
});

test("keeps manual setup usable when OAuth discovery is blocked", async ({ page }) => {
  await dashboard(page, true, true);
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Add a custom MCP server" }).click();
  await dialog.getByLabel("Server URL").fill("https://other.example.test/mcp");
  await dialog.getByLabel("Authentication").selectOption("oauth");
  await dialog.getByRole("button", { name: "Set up OAuth app" }).click();
  await dialog.getByRole("button", { name: "Discover OAuth settings" }).click();
  await expect(dialog.getByRole("alert")).toContainText(
    "Allow https://oauth.example.test in Network restrictions",
  );
  await expect(dialog.getByLabel("Issuer URL")).toBeEditable();
});

test("sets up a manual OAuth client without leaving Add MCP server", async ({ page }) => {
  const log = await dashboard(page, true, true);
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Add a custom MCP server" }).click();
  await dialog.getByLabel("Connection name").fill("Example OAuth");
  await dialog.getByLabel("Server URL").fill("https://example.test/mcp");
  await dialog.getByLabel("Authentication").selectOption("oauth");
  await expect(dialog.getByRole("button", { name: "Save server settings" })).toBeDisabled();
  await dialog.getByRole("button", { name: "Set up OAuth app" }).click();
  const redirect = await dialog.getByLabel("Redirect URI").inputValue();
  await expect(dialog.getByLabel("MCP resource URL")).not.toBeEditable();
  await expect(dialog.getByLabel("MCP resource URL")).toHaveValue("https://example.test/mcp");
  await dialog.getByLabel("OAuth app name").fill("Example public client");
  await dialog.getByLabel("Issuer URL").fill("https://oauth.example.test");
  await dialog.getByLabel("Authorization endpoint").fill("https://oauth.example.test/authorize");
  await dialog.getByLabel("Token endpoint").fill("https://oauth.example.test/token");
  await dialog.getByLabel("Public client ID").fill("example-public-client");
  await dialog.getByLabel("Scopes", { exact: true }).fill("read:docs");
  if (process.env.HOOT_INLINE_MCP_OAUTH_SHOT)
    await page.screenshot({ path: process.env.HOOT_INLINE_MCP_OAUTH_SHOT });
  await dialog.getByRole("button", { name: "Save OAuth app" }).click();
  await expect(dialog.getByLabel("Connection name")).toHaveValue("Example OAuth");
  await expect(dialog.getByLabel("Server URL")).toHaveValue("https://example.test/mcp");
  await expect(dialog.getByLabel("Registered OAuth app")).toHaveValue(redirect.split("/").at(-2)!);
  await expect(dialog.locator('input[type="password"]')).toHaveCount(0);
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  await expect(
    page.getByRole("article", { name: "Example OAuth" }).getByText("Needs authorization"),
  ).toBeVisible();
  expect(log.writes).toHaveLength(2);
});

test("registers a public OAuth app, then authorizes only the matching native connection", async ({
  page,
}) => {
  const log = await dashboard(page, true, true);
  const plainDialog = await directory(page);
  await plainDialog.getByRole("button", { name: "Manage MCP OAuth apps" }).click();
  const manage = page.getByRole("dialog", { name: "MCP OAuth apps" });
  await manage.getByRole("button", { name: "Register OAuth app" }).click();
  const redirect = await manage.getByLabel("Redirect URI").inputValue();
  expect(redirect).toMatch(/^https:\/\/hoot\.local\/auth\/mcp\/[a-f0-9-]+\/callback$/);
  const appId = redirect.split("/").at(-2)!;
  await manage.getByLabel("OAuth app name").fill("Example public client");
  await manage.getByLabel("MCP resource URL").fill("https://example.test/mcp");
  await manage.getByLabel("Issuer URL").fill("https://oauth.example.test");
  await manage.getByLabel("Authorization endpoint").fill("https://oauth.example.test/authorize");
  await manage.getByLabel("Token endpoint").fill("https://oauth.example.test/token");
  await manage.getByLabel("Public client ID").fill("example-public-client");
  await manage.getByLabel("Scopes", { exact: true }).fill("read:docs");
  if (process.env.HOOT_MCP_OAUTH_REGISTRATION_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_OAUTH_REGISTRATION_SHOT });
  await manage.getByRole("button", { name: "Save OAuth app" }).click();
  await expect(manage.getByText("App registered", { exact: true })).toBeVisible();
  await manage.getByRole("button", { name: "← MCP servers" }).click();

  const configure = page.getByRole("dialog", { name: "Add MCP server" });
  await configure.getByRole("button", { name: "Add a custom MCP server" }).click();
  await configure.getByLabel("Connection name").fill("Example OAuth");
  await configure.getByLabel("Server URL").fill("https://other.example.test/mcp");
  await configure.getByLabel("Authentication").selectOption("oauth");
  await expect(configure.getByRole("button", { name: "Set up OAuth app" })).toBeEnabled();
  await expect(configure.getByRole("button", { name: "Save server settings" })).toBeDisabled();
  await configure.getByLabel("Server URL").fill("https://example.test/mcp");
  await configure.getByLabel("Authentication").selectOption("oauth");
  await expect(configure.getByLabel("Registered OAuth app")).toHaveValue(appId);
  await expect(configure.locator('input[type="password"]')).toHaveCount(0);
  await configure.getByRole("button", { name: "Save server settings" }).click();
  let row = page.getByRole("article", { name: "Example OAuth" });
  await expect(row.getByText("Needs authorization")).toBeVisible();
  await expect(row.getByRole("button", { name: "Discover tools" })).toHaveCount(0);
  expect(log.writes).toHaveLength(2);
  expect(log.writes[0]).toEqual({
    path: "/api/apps/mcp-oauth-apps",
    body: {
      id: appId,
      display_name: "Example public client",
      resource: "https://example.test/mcp",
      application: {
        issuer: "https://oauth.example.test/",
        authorization_endpoint: "https://oauth.example.test/authorize",
        token_endpoint: "https://oauth.example.test/token",
        client_id: "example-public-client",
        scopes: ["read:docs"],
      },
    },
  });
  expect(log.writes[1]).toEqual({
    path,
    body: {
      display_name: "Example OAuth",
      endpoint: "https://example.test/mcp",
      auth: { kind: "oauth_app", app_id: appId },
    },
  });
  await row.getByRole("button", { name: "Authorize with OAuth" }).click();
  await page.waitForURL(/native_mcp_oauth=connected/);
  row = await manageSaved(page, "Example OAuth");
  await expect(row.getByText("Tools discovered", { exact: true })).toBeVisible();
  if (process.env.HOOT_MCP_OAUTH_AUTHORIZED_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_OAUTH_AUTHORIZED_SHOT });
  expect(log.writes[2]).toEqual({ path: path + "/" + id + "/oauth", body: { revision: 1 } });
  expect(log.writes).toHaveLength(4);
  expect(log.writes[3]?.path).toBe(path + "/" + id + "/discover");
  expect(log.errors).toEqual([]);
});

test("Authorize with OAuth opens the provider and keeps the saved revision", async ({ page }) => {
  const log = await dashboard(page, true, true);
  const consent = "https://oauth.example.test/authorize?state=synthetic";
  let receipt = { url: consent, revision: 4 };
  const starts: unknown[] = [];
  let opened: string | undefined;
  await page.route("**" + path, (route) =>
    route.request().method() === "GET"
      ? route.fulfill({
          json: {
            connections: [
              {
                id,
                revision: 3,
                display_name: "Example OAuth",
                endpoint: "https://example.test/mcp",
                auth: { kind: "oauth_app", app_id: approvalId },
                status: "needs_authorization",
              },
            ],
          },
        })
      : route.fallback(),
  );
  await page.route("**" + path + "/" + id + "/oauth", (route) => {
    starts.push(route.request().postDataJSON());
    return route.fulfill({ json: receipt });
  });
  await page.route("https://oauth.example.test/**", (route) => {
    opened ??= route.request().url();
    return route.fulfill({ contentType: "text/html", body: "<title>Provider sign-in</title>" });
  });
  await page.goto("/?connections");
  const row = await manageSaved(page, "Example OAuth");
  const authorize = row.getByRole("button", { name: "Authorize with OAuth" });
  const failed = page.getByText("Hoot could not start OAuth sign-in.");

  // A receipt for a different revision is not followed.
  await authorize.click();
  await expect(failed).toBeVisible();
  await expect(row.getByText("Needs authorization")).toBeVisible();
  expect(opened).toBeUndefined();

  // The server repeats the revision it was sent, and the browser leaves for the provider.
  receipt = { url: consent, revision: 3 };
  await authorize.click();
  await page.waitForURL(consent);
  await expect(page).toHaveTitle("Provider sign-in");
  expect(opened).toBe(consent);
  expect(starts).toEqual([{ revision: 3 }, { revision: 3 }]);
  expect(log.errors).toEqual([]);
});

async function saveForReview(page: Page) {
  const dialog = await directory(page);
  await dialog.getByRole("button", { name: "Add a custom MCP server" }).click();
  await dialog.getByLabel("Connection name").fill("Example approval");
  await dialog.getByLabel("Server URL").fill("https://example.test/mcp");
  await dialog.getByRole("button", { name: "Save server settings" }).click();
  const row = page.getByRole("article", { name: "Example approval" });
  await expect(row).toBeVisible();
  return row;
}

test("distinguishes an internal preview failure from upstream rejection", async ({ page }) => {
  await dashboard(page, true, false, {});
  let status = 500;
  await page.route("**/api/apps/mcp-connections/*/discover", (route) =>
    route.fulfill({ status, json: { error: "synthetic private failure text" } }),
  );
  const row = await saveForReview(page);
  await expect(
    page.getByText("Hoot could not load tools right now. Try again later."),
  ).toBeVisible();
  await expect(page.getByText("Check the server URL", { exact: false })).toHaveCount(0);
  await expect(page.getByText("synthetic private failure text")).toHaveCount(0);
  if (process.env.HOOT_MCP_PREVIEW_ERROR_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_PREVIEW_ERROR_SHOT });

  status = 400;
  await row.getByRole("button", { name: "Refresh tools", exact: true }).click();
  await expect(
    page.getByText("Check the server URL and authentication", { exact: false }),
  ).toBeVisible();
  await expect(page.getByText("synthetic private failure text")).toHaveCount(0);
});

test("tools are on by themselves and an admin changes only single ones", async ({ page }) => {
  const log = await dashboard(page, true, false, {});
  const row = await saveForReview(page);
  const tools = row.getByRole("region", { name: "Tools", exact: true });
  await expect(tools.getByText("1 read · 1 write")).toBeVisible();
  expect(log.writes.map((entry) => entry.path)).toEqual([path, path + "/" + id + "/discover"]);
  const lookup = tools.getByLabel("Use of lookup_page");
  await expect(lookup).toHaveValue("automatic");
  await expect(lookup.locator("option:checked")).toHaveText("Automatic (write)");
  await expect(tools.getByLabel("Use of search_docs").locator("option:checked")).toHaveText(
    "Automatic (read)",
  );
  await lookup.selectOption("off");
  await expect(tools.getByText("1 read · 0 write · 1 off")).toBeVisible();
  await expect(tools.getByText("lookup_page saved.")).toBeVisible();
  if (process.env.HOOT_MCP_TOOLS_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_TOOLS_SHOT });
  await page.reload();
  await expect(tools.getByText("1 read · 0 write · 1 off")).toBeVisible();
  await lookup.selectOption("automatic");
  await expect(tools.getByText("1 read · 1 write")).toBeVisible();
  expect(log.writes.filter((entry) => entry.path === toolsPath)).toEqual([
    { path: toolsPath, body: { id: approvalId, tool: { name: "lookup_page", setting: "off" } } },
    { path: toolsPath, body: { id: approvalId, tool: { name: "lookup_page", setting: null } } },
  ]);
  expect(log.errors).toEqual([]);
});

test("sends a connection policy only when it parses as a JSON object", async ({ page }) => {
  const log = await dashboard(page, true, false, {});
  const row = await saveForReview(page);
  const tools = row.getByRole("region", { name: "Tools", exact: true });
  await tools.getByText("Advanced", { exact: true }).click();
  const policy = tools.getByLabel("Connection policy (JSON)");
  await policy.fill('{"tools": [');
  await tools.getByRole("button", { name: "Save connection policy" }).click();
  await expect(
    tools.getByText("Enter the connection policy as a JSON object, or leave it empty."),
  ).toBeVisible();
  expect(log.writes).toHaveLength(2);
  const pinned = {
    tools: { search_docs: { arguments: [{ pointer: "/site", one_of: ["docs.example.test"] }] } },
  };
  await policy.fill(JSON.stringify(pinned));
  await tools.getByRole("button", { name: "Save connection policy" }).click();
  await expect(tools.getByText("Connection policy saved.")).toBeVisible();
  expect(log.writes[2]).toEqual({ path: toolsPath, body: { id: approvalId, policy: pinned } });
  expect(log.errors).toEqual([]);
});

test("a refused tool change shows the current tools again", async ({ page }) => {
  const log = await dashboard(page, true, false, { conflict: true });
  const row = await saveForReview(page);
  const tools = row.getByRole("region", { name: "Tools", exact: true });
  const lookup = tools.getByLabel("Use of lookup_page");
  await lookup.selectOption("off");
  await expect(tools.getByText("That change wasn’t saved.", { exact: false })).toBeVisible();
  await expect(lookup).toHaveValue("automatic");
  await lookup.selectOption("off");
  await expect(tools.getByText("lookup_page saved.")).toBeVisible();
  expect(log.errors).toEqual([]);
});

test("one switch shares a server with a channel from its own page", async ({ page }) => {
  const log = await dashboard(page, true, false, {});
  await saveForReview(page);
  await expect(page.getByRole("dialog")).toHaveCount(0);
  const use = page.getByRole("switch", { name: "Use in #engineering" });
  await expect(use).toBeEnabled();
  await expect(use).not.toBeChecked();
  await use.click();
  await expect(page.getByText(/#engineering can use /)).toBeVisible();
  await expect(use).toBeChecked();
  if (process.env.HOOT_MCP_PAGE_SHOT)
    await page.screenshot({ path: process.env.HOOT_MCP_PAGE_SHOT });
  await use.click();
  await expect(use).not.toBeChecked();
  const share = "/api/channels/C123/native-mcp";
  expect(log.writes.filter((entry) => entry.path === share).map((entry) => entry.body)).toEqual([
    { expected_scope_revision: 7, expected_grant: null, approval: approvalId },
    { expected_scope_revision: 7, expected_grant: grantId, approval: null },
  ]);
  await page.getByRole("button", { name: "← Connections" }).click();
  await expect(page.getByRole("heading", { name: "Connections", exact: true })).toBeVisible();
  await expect(page.locator("[data-connection^='mcp:']")).toBeFocused();
  expect(log.errors).toEqual([]);
});

test("a tool Hoot cannot use says so and has no setting", async ({ page }) => {
  const log = await dashboard(page, true, false, {});
  log.unusable.push("lookup_page");
  const row = await saveForReview(page);
  const tools = row.getByRole("region", { name: "Tools", exact: true });
  await expect(
    tools.getByText("Unavailable · Hoot can’t validate this tool’s inputs"),
  ).toBeVisible();
  await expect(tools.getByLabel("Use of lookup_page")).toHaveCount(0);
  await expect(tools.getByText("1 read · 0 write · 1 off")).toBeVisible();
  expect(log.errors).toEqual([]);
});

test("a tool with a reviewable schema starts off and an admin can enable it", async ({ page }) => {
  const log = await dashboard(page, true, false, {});
  const review = "f".repeat(64);
  log.reviews.lookup_page = review;
  const row = await saveForReview(page);
  const tools = row.getByRole("region", { name: "Tools", exact: true });
  const select = tools.getByLabel("Use of lookup_page");
  await expect(select).toHaveValue("off");
  await expect(tools.getByText("1 read · 0 write · 1 off")).toBeVisible();
  await select.selectOption("write");
  await expect(select).toHaveValue("write");
  await expect(tools.getByText("1 read · 1 write")).toBeVisible();
  expect(log.writes.at(-1)).toEqual({
    path: `${path}/${id}/tools`,
    body: { id: approvalId, tool: { name: "lookup_page", setting: "write", review } },
  });
  await select.selectOption("off");
  await expect(tools.getByText("1 read · 0 write · 1 off")).toBeVisible();
  expect(log.errors).toEqual([]);
});
