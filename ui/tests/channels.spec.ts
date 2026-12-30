import { desktopViewport, expectPlainDashboard } from "./desktop-shell";
import { resolve } from "node:path";
import { expect, test as base } from "@playwright/test";

type Mode = "member" | "locked" | "unauthorized" | "admin";
type NativeMode = "off" | "available" | "stale" | "scope-changed" | "inactive";
const nativePath = "/api/channels/C123/native-mcp";
const nativeId = "ca86bd9b-839b-4ed6-941e-dab82e555001";
const approvalId = "ca86bd9b-839b-4ed6-941e-dab82e555002";
const savedGrant = "ca86bd9b-839b-4ed6-941e-dab82e555003";
const competingGrant = "ca86bd9b-839b-4ed6-941e-dab82e555004";
const oauthId = "ca86bd9b-839b-4ed6-941e-dab82e555005";
const blockedId = "ca86bd9b-839b-4ed6-941e-dab82e555006";
const blockedApproval = "ca86bd9b-839b-4ed6-941e-dab82e555007";
const outdatedId = "ca86bd9b-839b-4ed6-941e-dab82e555008";
const trackerId = "ca86bd9b-839b-4ed6-941e-dab82e555009";
const trackerApproval = "ca86bd9b-839b-4ed6-941e-dab82e555010";
const trackerGrant = "ca86bd9b-839b-4ed6-941e-dab82e555011";

