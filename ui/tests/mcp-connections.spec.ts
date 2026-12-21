import { expect, test, type Page } from "@playwright/test";
import { resolve } from "node:path";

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

async function dashboard(page: Page, available = true) {
  const errors: string[] = [];
  const writes: { path: string; body: unknown }[] = [];
  page.on("pageerror", (error) => errors.push(error.message));
  await page.route("**/*", async (route) => {
    const request = route.request();
    const { origin, pathname } = new URL(request.url());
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
          sentry: null,
          channel: "C123",
        },
      });
    if (pathname === "/api/apps/installs")
      return route.fulfill({ json: { installed: [], pending: [], workers: [] } });
    if (pathname === "/api/apps/setup")
      return route.fulfill({ json: { version: 1, connection: "shared", plugins: [] } });
    if (pathname === path && request.method() === "GET") {
      return available
        ? route.fulfill({ json: { connections: [] } })
        : route.fulfill({ status: 404, json: { error: "Unavailable" } });
    }
    if (
      request.method() === "POST" &&
      (pathname === path ||
        pathname === path + "/" + id + "/disconnect" ||
        pathname === path + "/" + id + "/discover")
    ) {
      writes.push({ path: pathname, body: request.postDataJSON() });
      expect.soft(request.headers()["x-csrf-token"]).toBe("fixture-csrf");
      if (pathname.endsWith("/discover"))
        return route.fulfill({
          json: {
            fingerprint: "a".repeat(64),
            tools: [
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
      if (pathname !== path) return route.fulfill({ json: { disconnected: true } });
      const { display_name, endpoint, auth } = request.postDataJSON();
      return route.fulfill({
        json: { connection: { id, revision: 1, display_name, endpoint, auth, status: "saved" } },
      });
    }
    errors.push("Unexpected request " + request.method() + " " + pathname);
    return route.abort();
  });
  await page.setViewportSize({ width: 1440, height: 985 });
  await page.goto("/?connections");
  await expect(page.getByRole("heading", { name: "Connections", level: 1 })).toBeVisible();
  return { errors, writes };
}

async function directory(page: Page) {
  await page.getByRole("button", { name: "Add connection", exact: true }).click();
  await page.getByRole("button", { name: "MCP server", exact: true }).click();
  return page.getByRole("dialog", { name: "Add MCP server" });
}

test("opens the Apps directory, reuses a starter, and saves without activating tools", async ({
  page,
}) => {
  const log = await dashboard(page);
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
  await expect(row.getByText("Saved, not tested")).toBeVisible();
  await expect(
    page.getByText("Saved server settings do not grant tools or channel access."),
  ).toBeVisible();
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
  ]);
  await row.getByRole("button", { name: "Discover tools", exact: true }).click();
  const preview = row.getByRole("region", { name: "Discovered tool preview" });
  await expect(preview.getByText("2 tools discovered")).toBeVisible();
  await expect(preview.getByText("Preview only")).toBeVisible();
  await expect(preview.getByText("Not available in channels yet.", { exact: false })).toBeVisible();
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
  await expect(page.getByText("MCP server disconnected.")).toBeVisible();
  await expect(row).toHaveCount(0);
  expect(log.writes[2]).toEqual({ path: path + "/" + id + "/disconnect", body: { revision: 1 } });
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
  ]);
  expect(log.errors).toEqual([]);
});
