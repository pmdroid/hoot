import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { test as base, expect, type Page } from "@playwright/test";

const fixture = JSON.parse(readFileSync("../tests/fixtures/memory.json", "utf8"));
const current = "/api/memory/" + fixture.document.id;
const previous = current + "/revisions/" + fixture.document.revisions[0].id;
const runbook = {
  ...fixture.page.items[0],
  id: "00000000-0000-0000-0000-000000000002",
  channel: "C2",
  title: "Worker recovery",
  path: "runbooks/workers.md",
  snippet: "Check queue age before restarting a worker.",
  updated_at: "2025-01-01T10:00:00Z",
};
const list = {
  ...fixture.page,
  items: [...fixture.page.items, runbook],
  total: 2,
  channels: { C1: 1, C2: 1 },
  topics: { services: 1, runbooks: 1 },
};
type Api = {
  role: string;
  reads: string[];
  status: number;
  logout: boolean;
  note: typeof fixture.document;
  delay?: Promise<void>;
};
const test = base.extend<{ api: Api }>({
  api: async ({ page, baseURL }, use) => {
    const api: Api = {
      role: "admin",
      reads: [],
      status: 200,
      logout: false,
      note: fixture.document,
    };
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route(/.*/, async (route) => {
      const req = route.request();
      const url = new URL(req.url());
      const path = url.pathname;
      function reject() {
        errors.push(req.method() + " " + url.origin + path);
        return route.abort();
      }
      if (url.origin !== new URL(baseURL!).origin) return reject();
      if (api.logout && path === "/api/logout" && req.method() === "POST") {
        api.role = "anonymous";
        return route.fulfill({ status: 204 });
      }
      if (req.method() !== "GET") return reject();
      if (path === "/" || /^\/assets\/[\w-]+\.(js|css|png)$/.test(path)) {
        return route.fulfill({
          path: resolve(
            path === "/"
              ? "../assets/index.html"
              : path === "/assets/app.js"
                ? "dist/app.js"
                : ".." + path,
          ),
        });
      }
      const json = (body: object, status = 200) => route.fulfill({ json: body, status });
      if (path === "/api/session")
        return json({
          role: api.role,
          team: "Northstar",
          name: "Maya Chen",
          team_id: "T1",
          actor: "U1",
          admins: [],
          csrf: "test",
          slack_role: "Workspace member",
        });
      if (path === "/api/settings" && api.role === "admin")
        return json({
          active: true,
          revision: 1,
          channel: "C3",
          channels: [{ id: "C3", name: "restricted", active: true }],
          openrouter: null,
          sentry: null,
        });
      const documentMatch = /^\/api\/channels\/(C[0-9]+)\/memory-document$/.exec(path);
      if (!path.startsWith("/api/memory") && !documentMatch) return reject();
      api.reads.push(path + url.search);
      await api.delay;
      if (documentMatch) {
        if (api.status !== 200) return json(fixture.missing, api.status);
        const channel = documentMatch[1];
        return json({
          channel,
          channel_name: channel === "C1" ? "engineering" : "operations",
          sections: [
            channel === "C1" ? api.note : { ...runbook, markdown: runbook.snippet },
            { ...api.note, channel: "D1", title: "Private DM note" },
          ],
        });
      }
      if (path === "/api/memory")
        return json({
          ...list,
          channels: { C1: 1, C2: 1, D1: 1 },
          channel_names: { C1: "engineering", C2: "operations", D1: "private" },
        });
      if (api.status !== 200) return json(fixture.missing, api.status);
      if (path === current) return json(api.note);
      if (path === previous) return json(fixture.revision);
      return json(fixture.missing, 404);
    });
    await use(api);
    expect(errors).toEqual([]);
  },
});
test.use({ timezoneId: "UTC", locale: "en-US" });
async function readOnly(page: Page) {
  await expect(
    page
      .locator("main")
      .getByRole("button", { name: /save|edit|add|delete|approv|restore|folder|pause/i }),
  ).toHaveCount(0);
  await expect(page.locator("main textarea, main [contenteditable]")).toHaveCount(0);
}
async function capture(page: Page, name: string) {
  if (process.env.MEMORY_SCREENSHOTS)
    await page.screenshot({ path: "../docs/screenshots/memory-" + name + ".png", fullPage: true });
}
test("workspace opens one MEMORY.md and never exposes DM sections", async ({ page, api }) => {
  await page.goto("/?memory");
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toContainText(
    "Checkout ownership",
  );
  await expect(page.getByRole("navigation", { name: "Memory topic tree" })).toHaveCount(0);
  await expect(page.getByText("Private DM note")).toHaveCount(0);
  await expect(page.getByRole("combobox", { name: "Channel" }).locator("option")).toHaveText([
    "#engineering",
    "#operations",
  ]);
  await readOnly(page);
  await capture(page, "desktop");
  await page.getByRole("combobox", { name: "Channel" }).selectOption("C2");
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toContainText("Worker recovery");
  await expect(page.getByText("Checkout ownership")).toHaveCount(0);
  expect(api.reads.some((path) => path.includes("/D1/"))).toBe(false);
});