const test = base.extend<{
  mode: Mode;
  writes: unknown[];
  initiallyBlockNetwork: boolean;
  unrestrictedWorkspace: boolean;
  nativeMode: NativeMode;
}>({
  mode: "member",
  initiallyBlockNetwork: [false, { option: true }],
  unrestrictedWorkspace: [false, { option: true }],
  nativeMode: ["off", { option: true }],
  writes: async ({ browserName }, use) => {
    void browserName;
    await use([]);
  },
  page: async (
    { page, baseURL, mode, writes, initiallyBlockNetwork, unrestrictedWorkspace, nativeMode },
    use,
  ) => {
    const origin = new URL(baseURL!).origin;
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    let currentMode: Mode = mode;
    let anonymous = false;
    let revision = 1;
    let instructions = "";
    let savedLocks: { mode: boolean; instructions: boolean } | undefined;
    let networkRevision = 1;
    const workspaceRevision = 7;
    let networkMode = initiallyBlockNetwork ? "block_all" : "inherit";
    let networkOrigins: string[] = [];
    const approvedOrigins = ["https://api.linear.app", "https://api.github.com"];
    const blockedOrigin = "https://metrics.example.com";
    type NativeGrant = { id: string; approval: string; connection: string };
    let nativeGrants: NativeGrant[] = [];
    let conflict = nativeMode === "stale" || nativeMode === "scope-changed";
    let nativeScope: number | null = nativeMode === "inactive" ? null : 12;
    let grants: Record<string, "disabled" | "read" | "write"> = {
      linear: "read",
      github: "read",
    };
    const detail = () => ({
      id: "C123",
      name: "engineering",
      active: nativeMode !== "inactive",
      mode: "mentions",
      sleep_after_seconds: 604800,
      last_engagement_at: "2026-12-16T10:00:00Z",
      behavior_revision: revision,
      locks: savedLocks ?? {
        mode: false,
        instructions: currentMode === "locked",
      },
      capabilities: {
        edit_mode: currentMode === "admin",
        edit_instructions: currentMode !== "locked",
        edit_locks: currentMode === "admin",
        manage_access: currentMode === "admin",
      },
      is_admin: currentMode === "admin",
      can_edit_mode: currentMode === "admin",
      can_manage_access: currentMode === "admin",
      instructions,
      workspace_guidance: { revision: 2, instructions: "Use the team runbook." },
    });
    await page.route("**/*", async (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname;
      if (url.origin !== origin) return route.abort();
      if (path === "/" || /^\/assets\/[\w-]+\.(js|css|png|woff2)$/.test(path)) {
        if (path === "/") {
          const forced = url.searchParams.get("test-mode");
          if (forced === "locked" || forced === "unauthorized" || forced === "admin")
            currentMode = forced;
          else if (forced === "member" || forced === "anonymous") currentMode = "member";
          if (forced === "anonymous") anonymous = true;
        }
        return route.fulfill({
          path: resolve(
            process.cwd(),
            path === "/"
              ? "../assets/index.html"
              : path === "/assets/app.js"
                ? "dist/app.js"
                : ".." + path,
          ),
        });
      }
      if (path === "/auth/slack") {
        anonymous = false;
        return route.fulfill({
          contentType: "text/html",
          body: '<meta http-equiv="refresh" content="0;url=/">',
        });
      }
      if (path === "/api/session")
        return route.fulfill({
          json: anonymous
            ? { role: "anonymous", team_id: "T1" }
            : {
                role: currentMode === "admin" ? "admin" : "denied",
                team: "Northstar",
                name: "Maya Chen",
                team_id: "T1",
                actor: "U2",
                admins: [],
                csrf: "test-csrf",
                slack_role: "Workspace member",
              },
        });
      if (path === "/api/workspace/usage" && route.request().method() === "GET")
        return route.fulfill({ json: { today: "2026-12-20", days: [] } });
      if (path === "/api/settings") {
        if (currentMode !== "admin") return route.abort();
        return route.fulfill({
          json: {
            revision: 7,
            active: true,
            channels: [
              { id: "C123", name: "engineering", active: true },
              { id: "C456", name: "ops", active: true },
            ],
            plugins: [
              {
                plugin: "linear",
                name: "Linear",
                revision: 2,
                connection: 3,
                oauth: false,
                writes: true,
                channels: grants.linear === "disabled" ? [] : ["C123"],
                write_channels: grants.linear === "write" ? ["C123"] : [],
              },
              {
                plugin: "github",
                name: "GitHub",
                revision: 2,
                connection: 4,
                oauth: true,
                writes: true,
                channels: grants.github === "disabled" ? [] : ["C123"],
                write_channels: grants.github === "write" ? ["C123"] : [],
              },
            ],
            openrouter: { model: "test/model", tools: true },
          },
        });
      }
      if (path === "/api/settings/pause-channel" && req.method() === "POST") {
        const body = req.postDataJSON();
        writes.push({ pause: body });
        if ((body as { revision: number }).revision !== 7)
          return route.fulfill({ status: 409, json: { error: "stale" } });
        return route.fulfill({ json: { revision: 8, active: true } });
      }
      if (path === "/api/settings/activate" && req.method() === "POST") {
        const body = req.postDataJSON() as {
          channel: string;
          plugin?: { id: string; access: "disabled" | "read" | "write" };
        };
        if (body.plugin) {
          writes.push({ grant: body });
          grants = { ...grants, [body.plugin.id]: body.plugin.access };
        } else writes.push({ resume: body });
        return route.fulfill({
          json: { revision: 8, active: true, channel: body.channel },
        });
      }
      if (path.startsWith("/api/channels/C123/network") && req.method() === "POST") {
        const body = req.postDataJSON() as {
          revision: number;
          workspace_revision?: number;
          mode: string;
          origins: string[];
        };
        const preview = path.endsWith("/preview");
        writes.push(preview ? { networkPreview: body } : { network: body });
        if (body.revision !== networkRevision || body.workspace_revision !== workspaceRevision)
          return route.fulfill({ status: 409, json: { error: "Rules changed." } });
        if (
          !unrestrictedWorkspace &&
          body.origins.some((origin) => !approvedOrigins.includes(origin))
        )
          return route.fulfill({ status: 400, json: { error: "Workspace destination denied." } });
        if (!preview) {
          networkRevision += 1;
          networkMode = body.mode;
          networkOrigins = body.origins;
        }
        return route.fulfill({
          json: {
            revision: networkRevision,
            workspace: { revision: workspaceRevision },
            affected_plugins: [{ name: "Linear" }],
            added_origins: body.origins,
            effective_origins:
              body.mode === "inherit"
                ? approvedOrigins
                : body.mode === "block_all"
                  ? []
                  : body.origins,
          },
        });
      }
      if (path === "/api/channels" && req.method() === "GET") {
        if (url.searchParams.get("slack")) {
          if (currentMode !== "admin")
            return route.fulfill({ status: 403, json: { error: "Dashboard access required." } });
          return route.fulfill({
            json: {
              channels: [
                { id: "C123", name: "engineering" },
                { id: "C789", name: "ops" },
              ],
            },
          });
        }
        const q = (url.searchParams.get("q") ?? "").toLowerCase();
        if (q === "more") {
          return route.fulfill({
            json:
              url.searchParams.get("cursor") === "1"
                ? {
                    channels: [{ ...detail() }, { ...detail(), id: "C456", name: "ops" }],
                    next_cursor: null,
                  }
                : { channels: [{ ...detail() }], next_cursor: "1" },
          });
        }
        const rows = q === "missing" ? [] : [{ ...detail() }];
        return route.fulfill({ json: { channels: rows, next_cursor: null } });
      }
      if (path === "/api/channel" && req.method() === "POST") {
        const body = req.postDataJSON() as { channel: string };
        writes.push({ verify: body });
        return route.fulfill({
          json:
            body.channel === "C789"
              ? { id: "C789", name: "ops" }
              : { id: "C123", name: "engineering" },
        });
      }
      if (path === "/api/channels/C789" && req.method() === "GET")
        return route.fulfill({ json: { ...detail(), id: "C789", name: "ops" } });
      if (path === "/api/channels/C456" && req.method() === "GET")
        return route.fulfill({ json: { ...detail(), id: "C456", name: "ops" } });
      if (path === "/api/channels/C123/artifacts/A1/image") return route.fulfill({ status: 204 });
      if (path === "/api/channels/C123" && req.method() === "GET") {
        if (currentMode === "unauthorized")
          return route.fulfill({ status: 403, json: { error: "Channel unavailable." } });
        return route.fulfill({ json: detail() });
      }
      if (path === "/api/channels/C123/behavior" && req.method() === "POST") {
        const body = req.postDataJSON() as {
          revision: number;
          mode?: string;
          instructions?: string;
          locks?: { mode?: boolean; instructions: boolean };
        };
        writes.push(body);
        if (body.locks) {
          savedLocks = { mode: false, ...body.locks };
          revision += 1;
        }
        if (body.mode) revision += 1;
        if (body.instructions !== undefined) {
          instructions = body.instructions;
          revision += 1;
        }
        return route.fulfill({ json: { ...detail(), mode: body.mode ?? "mentions" } });
      }
      if (path === nativePath) {
        if (nativeMode === "off")
          return route.fulfill({ status: 404, json: { error: "Unavailable" } });
        if (currentMode !== "admin")
          return route.fulfill({ status: 403, json: { error: "Administrator required." } });
        if (req.method() === "GET")
          return route.fulfill({ json: { scope_revision: nativeScope, grants: nativeGrants } });
        const body = req.postDataJSON();
        writes.push({ nativeMcp: body });
        expect.soft(req.headers()["x-csrf-token"]).toBe("test-csrf");
        if (conflict) {
          conflict = false;
          if (nativeMode === "scope-changed") nativeScope = (nativeScope ?? 12) + 1;
          else nativeGrants = [{ id: competingGrant, approval: approvalId, connection: nativeId }];
          return route.fulfill({ status: 409, json: { error: "Channel grant or scope changed." } });
        }
        // One grant per connection; a change names the grant it replaces.
        const replaced = nativeGrants.find((grant) => grant.id === body.expected_grant);
        if (
          body.expected_scope_revision !== nativeScope ||
          (body.expected_grant !== null && !replaced) ||
          nativeGrants.some(
            (grant) => grant.approval === body.approval && grant.id !== body.expected_grant,
          )
        )
          return route.fulfill({ status: 409, json: { error: "Channel grant or scope changed." } });
        nativeGrants = nativeGrants.filter((grant) => grant.id !== body.expected_grant);
        const tracker = body.approval === trackerApproval;
        const grant =
          body.approval === null
            ? null
            : {
                id: tracker ? trackerGrant : savedGrant,
                approval: body.approval,
                connection: tracker ? trackerId : nativeId,
              };
        if (grant) nativeGrants = [...nativeGrants, grant];
        return route.fulfill({
          json: { scope_revision: nativeScope, grant, grants: nativeGrants },
        });
      }
      if (nativeMode !== "off" && path === "/api/apps/mcp-connections") {
        return route.fulfill({
          json: {
            connections: [
              {
                id: nativeId,
                revision: 4,
                display_name: "Engineering docs",
                endpoint: "https://api.linear.app/mcp",
                auth: { kind: "headers", names: ["authorization"] },
                status: "saved",
              },
              {
                id: oauthId,
                revision: 4,
                display_name: "Private OAuth connection",
                endpoint: "https://api.linear.app/mcp",
                auth: { kind: "oauth_app" },
                status: "authorized",
              },
              {
                id: blockedId,
                revision: 4,
                display_name: "Restricted metrics",
                endpoint: blockedOrigin + "/mcp",
                auth: { kind: "none" },
                status: "saved",
              },
              {
                id: trackerId,
                revision: 4,
                display_name: "Issue tracker",
                endpoint: "https://api.linear.app/tracker/mcp",
                auth: { kind: "headers", names: ["authorization"] },
                status: "saved",
              },
              {
                id: outdatedId,
                revision: 4,
                display_name: "Unlisted server",
                endpoint: "https://api.linear.app/mcp",
                auth: { kind: "headers" },
                status: "saved",
              },
            ],
          },
        });
      }
      if (
        nativeMode !== "off" &&
        path.startsWith("/api/apps/mcp-connections/") &&
        path.endsWith("/tools")
      ) {
        expect.soft(path).not.toContain(oauthId);
        const id = path.split("/").at(-2);
        return route.fulfill({
          json: {
            list:
              id === outdatedId
                ? null
                : {
                    id:
                      id === blockedId
                        ? blockedApproval
                        : id === trackerId
                          ? trackerApproval
                          : approvalId,
                    revision: 4,
                    policy: { tools: {} },
                    tools: [
                      ["search", "read_only", "read"],
                      ["fetch", "read_only", "read"],
                      ["create", "none", "write"],
                      ["purge", "destructive", "off"],
                    ].map(([name, hint, access]) => ({
                      name,
                      hint,
                      access,
                      description: "",
                      usable: true,
                      setting: access === "off" ? "off" : null,
                    })),
                  },
          },
        });
      }
      if (path === "/api/channels/C456/access" || path === "/api/channels/C789/access")
        return route.fulfill({ json: { entries: [] } });
      if (path === "/api/channels/C123/access")
        return route.fulfill({
          json: {
            entries: Object.keys(grants).map((id) => ({
              plugin: id,
              name: id === "linear" ? "Linear" : "GitHub",
              icon: id === "linear" ? { path: "M4 4 L20 4 L4 20 Z", color: "#5E6AD2" } : null,
              connection: "shared",
              resource: { scope: "workspace" },
              operations: ["issue"],
              capabilities: ["read"],
              approval_required: grants[id] === "write",
              source: { label: "Approved for this channel", revision: 2 },
              freshness: "2026-12-16T10:00:00Z",
              status: grants[id] === "disabled" ? "excluded" : "approved",
            })),
            destinations: [
              ...approvedOrigins.map((origin, index) => ({
                origin,
                host: new URL(origin).hostname,
                port: 443,
                plugins: [{ name: index === 0 ? "Linear" : "GitHub" }],
                policy: {
                  allowed:
                    networkMode === "inherit" ||
                    (networkMode === "allowlist" && networkOrigins.includes(origin)),
                  denied_by: ["channel"],
                },
              })),
              {
                origin: blockedOrigin,
                host: "metrics.example.com",
                port: 443,
                plugins: [{ name: "Metrics" }],
                policy: { allowed: false, denied_by: ["workspace"] },
              },
            ].filter((destination) => currentMode === "admin" || destination.policy.allowed),
            links: [
              { host: "linear.app", port: 443, responsible_plugin: "linear", name: "Linear" },
            ],
            admin: currentMode === "admin",
            policy: {
              ownership: "approved_plugins",
              workspace: {
                restricted: !unrestrictedWorkspace,
                revision: workspaceRevision,
                origins: unrestrictedWorkspace ? [] : approvedOrigins,
              },
              channel: {
                mode: networkMode,
                restricted: networkMode !== "inherit",
                revision: networkRevision,
                origins: networkOrigins,
              },
              effective_origins: networkMode === "inherit" ? approvedOrigins : networkOrigins,
              available_origins: [...approvedOrigins, blockedOrigin],
            },
          },
        });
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
      if (path === "/api/channels/C123/scheduled")
        return route.fulfill({
          json:
            url.searchParams.get("cursor") === "s1"
              ? { items: [{ id: "SCH2", status: "second page" }], next_cursor: null }
              : {
                  items: [{ id: "SCH1", status: "first page" }],
                  next_cursor: "s1",
                },
        });
      if (path === "/api/channels/C123/triggers")
        return route.fulfill({
          json:
            url.searchParams.get("cursor") === "t1"
              ? { items: [{ id: "TR2", kind: "second watch" }], next_cursor: null }
              : { items: [{ id: "TR1", kind: "first watch" }], next_cursor: "t1" },
        });
      if (path === "/api/channels/C123/artifacts" || path === "/api/channels/C456/artifacts")
        return route.fulfill({ json: { items: [], next_cursor: null } });
      if (path === "/api/channels/C123/activity") {
        if (currentMode === "unauthorized")
          return route.fulfill({ status: 403, json: { error: "Channel unavailable." } });
        return route.fulfill({
          json: {
            groups: [
              {
                root: "100.000001",
                thread_link: "https://slack.com/archives/C123/p100000001",
                requests: [
                  {
                    id: "11111111-1111-1111-1111-111111111111",
                    status: "complete",
                    category: "mention",
                    actor: "U1",
                    started_at: "2026-12-16T10:00:00Z",
                    duration_ms: null,
                    reference: "R-ABC123",
                    action: { app: "linear", kind: "issues", outcome: "ok" },
                  },
                ],
              },
            ],
            next_cursor: null,
          },
        });
      }
      const history = /^\/api\/channels\/(C[A-Z0-9]+)\/memory-changes$/.exec(path);
      if (history) return route.fulfill({ json: { channel: history[1], changes: [] } });
      const document = /^\/api\/channels\/(C[A-Z0-9]+)\/memory-document$/.exec(path);
      if (document) {
        const wanted = document[1];
        const ops = wanted === "C456";
        return route.fulfill({
          json: {
            channel: wanted,
            channel_name: ops ? "ops" : "engineering",
            markdown: ops ? "## Ops runbook\n\nOps notes" : "## Checkout\n\nCheckout body",
            revision: 1,
            can_edit: false,
          },
        });
      }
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
      const channelSkills = /^\/api\/channels\/(C[A-Z0-9]+)\/skills$/.exec(path);
      if (channelSkills)
        return route.fulfill({
          json: { scope: "channel", channel: channelSkills[1], skills: [] },
        });
      const channelCi = /^\/api\/channels\/(C[A-Z0-9]+)\/ci-autofix$/.exec(path);
      if (channelCi)
        return route.fulfill({
          json: {
            channel: channelCi[1],
            enabled: false,
            open_as_draft: true,
            max_attempts: 2,
            revision: 0,
            webhook_configured: false,
          },
        });
      errors.push("Unexpected " + req.method() + " " + path);
      return route.abort();
    });
    await use(page);
    expect(errors).toEqual([]);
  },
});

test("member opens channel without settings, saves instructions and navigates tabs", async ({
  page,
  writes,
}) => {
  await page.goto("/?channels");
  await expect(page.getByRole("heading", { name: "Channels" })).toBeVisible();
  await page.getByRole("link", { name: /#engineering/ }).click();
  await expect(page).toHaveURL(/channel=C123&tab=general/);
  await expect(page.getByRole("heading", { name: "#engineering" })).toBeVisible();
  await page.getByLabel("Channel instructions").fill("😀");
  await expect(page.getByText("1 / 8,192 characters")).toBeVisible();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText("Changes saved.")).toBeVisible();
  expect(writes).toContainEqual({ revision: 1, instructions: "😀" });

  await page.getByRole("link", { name: "Tools & access" }).click();
  await expect(page.locator(".access-list").getByText("Linear", { exact: true })).toBeVisible();
  await expect(page.getByText("api.linear.app", { exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Memory" }).click();
  await expect(page.getByRole("heading", { name: "Checkout" })).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Channel", exact: true })).toHaveCount(0);
  await page.getByRole("link", { name: "Activity" }).click();
  await expect(page).toHaveURL(/tab=activity/);
  await expect(page.getByText("R-ABC123")).toBeVisible();
  await expect(page.getByText("Looked up issues")).toBeVisible();
  await page.getByRole("button", { name: "Artifacts" }).click();
  await expect(page.getByText("No delivered artifacts")).toBeVisible();
  await page.reload();
  await expect(page).toHaveURL(/tab=activity/);
  await expect(page.getByText("R-ABC123")).toBeVisible();
});

test("unsaved channel edits are guarded before leaving", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  const instructions = page.getByLabel("Channel instructions");
  await instructions.fill("A guarded draft");
  await page.getByRole("link", { name: "Browse channels" }).click();
  const dialog = page.getByRole("dialog", { name: "Discard unsaved changes?" });
  await expect(dialog).toBeVisible();
  await dialog.getByRole("button", { name: "Keep editing" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(instructions).toHaveValue("A guarded draft");
  await page.getByRole("link", { name: "Browse channels" }).click();
  await page.getByRole("dialog").getByRole("button", { name: "Discard and leave" }).click();
  await expect(page.getByRole("heading", { name: "Channels" })).toBeVisible();
  await expect(page).toHaveURL(/channels/);
});

test("shell search only lists destinations the member can visit", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  await expect(page.getByRole("button", { name: "Search" })).toBeVisible();
  await page.keyboard.press("Control+k");
  const search = page.getByRole("dialog", { name: "Search" });
  await expect(search).toBeVisible();
  const query = search.getByRole("searchbox");
  await query.fill("settings");
  await expect(search.getByRole("link")).toHaveCount(0);
  await query.fill("browse");
  await search.getByRole("link", { name: "Browse channels" }).click();
  await expect(search).toHaveCount(0);
  await expect(page).toHaveURL(/channels/);
});

test("channel title and tabs follow the breadcrumb with no decorative banner", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  await expect(page.getByRole("heading", { name: "#engineering" })).toBeVisible();
  await expect(page.locator(".shell-main .banner")).toHaveCount(0);
  const tabs = page.getByRole("navigation", { name: "Channel tabs" });
  await expect(tabs.getByRole("link")).toHaveText([
    "General",
    "Tools & access",
    "Automations",
    "Memory",
    "Activity",
  ]);
});

test("mobile navigation closes on Escape and restores focus", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.goto("/?channels");
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
    true,
  );
  const menu = page.getByRole("button", { name: "Menu" });
  await menu.focus();
  await page.keyboard.press("Enter");
  await expect(menu).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Escape");
  await expect(menu).toHaveAttribute("aria-expanded", "false");
  await expect(menu).toBeFocused();
});

test("locked instructions stay disabled for members", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general&test-mode=locked");
  await expect(page.getByLabel("Channel instructions")).toBeDisabled();
  await expect(page.getByText(/Channel instructions are locked by a Hoot admin/)).toBeVisible();
});

test("unauthorized deep link shows no channel data", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general&test-mode=unauthorized");
  await expect(page.getByRole("heading", { name: "Channel unavailable" })).toBeVisible();
  await expect(page.getByText("#engineering")).toHaveCount(0);
});

test("Slack login returns to selected channel tab", async ({ page }) => {
  await page.goto("/?channel=C123&tab=access&test-mode=anonymous");
  await page.getByRole("link", { name: "Sign in with Slack" }).click();
  await expect(page).toHaveURL(/channel=C123&tab=access/);
  await expect(page.getByRole("heading", { name: "Channel tools" })).toBeVisible();
});

test("unchanged channel form disables save and discard", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  const save = page.getByRole("button", { name: "Save changes" });
  const discard = page.getByRole("button", { name: "Discard" });
  await expect(save).toBeDisabled();
  await expect(discard).toBeDisabled();
  await page.getByLabel("Channel instructions").fill("A changed draft");
  await expect(save).toBeEnabled();
  await expect(discard).toBeEnabled();
});

test("discard restores the last successful snapshot", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  const instructions = page.getByLabel("Channel instructions");
  await instructions.fill("Unsaved draft");
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(instructions).toHaveValue("");
  await expect(page.getByRole("button", { name: "Save changes" })).toBeDisabled();
});

test("a failed channel save keeps the draft and announces the error", async ({ page }) => {
  await page.route("**/api/channels/C123/behavior", (route) =>
    route.fulfill({ status: 409, json: { error: "This channel changed elsewhere." } }),
  );
  await page.goto("/?channel=C123&tab=general");
  const instructions = page.getByLabel("Channel instructions");
  await instructions.fill("Keep this draft");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByRole("alert")).toContainText("This channel changed elsewhere.");
  await expect(instructions).toHaveValue("Keep this draft");
});

test("the unsaved dialog keeps focus and Escape returns it", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  await page.getByLabel("Channel instructions").fill("A guarded draft");
  const browse = page.getByRole("link", { name: "Browse channels" });
  await browse.click();
  const dialog = page.getByRole("dialog", { name: "Discard unsaved changes?" });
  const keep = dialog.getByRole("button", { name: "Keep editing" });
  const discard = dialog.getByRole("button", { name: "Discard and leave" });
  await expect(keep).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(discard).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(keep).toBeFocused();
  await page.keyboard.press("Shift+Tab");
  await expect(discard).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  await expect(browse).toBeFocused();
});

test("an admin previews scope and supported participation modes round-trip", async ({
  page,
  writes,
}) => {
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await page.getByLabel("Smart — sleeps after inactivity").check();
  await expect(page.getByText(/Before saving:/)).toContainText("sleep after 7 inactive days");
  for (const label of [
    "Smart — sleeps after inactivity",
    "Smart — always awake",
    "Every conversation",
    "Mentions",
  ]) {
    await page.getByLabel(label).check();
    await page.getByRole("button", { name: "Save changes" }).click();
    await expect(page.getByText("Changes saved.")).toBeVisible();
  }
  expect(writes).toEqual([
    { revision: 1, mode: "smart_sleeping" },
    { revision: 2, mode: "smart" },
    { revision: 3, mode: "every_conversation" },
    { revision: 4, mode: "mentions" },
  ]);
});

test("participation is read-only for a member while instructions still save", async ({
  page,
  writes,
}) => {
  await page.goto("/?channel=C123&tab=general");
  await expect(
    page.getByText("Only a Hoot admin can change how Hoot participates in this channel."),
  ).toBeVisible();
  for (const label of [
    "Mentions",
    "Smart — sleeps after inactivity",
    "Smart — always awake",
    "Every conversation",
  ]) {
    await expect(page.getByLabel(label)).toBeDisabled();
  }
  await expect(page.getByLabel("Mentions")).toBeChecked();
  await page.getByLabel("Channel instructions").fill("Keep answers short");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText("Changes saved.")).toBeVisible();
  expect(writes).toEqual([{ revision: 1, instructions: "Keep answers short" }]);
});

test("a member with locked instructions can change nothing on General", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general&test-mode=locked");
  await expect(page.getByLabel("Channel instructions")).toBeDisabled();
  await expect(page.getByLabel("Smart — always awake")).toBeDisabled();
  await expect(page.getByRole("button", { name: "Save changes" })).toBeDisabled();
});

test("an admin is not told participation is admin-only", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await expect(page.getByLabel("Smart — always awake")).toBeEnabled();
  await expect(page.getByText(/Only a Hoot admin can change how Hoot participates/)).toHaveCount(0);
});

test("pausing one channel leaves the others active and can resume it", async ({ page, writes }) => {
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await page.getByRole("button", { name: "Pause this channel" }).click();
  await expect(page.getByText(/Hoot paused in this channel/)).toBeVisible();
  expect(writes).toContainEqual({ pause: { channel: "C123", revision: 7 } });
  await page.getByRole("button", { name: "Resume this channel" }).click();
  await expect(page.getByText(/Hoot resumed in this channel/)).toBeVisible();
  expect(writes).toContainEqual({ resume: { channel: "C123", revision: 8 } });
});

test("a stale save keeps the draft and offers a reload", async ({ page }) => {
  await page.route("**/api/channels/C123/behavior", (route) =>
    route.fulfill({ status: 409, json: { error: "stale" } }),
  );
  await page.goto("/?channel=C123&tab=general");
  await page.getByLabel("Channel instructions").fill("Kept draft");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText(/changed elsewhere/)).toBeVisible();
  await expect(page.getByLabel("Channel instructions")).toHaveValue("Kept draft");
  await expect(page.getByRole("button", { name: "Reload latest revision" })).toBeVisible();
});

test("manage access opens the same channel", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await page.getByRole("button", { name: "Manage access for this channel" }).click();
  await expect(page).toHaveURL(/channel=C123&tab=access/);
  await expect(page.getByRole("heading", { name: "Channel tools" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Edit channel access" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Channel grants" })).toBeHidden();
  await expect(page.locator(".access-list").getByText("Linear", { exact: true })).toBeVisible();
});

test("an admin adds and activates a channel from the directory", async ({ page, writes }) => {
  await page.goto("/?channels&test-mode=admin");
  await page.getByRole("button", { name: "Add channel" }).click();
  await page.getByRole("combobox", { name: "Slack channel", exact: true }).selectOption("C789");
  await page.getByRole("button", { name: "Verify channel" }).click();
  await expect(page.getByText("#ops", { exact: true })).toBeVisible();
  await page.getByRole("button", { name: "Activate Hoot" }).click();
  await expect(page).toHaveURL(/channel=C789&tab=general/);
  expect(writes).toContainEqual({ verify: { channel: "C789" } });
  expect(writes).toContainEqual({ resume: { channel: "C789", revision: 7 } });
});