test("inspects section sources and old revisions without losing the document address", async ({
  page,
  api,
}) => {
  api.role = "denied";
  await page.goto("/?memory");
  await page.evaluate(() => {
    document.documentElement.dataset.sameDocument = "yes";
  });
  await page.getByRole("button", { name: "Sources and revision history" }).click();
  await expect(page.locator("article strong")).toHaveText("Checkout");
  await expect(page.locator("aside a")).toHaveAttribute(
    "href",
    "https://slack.com/archives/C1/p100000001",
  );
  await page.getByRole("button", { name: /Revision 1/ }).click();
  await expect(page.getByText("Earlier summary.")).toBeVisible();
  await page.goBack();
  await expect(page.locator("article strong")).toHaveText("Checkout");
  await page.goForward();
  await expect(page.getByText("Earlier summary.")).toBeVisible();
  await expect(page.locator("html")).toHaveAttribute("data-same-document", "yes");
  await page.getByRole("button", { name: "Back to MEMORY.md" }).click();
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toBeVisible();
});

test("legacy topic paths resolve to the inspected section", async ({ page, api }) => {
  await page.goto("/?memory&path=services%2Fgoembed.md");
  await expect(page.locator("article strong")).toHaveText("Checkout");
  await expect(page.getByRole("button", { name: "Back to MEMORY.md" })).toBeVisible();
  expect(api.reads).toContain(current);
});

test("revoked channel access clears a previous document", async ({ page, api }) => {
  await page.goto("/?memory&memory_channel=C1");
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toBeVisible();
  api.status = 403;
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText(/Memory access has ended/)).toBeVisible();
  await expect(page.getByText("Checkout ownership")).toHaveCount(0);
  api.status = 200;
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(page.getByRole("article", { name: "MEMORY.md" })).toBeVisible();
});

test("focus and visibility retain the same document during delayed refresh", async ({
  page,
  api,
}) => {
  await page.goto("/?memory&memory_channel=C1");
  const article = page.getByRole("article", { name: "MEMORY.md" });
  await expect(article).toBeVisible();
  let finish: () => void = () => {};
  api.delay = new Promise<void>((resolve) => {
    finish = resolve;
  });
  try {
    await page.evaluate(() => {
      window.dispatchEvent(new Event("focus"));
      document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect
      .poll(() => api.reads.filter((path) => path === "/api/channels/C1/memory-document").length)
      .toBe(2);
    await expect(article).toBeVisible();
  } finally {
    finish();
  }
});

test("inert Markdown and unsafe Slack destinations are not loaded", async ({ page, api }) => {
  api.note = {
    ...fixture.document,
    markdown:
      "Safe text ![hidden](https://example.test/private) <iframe src='https://example.test'></iframe>",
    source_message_ts: ["invalid"],
  };
  await page.goto("/?memory=" + fixture.document.id);
  await expect(page.locator("article")).toContainText("Safe text");
  await expect(page.locator("article img, article iframe, main aside a")).toHaveCount(0);
  await readOnly(page);
});