test("a member cannot add or enumerate channels", async ({ page }) => {
  const asked: string[] = [];
  page.on("request", (request) => {
    if (request.url().includes("slack=1")) asked.push(request.url());
  });
  await page.goto("/?channels");
  await expect(page.getByRole("heading", { name: "Channels" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Add channel" })).toHaveCount(0);
  expect(asked).toEqual([]);
});

test("search loads additional pages without duplicates", async ({ page }) => {
  await page.goto("/?channels");
  await page.getByLabel("Search channels").fill("more");
  await expect(page.getByRole("link", { name: /#engineering/ })).toHaveCount(1);
  await page.getByRole("button", { name: "More channels" }).click();
  await expect(page.getByRole("link", { name: /#ops/ })).toBeVisible();
  await expect(page.getByRole("link", { name: /#engineering/ })).toHaveCount(1);
});

test("an authenticated workspace root does not reopen a consumed channel address", async ({
  page,
}) => {
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await expect(page.getByRole("heading", { name: "#engineering" })).toBeVisible();
  await expect
    .poll(() => page.evaluate(() => sessionStorage.getItem("hoot-channel-destination")))
    .toBeNull();
  await page.goto("/");
  await expect(page.getByRole("heading", { name: "Workspace overview" })).toBeVisible();
  expect(new URL(page.url()).search).toBe("");
});

test("a new workspace is guided to connect a model before activation", async ({ page }) => {
  await page.route("**/api/settings", (route) =>
    route.fulfill({
      json: { revision: 3, active: false, channels: [], openrouter: null },
    }),
  );
  await page.goto("/?channels&test-mode=admin");
  await page.getByRole("button", { name: "Add channel" }).click();
  await expect(page.getByRole("button", { name: "Connect a model" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Activate Hoot" })).toBeDisabled();
});

test("changing one grant preserves the other connections", async ({ page, writes }) => {
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  await page.getByRole("button", { name: "Edit channel access" }).click();
  const linear = page.getByRole("group", { name: "Linear channel access" });
  await expect(linear.getByRole("radio", { name: "Read only" })).toBeChecked();
  await linear.getByRole("radio", { name: "Read and write" }).check();
  await page.getByRole("button", { name: "Preview access change" }).click();
  await expect(page.getByText(/changes only this connection/)).toBeVisible();
  await page.getByRole("button", { name: "Confirm access change" }).click();
  await expect(page.getByText("Channel access updated.")).toBeVisible();
  expect(writes).toContainEqual({
    grant: {
      revision: 7,
      channel: "C123",
      plugin: { id: "linear", revision: 2, connection: 3, access: "write" },
    },
  });
  await expect(linear.getByRole("radio", { name: "Read and write" })).toBeChecked();
  await expect(
    page
      .getByRole("group", { name: "GitHub channel access" })
      .getByRole("radio", { name: "Read only" }),
  ).toBeChecked();
});

test("a write upgrade requiring OAuth stops for authorization", async ({ page }) => {
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  await page.getByRole("button", { name: "Edit channel access" }).click();
  await page
    .getByRole("group", { name: "GitHub channel access" })
    .getByRole("radio", { name: "Read and write" })
    .check();
  await page.getByRole("button", { name: "Preview access change" }).click();
  await expect(page.getByRole("button", { name: "Authorize writes in Apps" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Confirm access change" })).toBeDisabled();
});

test("a rejected grant review makes no mutation", async ({ page, writes }) => {
  await page.route("**/api/settings/activate", (route) =>
    route.fulfill({ status: 409, json: { error: "Access changed elsewhere." } }),
  );
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  await page.getByRole("button", { name: "Edit channel access" }).click();
  await page
    .getByRole("group", { name: "Linear channel access" })
    .getByRole("radio", { name: "Read and write" })
    .check();
  await page.getByRole("button", { name: "Preview access change" }).click();
  await page.getByRole("button", { name: "Confirm access change" }).click();
  await expect(page.getByRole("alert")).toContainText("Channel access changed elsewhere.");
  expect(
    writes.filter((write) => !!write && typeof write === "object" && "grant" in write),
  ).toEqual([]);
});

test("a member sees grant readouts without an editor", async ({ page }) => {
  await page.goto("/?channel=C123&tab=access");
  await expect(page.locator(".access-list").getByText("Linear", { exact: true })).toBeVisible();
  await expect(page.getByRole("group", { name: /channel access/ })).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Channel grants" })).toHaveCount(0);
});

test.describe("unrestricted workspace", () => {
  test.use({ unrestrictedWorkspace: true });
  test("channel network accepts an exact domain before an app is configured", async ({
    page,
    writes,
  }) => {
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const rules = page.getByRole("region", { name: "Network policy" });
    await rules.getByRole("radio", { name: /Only selected destinations/ }).check();
    await rules.getByLabel("HTTPS domain").fill("New.example.com");
    await rules.getByRole("button", { name: "Add domain" }).click();
    await rules.getByRole("button", { name: "Review changes" }).click();
    await expect(rules.getByText("Allow only new.example.com")).toBeVisible();
    await rules.getByRole("button", { name: "Save network rules" }).click();
    await expect(page.getByText("Channel network rules saved.")).toBeVisible();
    expect(writes).toContainEqual({
      network: {
        revision: 1,
        workspace_revision: 7,
        mode: "allowlist",
        origins: ["https://new.example.com"],
      },
    });
  });
});

test("channel network rules can be added, removed, reviewed and saved", async ({
  page,
  writes,
}) => {
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const rules = page.getByRole("region", { name: "Network policy" });
  await expect(
    rules.getByText("Current rules: Use workspace defaults", { exact: true }),
  ).toBeVisible();
  await expect(rules.getByRole("radio", { name: /Use workspace defaults/ })).toBeChecked();
  await expect(rules.getByRole("region", { name: "Current app destinations" })).toBeVisible();
  await expect(
    page.getByRole("region", { name: "Tools and access" }).locator("details, select"),
  ).toHaveCount(0);
  await rules.getByRole("radio", { name: /Only selected destinations/ }).check();
  const preview = rules.getByRole("button", { name: "Review changes" });
  await expect(preview).toBeDisabled();
  const picker = rules.getByRole("region", { name: "Choose channel destinations" });
  await expect(picker.getByRole("button", { name: /metrics.example.com/ })).toHaveCount(0);
  await picker.getByLabel("HTTPS domain").fill("metrics.example.com");
  await picker.getByRole("button", { name: "Add domain" }).click();
  await expect(picker.getByRole("alert")).toContainText("workspace network settings first");
  await expect(preview).toBeDisabled();
  await picker.getByLabel("Filter destinations").fill("linear");
  await expect(picker.getByRole("button", { name: "Add api.github.com" })).toHaveCount(0);
  await picker.getByRole("button", { name: "Add api.linear.app" }).click();
  await picker.getByRole("button", { name: "Remove api.linear.app" }).click();
  await expect(preview).toBeDisabled();
  await picker.getByRole("button", { name: "Add api.linear.app" }).click();
  await preview.click();
  await expect(rules.getByText("Review channel network rules")).toBeVisible();
  await expect(rules.getByText("Apps affected: Linear.")).toBeVisible();
  const payload = {
    revision: 1,
    workspace_revision: 7,
    mode: "allowlist",
    origins: ["https://api.linear.app"],
  };
  expect(writes).toContainEqual({ networkPreview: payload });
  expect(writes).not.toContainEqual({ network: payload });
  await rules.getByRole("button", { name: "Save network rules" }).click();
  await expect(page.getByText("Channel network rules saved.")).toBeVisible();
  await expect(
    rules.getByText("Current rules: Only selected destinations", { exact: true }),
  ).toBeVisible();
  expect(writes).toContainEqual({ network: payload });
});

test("block all is explicit, can be undone, and never grants a workspace-blocked destination", async ({
  page,
  writes,
}) => {
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const rules = page.getByRole("region", { name: "Network policy" });
  await rules.getByRole("radio", { name: /Block all requests/ }).check();
  await rules.getByRole("button", { name: "Review changes" }).click();
  await rules.getByRole("button", { name: "Save network rules" }).click();
  await expect(rules.getByText("Current rules: Block all requests", { exact: true })).toBeVisible();
  await expect(rules.getByText("0 allowed · 3 blocked")).toBeVisible();
  expect(writes).toContainEqual({
    network: { revision: 1, workspace_revision: 7, mode: "block_all", origins: [] },
  });
  await rules.getByRole("radio", { name: /Use workspace defaults/ }).check();
  await rules.getByRole("button", { name: "Review changes" }).click();
  await rules.getByRole("button", { name: "Save network rules" }).click();
  await expect(
    rules.getByText("Current rules: Use workspace defaults", { exact: true }),
  ).toBeVisible();
  await expect(rules.getByText("Blocked by workspace")).toBeVisible();
  expect(writes).toContainEqual({
    network: { revision: 2, workspace_revision: 7, mode: "inherit", origins: [] },
  });
});

test("network conflict cannot save without refreshing the current workspace rules", async ({
  page,
}) => {
  await page.route("**/api/channels/C123/network", (route) =>
    route.fulfill({ status: 409, json: { error: "Workspace rules changed." } }),
  );
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const rules = page.getByRole("region", { name: "Network policy" });
  await rules.getByRole("radio", { name: /Block all requests/ }).check();
  await rules.getByRole("button", { name: "Review changes" }).click();
  await rules.getByRole("button", { name: "Save network rules" }).click();
  await expect(rules.getByRole("alert")).toContainText("These rules changed elsewhere");
  await expect(rules.getByRole("button", { name: "Review changes" })).toBeDisabled();
  await rules.getByRole("button", { name: "Reload rules" }).click();
  await expect(rules.getByRole("group", { name: "Channel network mode" })).toBeVisible();
  await expect(
    rules.getByText("Current rules: Use workspace defaults", { exact: true }),
  ).toBeVisible();
});

test("members see branded app permissions and cannot edit channel network rules", async ({
  page,
}) => {
  await page.goto("/?channel=C123&tab=access");
  const apps = page.getByRole("region", { name: "App permissions" });
  await expect(apps.getByRole("button", { name: "Edit channel access" })).toHaveCount(0);
  const linear = apps.getByRole("listitem").filter({ hasText: "Linear" });
  await expect(linear).toContainText("Read only");
  await expect(linear.locator('svg path[fill="#5E6AD2"]')).toHaveCount(1);
  await expect(apps).not.toContainText(/shared|revision|2026|\{"scope"/i);
  const rules = page.getByRole("region", { name: "Network policy" });
  await expect(rules.getByRole("group", { name: "Channel network mode" })).toHaveCount(0);
});

test.describe("a channel that blocks all app requests", () => {
  test.use({ initiallyBlockNetwork: true });

  test("members see why network destinations are hidden even with an app connected", async ({
    page,
    writes,
  }) => {
    await page.goto("/?channel=C123&tab=access");
    const apps = page.getByRole("region", { name: "App permissions" });
    await expect(apps.getByRole("listitem").filter({ hasText: "Linear" })).toContainText(
      "Read only",
    );
    const rules = page.getByRole("region", { name: "Network policy" });
    const destinations = rules.getByRole("region", { name: "Current app destinations" });
    await expect(destinations).toContainText(
      "This channel’s network rules block all app requests.",
    );
    await expect(destinations).not.toContainText(/no apps|api\.linear\.app/);
    await expect(rules.getByRole("group", { name: "Channel network mode" })).toHaveCount(0);
    expect(writes).toEqual([]);
  });
});

test("a legacy triggers link selects event watches", async ({ page }) => {
  await page.goto("/?channel=C123&tab=triggers");
  await expect(page.getByRole("button", { name: "Event watches" })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
  await expect(page.getByText("first watch")).toBeVisible();
  await expect(page.getByText("first page")).toBeHidden();
});

test("schedules and watches retain independent cursors", async ({ page }) => {
  await page.goto("/?channel=C123&tab=automations");
  const schedules = page.locator('section[aria-label="Scheduled tasks"]');
  const watches = page.locator('section[aria-label="Triggers"]');
  await expect(schedules.getByText("first page")).toBeVisible();
  await schedules.getByRole("button", { name: "Next page" }).click();
  await expect(schedules.getByText("second page")).toBeVisible();
  await page.getByRole("button", { name: "Event watches" }).click();
  await expect(watches.getByText("first watch")).toBeVisible();
  await watches.getByRole("button", { name: "Next page" }).click();
  await expect(watches.getByText("second watch")).toBeVisible();
  await page.getByRole("button", { name: "Schedules" }).click();
  await expect(schedules.getByText("second page")).toBeVisible();
});

test("artifact details stay in the selected channel", async ({ page }) => {
  await page.route("**/api/channels/C123/artifacts", (route) =>
    route.fulfill({
      json: { items: [{ id: "A1", version_id: "V1", title: "Chart" }], next_cursor: null },
    }),
  );
  await page.goto("/?channel=C123&tab=artifacts");
  await expect(page.getByRole("img", { name: "Chart" })).toHaveAttribute(
    "src",
    "/api/channels/C123/artifacts/A1/image",
  );
});

test("an admin opens a debug transcript on demand", async ({ page }) => {
  let requests = 0;
  const path = "**/api/channels/C123/activity";
  await page.route(path, (route) =>
    route.fulfill({
      json: {
        admin: true,
        groups: [
          {
            root: "100.000001",
            requests: [
              { id: "one", reference: "first", transcript: true },
              { id: "two", reference: "second", transcript: false },
            ],
          },
        ],
      },
    }),
  );
  await page.route(path + "/one/transcript", (route) => {
    requests++;
    return route.fulfill({
      json: {
        question: "Find my issue",
        answer: "<img src=x> No issue found.",
        tools: [{ tool: "ListIssues", outcome: "unavailable", error: "timeout" }],
        error: "tool_budget",
      },
    });
  });
  await page.goto("/?channel=C123&tab=activity&test-mode=admin");
  const view = page.getByRole("button", { name: "View transcript" });
  await expect(view).toHaveCount(1);
  expect(requests).toBe(0);
  await view.click();
  const transcript = page.getByRole("region", { name: "Debug transcript" });
  await expect(transcript).toContainText("Find my issue");
  await expect(transcript).toContainText("ListIssues");
  await expect(transcript).toContainText("timeout");
  await expect(transcript).toContainText("tool_budget");
  await expect(transcript).toContainText("<img src=x> No issue found.");
  await expect(transcript.locator("img")).toHaveCount(0);
  await page.getByRole("button", { name: "Hide transcript" }).click();
  await expect(transcript).toHaveCount(0);
  expect(requests).toBe(1);
});

test("a missing history capability has an explanatory state", async ({ page }) => {
  await page.route("**/api/channels/C123/activity", (route) =>
    route.fulfill({ status: 404, json: { error: "Not found." } }),
  );
  await page.goto("/?channel=C123&tab=activity");
  await expect(page.getByText(/History is not available for this channel/)).toBeVisible();
});

test("changing channels discards in-flight results", async ({ page }) => {
  await page.route("**/api/channels/C456/activity", async (route) => {
    await new Promise((resolve) => setTimeout(resolve, 800));
    await route
      .fulfill({ json: { groups: [{ root: "C456-SECRET", requests: [] }], next_cursor: null } })
      .catch(() => {});
  });
  await page.goto("/?channel=C456&tab=general&test-mode=admin");
  await expect(page.getByRole("heading", { name: "#ops" })).toBeVisible();
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await page.getByRole("link", { name: "#ops" }).click();
  await page.getByRole("link", { name: "Activity", exact: true }).click();
  await page.getByRole("link", { name: "#engineering" }).click();
  await page.waitForTimeout(1500);
  await expect(page.getByText("C456-SECRET")).toHaveCount(0);
});

test("channel memory never mixes channels or personal records", async ({ page }) => {
  await page.goto("/?channel=C123&tab=memory");
  await expect(page.getByRole("heading", { name: "Checkout" })).toBeVisible();
  await expect(page.getByText("Personal secret")).toHaveCount(0);
});

test("memory deep links restore the channel document", async ({ page }) => {
  await page.goto("/?channel=C123&tab=memory");
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toContainText("Checkout body");
  await page.reload();
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toContainText("Checkout body");
});

test("switching channel resets memory queries and details", async ({ page }) => {
  await page.goto("/?channel=C456&tab=memory");
  await expect(page.getByRole("heading", { name: "Ops runbook" })).toBeVisible();
  await page.goto("/?channel=C123&tab=memory");
  await expect(page.getByRole("heading", { name: "Checkout" })).toBeVisible();
  await page.getByRole("link", { name: "#ops" }).click();
  await page.getByRole("link", { name: "Memory" }).click();
  await expect(page.getByRole("heading", { name: "Ops runbook" })).toBeVisible();
  await expect(page.getByRole("heading", { name: "Checkout" })).toHaveCount(0);
});

test("legacy channel tabs refresh safely", async ({ page }) => {
  const routes: [string, RegExp][] = [
    ["/?channel=C123&tab=scheduled", /first page/],
    ["/?channel=C123&tab=triggers", /first watch/],
    ["/?channel=C123&tab=artifacts", /No delivered artifacts/],
    ["/?channel=C123&tab=activity", /R-ABC123/],
  ];
  for (const [url, text] of routes) {
    await page.goto(url);
    await expect(page.getByText(text).first()).toBeVisible();
  }
});

test("desktop shell stays plain across the channel directory and every channel tab", async ({
  page,
}) => {
  await page.setViewportSize(desktopViewport);
  const privateRequests: string[] = [];
  page.on("request", (request) => {
    const pathname = new URL(request.url()).pathname;
    if (pathname.startsWith("/api/settings") || pathname.startsWith("/api/apps/"))
      privateRequests.push(pathname);
  });
  await page.goto("/?channels");
  await expect(page.getByRole("heading", { name: "Channels", exact: true })).toBeVisible();
  await expectPlainDashboard(page);
  await page.getByRole("link", { name: /#engineering/ }).click();
  await expect(page.getByRole("heading", { name: "#engineering" })).toBeVisible();
  const tabs = page.getByRole("navigation", { name: "Channel tabs" });
  for (const [label, slug] of [
    ["General", "general"],
    ["Tools & access", "access"],
    ["Automations", "automations"],
    ["Memory", "memory"],
    ["Activity", "activity"],
  ] as const) {
    const link = tabs.getByRole("link", { name: label, exact: true });
    await link.click();
    await expect(page).toHaveURL(new RegExp("tab=" + slug));
    await expect(link).toHaveAttribute("aria-current", "page");
    await expectPlainDashboard(page);
  }
  const navigation = page.getByRole("navigation", { name: "Primary" });
  await expect(navigation.getByRole("link", { name: "Settings", exact: true })).toHaveCount(0);
  await expect(navigation.getByRole("link", { name: "Connections", exact: true })).toHaveCount(0);
  await navigation.getByRole("link", { name: "Browse channels" }).click();
  await expect(page.getByRole("heading", { name: "Channels", exact: true })).toBeVisible();
  expect(privateRequests).toEqual([]);
});

test("General connected apps use published branding and a monogram fallback", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  const linear = page.locator(".mock-general-apps li").filter({ hasText: "Linear" });
  await expect(linear.locator(".mock-app-icon svg path")).toHaveAttribute("fill", "#5E6AD2");
  await expect(linear.getByText("Read only")).toBeVisible();
  const github = page.locator(".mock-general-apps li").filter({ hasText: "GitHub" });
  await expect(github.locator(".mock-app-icon")).toHaveText("G");
});

test("channel general shows workspace guidance, member locks and channel information without disclosure", async ({
  page,
  writes,
}) => {
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  await expect(page.getByRole("heading", { name: "Workspace guidance" })).toBeVisible();
  await expect(page.getByText("Use the team runbook.")).toBeVisible();
  const info = page.getByRole("region", { name: "Channel information" });
  await expect(info.getByText("C123", { exact: true })).toBeVisible();
  await expect(info.getByText("Last engagement")).toBeVisible();
  await expect(info.getByRole("button", { name: "Copy channel ID" })).toBeVisible();
  await expect(page.locator("details, summary")).toHaveCount(0);
  // Participation is always admin-only, so there is no separate lock to set.
  await expect(page.getByRole("checkbox", { name: "Lock participation for members" })).toHaveCount(
    0,
  );
  await page.getByRole("checkbox", { name: "Lock channel instructions for members" }).check();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText("Changes saved.")).toBeVisible();
  expect(writes).toEqual([{ revision: 1, locks: { instructions: true } }]);
});

test("channel members see reference information without admin lock controls", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  await expect(page.getByRole("heading", { name: "Workspace guidance" })).toBeVisible();
  await expect(page.getByRole("region", { name: "Channel information" })).toBeVisible();
  await expect(page.getByRole("checkbox", { name: /Lock .* for members/ })).toHaveCount(0);
});

test.describe("native MCP channel grants", () => {
  test.use({ nativeMode: "available" });
  test("links to Connections when no shareable server has loaded its tools", async ({ page }) => {
    await page.route("**/api/apps/setup", (route) =>
      route.fulfill({ json: { version: 1, connection: "shared", plugins: [] } }),
    );
    await page.route("**/api/apps/installs", (route) =>
      route.fulfill({ json: { installed: [], pending: [], workers: [] } }),
    );
    await page.route("**/api/apps/mcp-connections/*/tools", (route) =>
      route.fulfill({ json: { list: null } }),
    );
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const native = page.getByRole("region", { name: "Hosted MCP servers" });
    const connections = native.getByRole("button", { name: "Open Connections" });
    await expect(connections).toBeVisible();
    await expect(native.getByRole("radio")).toHaveCount(0);
    await connections.click();
    await expect(page).toHaveURL(/\?connections/);
    await expect(page.locator("h1")).toHaveText("Connections");
  });

  test("shares one server and removes it without editing network rules", async ({
    page,
    writes,
  }) => {
    await page.setViewportSize(desktopViewport);
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const rules = page.getByRole("region", { name: "Network policy" });
    const native = page.getByRole("region", { name: "Hosted MCP servers" });
    await expect(rules).toBeVisible();
    const choice = native.getByRole("radio", { name: /Engineering docs/ });
    await expect(choice).not.toBeChecked();
    const blocked = native.getByRole("radio", { name: /Restricted metrics/ });
    await expect(blocked).toBeDisabled();
    await expect(
      native.getByText("Blocked by workspace network rules", { exact: true }),
    ).toBeVisible();
    await expect(native.getByText(/2 read · 1 write/).first()).toBeVisible();
    await expect(native.getByText("Private OAuth connection")).toHaveCount(0);
    await expect(native.getByText("Unlisted server")).toHaveCount(0);
    const enable = native.getByRole("button", { name: "Share with this channel" });
    await expect(enable).toBeDisabled();
    await choice.check();
    expect(writes).not.toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: null, approval: approvalId },
    });
    if (process.env.HOOT_NATIVE_MCP_CHANNEL_CHOOSE_SHOT) {
      await native.scrollIntoViewIfNeeded();
      await page.screenshot({ path: process.env.HOOT_NATIVE_MCP_CHANNEL_CHOOSE_SHOT });
    }
    await enable.click();
    await expect(native.getByText("Shared", { exact: true })).toBeVisible();
    await expect(
      native.getByText("Permitted by current network rules", { exact: true }),
    ).toBeVisible();
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: null, approval: approvalId },
    });
    if (process.env.HOOT_NATIVE_MCP_CHANNEL_CONFIGURED_SHOT) {
      await native.scrollIntoViewIfNeeded();
      await page.screenshot({ path: process.env.HOOT_NATIVE_MCP_CHANNEL_CONFIGURED_SHOT });
    }
    await native.getByRole("button", { name: "Remove Engineering docs from this channel" }).click();
    await expect(native.getByText("None shared", { exact: true })).toBeVisible();
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: savedGrant, approval: null },
    });
    expect(
      writes.some((entry) => typeof entry === "object" && entry !== null && "network" in entry),
    ).toBe(false);
  });

  test("shares two servers and removing one keeps the other", async ({ page, writes }) => {
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const native = page.getByRole("region", { name: "Hosted MCP servers" });
    const enable = native.getByRole("button", { name: "Share with this channel" });
    await native.getByRole("radio", { name: /Engineering docs/ }).check();
    await enable.click();
    await expect(native.getByText("Shared", { exact: true })).toBeVisible();
    // A shared server leaves the list of choices; the other stays available.
    await expect(native.getByRole("radio", { name: /Engineering docs/ })).toHaveCount(0);
    await native.getByRole("radio", { name: /Issue tracker/ }).check();
    await enable.click();
    await expect(
      native.getByRole("button", { name: "Remove Engineering docs from this channel" }),
    ).toBeVisible();
    await expect(
      native.getByRole("button", { name: "Remove Issue tracker from this channel" }),
    ).toBeVisible();
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: null, approval: trackerApproval },
    });
    await native.getByRole("button", { name: "Remove Engineering docs from this channel" }).click();
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: savedGrant, approval: null },
    });
    await expect(
      native.getByRole("button", { name: "Remove Issue tracker from this channel" }),
    ).toBeVisible();
    await expect(
      native.getByRole("button", { name: "Remove Engineering docs from this channel" }),
    ).toHaveCount(0);
    await expect(native.getByText("Shared", { exact: true })).toBeVisible();
    await expect(native.getByRole("radio", { name: /Engineering docs/ })).toBeVisible();
  });

  test("a channel member does not load the administrator's native MCP inventory", async ({
    page,
  }) => {
    const requests: string[] = [];
    page.on("request", (request) => {
      const pathname = new URL(request.url()).pathname;
      if (pathname.includes("/native-mcp") || pathname.startsWith("/api/apps/mcp-connections"))
        requests.push(pathname);
    });
    await page.goto("/?channel=C123&tab=access&test-mode=member");
    await expect(page.getByRole("region", { name: "Tools and access" })).toBeVisible();
    await expect(page.getByRole("region", { name: "Hosted MCP servers" })).toHaveCount(0);
    expect(requests).toEqual([]);
  });
});

test.describe("stale native MCP channel grants", () => {
  test.use({ nativeMode: "stale" });
  test("refreshes a stale grant before allowing a new write", async ({ page, writes }) => {
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const native = page.getByRole("region", { name: "Hosted MCP servers" });
    await native.getByRole("radio", { name: /Engineering docs/ }).check();
    await native.getByRole("button", { name: "Share with this channel" }).click();
    await expect(native.getByRole("alert")).toContainText("changed elsewhere");
    await expect(native.getByText("Access not verified", { exact: true })).toBeVisible();
    await expect(native.getByRole("button", { name: "Share with this channel" })).toHaveCount(0);
    await native.getByRole("button", { name: "Refresh MCP access" }).click();
    await expect(native.getByText("Shared", { exact: true })).toBeVisible();
    await native.getByRole("button", { name: "Remove Engineering docs from this channel" }).click();
    await expect(native.getByText("None shared", { exact: true })).toBeVisible();
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: competingGrant, approval: null },
    });
  });
});

test.describe("native MCP channel scope changes", () => {
  test.use({ nativeMode: "scope-changed" });
  test("an empty scope cannot grant reads in a different empty scope without refresh", async ({
    page,
    writes,
  }) => {
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const native = page.getByRole("region", { name: "Hosted MCP servers" });
    const choice = native.getByRole("radio", { name: /Engineering docs/ });
    const enable = native.getByRole("button", { name: "Share with this channel" });
    await choice.check();
    await enable.click();
    await expect(native.getByRole("alert")).toContainText("changed elsewhere");
    await expect(native.getByText("Access not verified", { exact: true })).toBeVisible();
    await expect(enable).toHaveCount(0);
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 12, expected_grant: null, approval: approvalId },
    });
    await native.getByRole("button", { name: "Refresh MCP access" }).click();
    await expect(native.getByText("None shared", { exact: true })).toBeVisible();
    await expect(choice).not.toBeChecked();
    await expect(enable).toBeDisabled();
    await choice.check();
    await enable.click();
    await expect(native.getByText("Shared", { exact: true })).toBeVisible();
    expect(writes).toContainEqual({
      nativeMcp: { expected_scope_revision: 13, expected_grant: null, approval: approvalId },
    });
  });
});

test.describe("inactive native MCP channel", () => {
  test.use({ nativeMode: "inactive" });
  test("does not offer native reads or load the catalog when the channel scope is absent", async ({
    page,
  }) => {
    const catalog: string[] = [];
    page.on("request", (request) => {
      const pathname = new URL(request.url()).pathname;
      if (pathname.startsWith("/api/apps/mcp-connections")) catalog.push(pathname);
    });
    await page.goto("/?channel=C123&tab=access&test-mode=admin");
    const native = page.getByRole("region", { name: "Hosted MCP servers" });
    await expect(native.getByText("Channel inactive", { exact: true })).toBeVisible();
    await expect(
      native.getByText("Activate this channel before sharing an MCP server."),
    ).toBeVisible();
    await expect(native.getByRole("button", { name: "Share with this channel" })).toHaveCount(0);
    expect(catalog).toEqual([]);
  });
});

test("retired quick checks and mockups switches are never shown", async ({ page }) => {
  // An older server or a cached response may still name both switches.
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({
      json: {
        entries: [],
        admin: true,
        quick_checks: { enabled: true, revision: 4, available: true },
        mockups: { enabled: true, revision: 4, available: true },
        image_generation: { enabled: false, revision: 4, available: true },
      },
    }),
  );
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  await expect(page.getByRole("region", { name: "Image generation" })).toBeVisible();
  for (const name of ["Quick checks", "Mockups"]) {
    await expect(page.getByRole("region", { name, exact: true })).toHaveCount(0);
  }
  await expect(page.getByText("Allow quick checks in this channel")).toHaveCount(0);
  await expect(page.getByText("Allow mockups in this channel")).toHaveCount(0);
});

test("an admin turns image generation on for one channel", async ({ page }) => {
  let state = { enabled: false, revision: 4, available: true };
  const saves: unknown[] = [];
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({ json: { entries: [], admin: true, image_generation: state } }),
  );
  await page.route("**/api/channels/C123/image-generation", (route) => {
    const body = route.request().postDataJSON() as { revision: number; enabled: boolean };
    saves.push(body);
    if (body.revision !== state.revision)
      return route.fulfill({
        status: 409,
        json: { error: "Image generation changed. Reload and try again." },
      });
    state = { ...state, enabled: body.enabled, revision: state.revision + 1 };
    return route.fulfill({ json: state });
  });
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const images = page.getByRole("region", { name: "Image generation" });
  await expect(images.getByText("Off", { exact: true })).toBeVisible();
  await expect(images.getByText("Each picture is a paid request")).toBeVisible();
  const allow = images.getByRole("checkbox", { name: "Allow image generation in this channel" });
  await expect(allow).not.toBeChecked();
  await expect(images.getByRole("button", { name: "Save image generation" })).toBeDisabled();
  await allow.check();
  await images.getByRole("button", { name: "Save image generation" }).click();
  await expect(page.getByText("Image generation is on for this channel.")).toBeVisible();
  expect(saves).toEqual([{ revision: 4, enabled: true }]);
  await expect(images.getByText("On", { exact: true })).toBeVisible();
  await expect(allow).toBeChecked();

  // A change made elsewhere is reported and nothing is overwritten.
  state = { ...state, revision: 9 };
  await allow.uncheck();
  await images.getByRole("button", { name: "Save image generation" }).click();
  await expect(images.getByRole("alert")).toContainText("Image generation changed.");
  expect(state.enabled).toBe(true);
});

test("a member sees the image generation state without a switch", async ({ page }) => {
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({
      json: {
        entries: [],
        admin: false,
        image_generation: { enabled: true, revision: 2, available: false },
      },
    }),
  );
  await page.goto("/?channel=C123&tab=access");
  const images = page.getByRole("region", { name: "Image generation" });
  await expect(images.getByText("Unavailable", { exact: true })).toBeVisible();
  await expect(images.getByText("No image model is picked for this workspace")).toBeVisible();
  await expect(images.getByText("Only a Hoot admin can change this.")).toBeVisible();
  await expect(images.getByRole("checkbox")).toHaveCount(0);
});

test("an admin turns the sandbox on for one channel", async ({ page }) => {
  let state = {
    enabled: false,
    previews: false,
    previewsAvailable: true,
    revision: 0,
    mode: "scratch",
    repository: false,
    host: "ready",
    available: true,
  };
  const saves: unknown[] = [];
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({
      json: {
        entries: [],
        admin: true,
        github_cache: { repositories: null, revision: 3 },
        image_generation: { enabled: true, revision: 4, available: true },
        sandbox: state,
      },
    }),
  );
  await page.route("**/api/channels/C123/sandbox", (route) => {
    const body = route.request().postDataJSON() as {
      revision: number;
      enabled: boolean;
      previews: boolean;
    };
    saves.push(body);
    if (body.revision !== state.revision)
      return route.fulfill({
        status: 409,
        json: { error: "The sandbox setting changed. Reload and try again." },
      });
    state = {
      ...state,
      enabled: body.enabled,
      previews: body.previews,
      revision: state.revision + 1,
    };
    return route.fulfill({ json: state });
  });
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const sandbox = page.getByRole("region", { name: "Sandbox", exact: true });
  // Image generation and repository access being on does not turn it on.
  await expect(sandbox.getByText("Off", { exact: true })).toBeVisible();
  await expect(
    sandbox.getByText(
      "reopen scratch files for the same requester in this thread for up to 24 hours",
    ),
  ).toBeVisible();
  await expect(sandbox.getByText("general shell access")).toBeVisible();
  await expect(sandbox.getByText("no KVM")).toHaveCount(0);
  const allow = sandbox.getByRole("checkbox", { name: "Allow the sandbox in this channel" });
  const previews = sandbox.getByRole("checkbox", { name: /Allow private live previews/ });
  await expect(previews).toBeDisabled();
  await expect(allow).not.toBeChecked();
  await expect(sandbox.getByRole("button", { name: "Save sandbox" })).toBeDisabled();
  await allow.check();
  await sandbox.getByRole("button", { name: "Save sandbox" }).click();
  await expect(page.getByText("The sandbox is on for this channel.")).toBeVisible();
  expect(saves).toEqual([{ revision: 0, enabled: true, previews: false }]);
  await expect(sandbox.getByText("On", { exact: true })).toBeVisible();
  await expect(allow).toBeChecked();

  // Previews require a separate opt-in, even on a configured host.
  await expect(previews).not.toBeChecked();
  await previews.check();
  await sandbox.getByRole("button", { name: "Save sandbox" }).click();
  await expect.poll(() => state.revision).toBe(2);
  expect(saves[1]).toEqual({ revision: 1, enabled: true, previews: true });
  await page.reload();
  await expect(previews).toBeChecked();

  // A change made elsewhere is reported and nothing is overwritten.
  state = { ...state, revision: 9 };
  await allow.uncheck();
  await expect(previews).toBeDisabled();
  await expect(previews).not.toBeChecked();
  await sandbox.getByRole("button", { name: "Save sandbox" }).click();
  await expect(sandbox.getByRole("alert")).toContainText("The sandbox setting changed.");
  expect(saves[2]).toEqual({ revision: 2, enabled: false, previews: false });
  expect(state.enabled).toBe(true);
  expect(state.previews).toBe(true);
});

test("sandbox HTTPS requires a separate opt-in for the reviewed network scope", async ({
  page,
}) => {
  const network = { workspace: 4, channel: 2 };
  let origins: string[] | null = null;
  const saves: unknown[] = [];
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({
      json: {
        admin: true,
        policy: {
          workspace: { revision: network.workspace },
          channel: { revision: network.channel },
        },
        sandbox: {
          revision: 6,
          enabled: true,
          previews: true,
          previewsAvailable: true,
          outbound: false,
          outboundOrigins: origins,
          network,
          host: "ready",
          available: true,
        },
      },
    }),
  );
  await page.route("**/api/channels/C123/sandbox", (route) => {
    saves.push(route.request().postDataJSON());
    return route.fulfill({
      status: 409,
      json: { error: "The sandbox setting changed. Reload and try again." },
    });
  });
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const sandbox = page.getByRole("region", { name: "Sandbox", exact: true });
  const https = sandbox.getByRole("checkbox", { name: "Allow outbound HTTPS from the sandbox" });
  await expect(https).not.toBeChecked();
  await expect(sandbox.getByText(/all public HTTPS destinations/)).toBeVisible();
  await expect(sandbox.getByText(/writes as well as reads/)).toBeVisible();
  await sandbox.getByRole("link", { name: "Edit network rules" }).click();
  await expect(page.getByRole("region", { name: "Network policy" })).toBeInViewport();
  await https.check();
  await sandbox.getByRole("button", { name: "Save sandbox" }).click();
  await expect(sandbox.getByRole("alert")).toContainText("The sandbox setting changed.");
  expect(saves).toEqual([{ revision: 6, enabled: true, previews: true, outbound: true, network }]);
  await sandbox.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(https).not.toBeChecked();
  origins = ["https://registry.npmjs.org"];
  await page.reload();
  await expect(sandbox.getByText(/registry.npmjs.org/)).toBeVisible();
  await expect(sandbox.getByText(/all public HTTPS destinations/)).toHaveCount(0);
  await sandbox.getByRole("checkbox", { name: "Allow the sandbox in this channel" }).uncheck();
  await expect(https).toBeDisabled();
  await sandbox.getByRole("button", { name: "Discard", exact: true }).click();
  origins = [];
  await page.reload();
  await expect(sandbox.getByText(/block all sandbox destinations/)).toBeVisible();
  await expect(https).toBeDisabled();
});

test("a member sees the sandbox state without a switch and is refused a save", async ({ page }) => {
  const saves: unknown[] = [];
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({
      json: {
        entries: [],
        admin: false,
        sandbox: {
          enabled: false,
          revision: 2,
          mode: "scratch",
          repository: false,
          host: "missing",
          available: false,
        },
      },
    }),
  );
  await page.route("**/api/channels/C123/sandbox", (route) => {
    saves.push(route.request().postDataJSON());
    return route.fulfill({
      status: 403,
      json: { error: "Only a Hoot admin can manage the sandbox." },
    });
  });
  await page.goto("/?channel=C123&tab=access");
  const sandbox = page.getByRole("region", { name: "Sandbox", exact: true });
  await expect(sandbox.getByText("Unavailable", { exact: true })).toBeVisible();
  await expect(sandbox.getByText("This Hoot server has no KVM")).toBeVisible();
  await expect(sandbox.getByText("Ordinary replies and reads still work.")).toBeVisible();
  await expect(sandbox.getByText("Only a Hoot admin can change this.")).toBeVisible();
  await expect(sandbox.getByRole("checkbox")).toHaveCount(0);
  await expect(sandbox.getByRole("button", { name: "Save sandbox" })).toHaveCount(0);
  expect(saves).toEqual([]);
});

test("an admin learns why a server with an unusable KVM device cannot start sandboxes", async ({
  page,
}) => {
  await page.route("**/api/channels/C123/access", (route) =>
    route.fulfill({
      json: {
        entries: [],
        admin: true,
        sandbox: {
          enabled: true,
          revision: 5,
          mode: "scratch",
          repository: false,
          host: "unusable",
          available: false,
        },
      },
    }),
  );
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const sandbox = page.getByRole("region", { name: "Sandbox", exact: true });
  await expect(sandbox.getByText("Unavailable", { exact: true })).toBeVisible();
  await expect(sandbox.getByText("Hoot cannot use it")).toBeVisible();
  await expect(
    sandbox.getByRole("checkbox", { name: "Allow the sandbox in this channel" }),
  ).toBeChecked();
});

test("an admin sees what a channel costs and gives it its own budget", async ({ page }) => {
  const row = {
    channel: "C123",
    name: "engineering",
    month_micros: 1_500_000,
    last_month_micros: 0,
    today_micros: 0,
    questions: 1,
    unpriced: 0,
    reserved_micros: 300_000,
    overage: false,
    month_budget: null as number | null,
  };
  const view = () => ({
    month: "2026-12",
    budget: {
      revision: 0,
      channel_month_micros: 50_000_000,
    },
    channels: [row],
  });
  await page.route("**/api/workspace/costs", (route) => route.fulfill({ json: view() }));
  await page.route("**/api/channels/C123/budget", (route) => {
    const body = route.request().postDataJSON();
    expect(body).toEqual({ month_micros: 0 });
    row.month_budget = body.month_micros;
    return route.fulfill({ json: view() });
  });
  await page.goto("/?channel=C123&test-mode=admin");
  const costs = page.getByRole("region", { name: "Costs", exact: true });
  await expect(costs).toContainText("$1.50 this month for 1 question.");
  await expect(costs.getByRole("option", { name: "Workspace default ($50)" })).toBeAttached();
  await costs.getByRole("combobox", { name: "Monthly budget" }).selectOption("0");
  await expect(costs.getByRole("status")).toHaveText("Saved.");
  await expect(costs.getByRole("combobox", { name: "Monthly budget" })).toHaveValue("0");
});

test("a member does not see channel costs", async ({ page }) => {
  await page.goto("/?channel=C123");
  await expect(page.getByLabel("Channel instructions", { exact: true })).toBeVisible();
  await expect(page.getByRole("region", { name: "Costs", exact: true })).toHaveCount(0);
});

test("directory preserves search and status when returning from a channel", async ({ page }) => {
  await page.goto("/?channels");
  const directory = page.getByRole("region", { name: "Channel directory" });
  await directory.getByRole("searchbox").pressSequentially("#engine");
  const filtered = page.waitForRequest(
    (req) => new URL(req.url()).searchParams.get("active") === "true",
  );
  await directory.getByRole("button", { name: "Active", exact: true }).click();
  expect(new URL((await filtered).url()).searchParams.get("q")).toBe("engine");
  await directory.getByRole("link", { name: /engineering/ }).click();
  await expect(page.locator("h1")).toHaveText("#engineering");
  await page.goBack();
  await expect(directory.getByRole("searchbox")).toHaveValue("#engine");
  await expect(directory.getByRole("button", { name: "Active", exact: true })).toHaveAttribute(
    "aria-pressed",
    "true",
  );
});

test("the admin directory keeps workspace actions and status filters on one line", async ({
  page,
}) => {
  await page.goto("/?channels&test-mode=admin");
  await page.getByRole("button", { name: "Pause Hoot" }).click();
  const dialog = page.getByRole("dialog", { name: "Pause Hoot everywhere?" });
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(dialog).toBeHidden();
  await expect(page.getByRole("button", { name: "Notifications" })).toBeVisible();
  const filters = page.getByRole("group", { name: "Channel status" });
  for (const width of [1440, 390, 320]) {
    await page.setViewportSize({ width, height: 860 });
    await expect(filters).toBeVisible();
    expect(await filters.evaluate((el) => el.clientHeight)).toBeLessThanOrEqual(44);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(
      width,
    );
  }
});

test("channel actions stay available above every tab and pins persist", async ({ page }) => {
  await page.setViewportSize({ width: 320, height: 680 });
  await page.goto("/?channel=C123&test-mode=admin");
  await page.getByRole("button", { name: "Pin channel", exact: true }).click();
  const tabs = page.getByRole("navigation", { name: "Channel tabs" });
  for (const name of ["Tools & access", "Automations", "Memory", "Activity", "General"]) {
    const link = tabs.getByRole("link", { name, exact: true });
    await link.click();
    await expect(link).toHaveAttribute("aria-current", "page");
    await expect(page.getByRole("button", { name: "Unpin channel" })).toBeVisible();
    await expect(page.getByRole("button", { name: "Pause this channel" })).toBeEnabled();
    expect(await tabs.evaluate((nav) => nav.getBoundingClientRect().bottom)).toBeLessThan(300);
    expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(320);
  }
  await page.reload();
  await page.getByRole("button", { name: "Unpin channel" }).click();
  await expect(page.getByRole("button", { name: "Pin channel", exact: true })).toBeVisible();
});

test("workspace, channel and history navigation keep the same sidebar and session", async ({
  page,
}) => {
  const requests: string[] = [];
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (
      request.resourceType() === "document" ||
      path === "/api/session" ||
      path === "/api/settings"
    )
      requests.push(path);
  });
  await page.goto("/?channels&test-mode=admin");
  const sidebar = page.locator("#app-sidebar");
  await expect(page.getByRole("button", { name: "Pause Hoot" })).toBeVisible();
  await sidebar.evaluate((el) => el.setAttribute("data-routing-test", "mounted"));
  const nav = page.getByRole("navigation", { name: "Primary" });
  await page
    .getByRole("region", { name: "Channel directory" })
    .getByRole("link", { name: /engineering/ })
    .click();
  await page
    .getByRole("navigation", { name: "Channel tabs" })
    .getByRole("link", { name: "Activity" })
    .click();
  await expect(page.getByText("R-ABC123")).toBeVisible();
  await nav.getByRole("link", { name: "Overview" }).click();
  await expect(page.locator("h1")).toHaveText("Workspace overview");
  await expect(sidebar).toHaveAttribute("data-routing-test", "mounted", { timeout: 1500 });
  await nav.getByRole("link", { name: "Browse channels" }).click();
  await expect(page.locator("h1")).toHaveText("Channels");
  await page.goBack();
  await expect(page.locator("h1")).toHaveText("Workspace overview");
  await page.goBack();
  await expect(page.getByText("R-ABC123")).toBeVisible();
  await page.goForward();
  await expect(page.locator("h1")).toHaveText("Workspace overview");
  await expect(sidebar).toHaveAttribute("data-routing-test", "mounted");
  expect(requests).toEqual(["/", "/api/session", "/api/settings"]);
});

test("all five channel tabs and history reuse the document, requests and form state", async ({
  page,
}) => {
  const reads: string[] = [];
  await page.route("**/api/channels/C123/memory-document", (route) =>
    route.fulfill({
      json: {
        channel: "C123",
        channel_name: "engineering",
        markdown: "Current memory",
        revision: 1,
        can_edit: true,
      },
    }),
  );
  page.on("request", (request) => {
    const path = new URL(request.url()).pathname;
    if (request.resourceType() === "document" || path.startsWith("/api/")) reads.push(path);
  });
  await page.goto("/?channel=C123&tab=general&test-mode=admin");
  const tabs = page.getByRole("navigation", { name: "Channel tabs" });
  const open = async (name: string) => {
    const link = tabs.getByRole("link", { name, exact: true });
    await link.click();
    await expect(link).toHaveAttribute("aria-current", "page");
  };
  await tabs.evaluate((node) => node.setAttribute("data-preserved", "yes"));
  const instructions = page.getByLabel("Channel instructions", { exact: true });
  await instructions.fill("Draft for engineering");
  await open("Tools & access");
  await page.getByRole("button", { name: "Edit channel access" }).click();
  await open("Automations");
  await page.getByRole("button", { name: "Event watches" }).click();
  await expect(page.getByText("first watch")).toBeVisible();
  await open("Memory");
  const memory = page.getByRole("article", { name: "MEMORY.md" });
  await memory.getByRole("button", { name: "Edit" }).click();
  await memory.getByRole("textbox").fill("Keep this memory draft");
  await open("Activity");
  await expect(page.getByText("R-ABC123")).toBeVisible();
  await page.getByRole("button", { name: "Artifacts" }).click();
  await page.goBack();
  await expect(memory.getByRole("textbox")).toHaveValue("Keep this memory draft");
  await page.goForward();
  await expect(page.getByText("No delivered artifacts")).toBeVisible();
  await open("Automations");
  await expect(page.getByText("first watch")).toBeVisible();
  await open("Tools & access");
  await expect(page.getByRole("region", { name: "Channel grants" })).toBeVisible();
  await open("General");
  await expect(instructions).toHaveValue("Draft for engineering");
  await expect(tabs).toHaveAttribute("data-preserved", "yes");
  for (const path of [
    "/",
    "/api/session",
    "/api/settings",
    "/api/channels/C123",
    ...["access", "scheduled", "triggers", "memory-document", "activity", "artifacts"].map(
      (name) => "/api/channels/C123/" + name,
    ),
  ]) {
    expect(
      reads.filter((p) => p === path),
      path,
    ).toHaveLength(1);
  }
});

test("access denial clears previously visited channel tabs", async ({ page }) => {
  await page.route("**/api/channels/C123/activity", (route) =>
    route.fulfill({ status: 403, json: { error: "Access ended" } }),
  );
  await page.goto("/?channel=C123&tab=general");
  await page.getByLabel("Channel instructions", { exact: true }).fill("Unsaved channel text");
  await page.getByRole("link", { name: "Activity", exact: true }).click();
  await expect(page.getByRole("heading", { name: "Channel unavailable" })).toBeVisible();
  await expect(page.locator(".channel-general, .channel-tabs")).toHaveCount(0);
});

test("tool switches require review and enable read access only", async ({ page, writes }) => {
  await page.goto("/?channel=C123&tab=access&test-mode=admin");
  const toggle = page.getByRole("switch", { name: "Linear access" });
  await expect(toggle).toBeChecked();
  await toggle.click();
  const dialog = page.getByRole("dialog", { name: "Review channel access" });
  await expect(dialog).toContainText("Linear · Off");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(writes).toEqual([]);
  await toggle.click();
  await dialog.getByRole("button", { name: "Confirm access change" }).click();
  await expect(toggle).not.toBeChecked();
  await toggle.click();
  await expect(dialog).toContainText("Linear · Read only");
  await dialog.getByRole("button", { name: "Confirm access change" }).click();
  await expect(toggle).toBeChecked();
  expect(writes).toEqual(
    ["disabled", "read"].map((access) => ({
      grant: {
        revision: 7,
        channel: "C123",
        plugin: { id: "linear", revision: 2, connection: 3, access },
      },
    })),
  );
});

test("a new membership check clears cached tabs if Slack access has ended", async ({ page }) => {
  await page.goto("/?channel=C123&tab=general");
  await expect(page.getByLabel("Channel instructions", { exact: true })).toBeVisible();
  await page.getByRole("link", { name: "Memory", exact: true }).click();
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toBeVisible();
  await page.route("**/api/channels/C123", (route) =>
    route.fulfill({ status: 403, json: { error: "Access ended" } }),
  );
  await page.evaluate(() => document.dispatchEvent(new Event("visibilitychange")));
  await expect(page.getByRole("heading", { name: "Channel unavailable" })).toBeVisible();
  await expect(page.locator(".memory-document, .channel-general")).toHaveCount(0);
});
