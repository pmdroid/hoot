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
  many: boolean;
  nested: boolean;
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
      many: false,
      nested: false,
    };
    const errors: string[] = [];
    page.on("pageerror", (error) => errors.push(error.message));
    await page.route("**/*", async (route) => {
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
      if (!path.startsWith("/api/memory")) return reject();
      api.reads.push(path + url.search);
      await api.delay;
      if (api.status !== 200) return json(fixture.missing, api.status);
      if (path === current) return json(api.note);
      if (path === previous) return json(fixture.revision);
      if (path !== "/api/memory") return json(fixture.missing, 404);
      const params = url.searchParams;
      if (api.many) {
        const items = Array.from({ length: 11 }, (_, i) => ({
          ...runbook,
          id: "00000000-0000-0000-0000-" + String(i).padStart(12, "0"),
          title: "Run " + (i + 1),
        }));
        const start = Number(params.get("offset"));
        return json({
          ...list,
          items: items.slice(start, start + Number(params.get("limit"))),
          total: 11,
          channels: { C2: 11 },
          topics: { runbooks: 11 },
          last_updated: runbook.updated_at,
        });
      }
      const page = api.nested
        ? {
            ...fixture.page,
            items: [
              {
                ...fixture.page.items[0],
                title: "Nested checkout",
                path: "services/nested/checkout.md",
              },
            ],
            total: 1,
            channels: { C1: 1 },
            topics: { services: 1 },
          }
        : list;
      if (params.has("path")) {
        const wanted = params.get("path")!;
        const items = page.items.filter(
          (item: { path: string }) =>
            item.path === wanted || (!wanted.endsWith(".md") && item.path.startsWith(wanted + "/")),
        );
        return json({
          ...page,
          items,
          total: items.length,
          last_updated: items[0]?.updated_at ?? null,
          channels: items.length ? page.channels : {},
          topics: items.length ? page.topics : {},
        });
      }
      if (params.get("q") === "unknown") return json(fixture.empty);
      if (params.get("q") === "checkout" || params.has("channel") || params.has("topic"))
        return json(api.nested ? page : fixture.page);
      return json(page);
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
test("restricted admin searches and filters only authorized topics and channels", async ({
  page,
  api,
}) => {
  await page.goto("/?memory");
  await expect(page.getByText("2 visible notes · 2 channels")).toBeVisible();
  await expect(page.getByRole("heading", { name: "Runbooks" })).toBeVisible();
  await expect(page.locator("main")).not.toContainText(/restricted|C3/);
  await readOnly(page);
  await capture(page, "desktop");
  await page.getByRole("combobox", { name: "Channel" }).selectOption("C1");
  await expect(page.getByText("1 visible note · 1 channel")).toBeVisible();
  await page.getByRole("combobox", { name: "Topic" }).selectOption("services");
  await page.getByRole("searchbox").fill("checkout");
  await expect.poll(() => api.reads.at(-1)).toContain("q=checkout&channel=C1&topic=services");
  await page.getByRole("searchbox").fill("unknown");
  await expect(page.getByText(/No matching notes/)).toBeVisible();
  await page.getByText("Clear filters").click();
  await expect(page.getByText("Worker recovery")).toBeVisible();
});
test("member reads Markdown and an older revision without settings or writes", async ({
  page,
  api,
}) => {
  api.role = "denied";
  await page.setViewportSize({ width: 375, height: 812 });
  await page.goto("/");
  await page.evaluate(() => {
    document.documentElement.dataset.sameDocument = "yes";
  });
  await page.getByRole("link", { name: "Memory", exact: true }).click();
  await page.getByRole("button", { name: /Checkout ownership/ }).click();
  await expect(page.locator("article strong")).toHaveText("Checkout");
  await expect(page.locator("html")).toHaveAttribute("data-same-document", "yes");
  await expect(page.locator("aside a")).toHaveAttribute(
    "href",
    "https://slack.com/archives/C1/p100000001",
  );
  await readOnly(page);
  await capture(page, "mobile");
  await page.locator("aside button").click();
  await expect(page.getByText("Earlier summary.")).toBeVisible();
  expect(api.reads.at(-1)).toBe(previous);
  await readOnly(page);
  await capture(page, "revision");
  await page.getByRole("button", { name: "Current version" }).click();
  await expect(page.locator("article strong")).toHaveText("Checkout");
});
test("note routes support browser back and forward without reloading", async ({ page, api }) => {
  api.role = "denied";
  await page.goto("/?memory");
  await page.evaluate(() => {
    document.documentElement.dataset.sameDocument = "yes";
  });
  await page.getByRole("button", { name: /Checkout ownership/ }).click();
  await expect(page.locator("article")).toBeVisible();
  await page.goBack();
  await expect(page.getByRole("button", { name: /Checkout ownership/ })).toBeVisible();
  await page.goForward();
  await expect(page.locator("article")).toBeVisible();
  await expect(page.locator("html")).toHaveAttribute("data-same-document", "yes");
});
test("untrusted markup, embeds and malformed sources stay inert", async ({ page, api }) => {
  api.note = {
    ...fixture.document,
    markdown:
      '**Visible** [click](javascript:alert(1)) ![pixel](https://example.invalid/a)\n\n<img src="https://example.invalid/p">\n\n<iframe src="/api/evil"></iframe>\n\n[Slack](https://slack.com/archives/C3/p123)',
    source_message_ts: ["100.000001?x"],
  };
  await page.goto("/?memory=" + api.note.id);
  await expect(page.locator("article strong")).toHaveText("Visible");
  await expect(page.locator("main a,main img,main iframe,main script")).toHaveCount(0);
  await expect(page.getByText("No source messages available.")).toBeVisible();
  api.note = { ...fixture.document, channel: "C1/../../C3" };
  await page.reload();
  await expect(page.getByText("No source messages available.")).toBeVisible();
});
test("inaccessible deep link never fetches other notes", async ({ page, api }) => {
  api.status = 404;
  await page.goto(
    "/?memory=" + fixture.document.id + "&revision=" + fixture.document.revisions[0].id,
  );
  await expect(page.getByText(/note or revision is unavailable/)).toBeVisible();
  expect(api.reads).toEqual([previous]);
  await readOnly(page);
});
test("rechecking access removes stale data and retry recovers", async ({ page, api }) => {
  await page.goto("/?memory=" + fixture.document.id);
  await expect(page.locator("article")).toBeVisible();
  api.status = 403;
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText(/Memory access has ended/)).toBeVisible();
  await expect(page.locator("main")).not.toContainText("Checkout");
  api.status = 200;
  await page.getByText("Retry").click();
  await expect(page.locator("article")).toBeVisible();
  api.logout = true;
  await page.getByText("Sign out").click();
  await expect(page.getByText("Welcome to Hoot")).toBeVisible();
  await expect(page.locator("body")).not.toContainText("Checkout");
});
test("focus and visibility refresh Memory once without clearing the current view", async ({
  page,
  api,
}) => {
  await page.goto("/?memory=" + fixture.document.id);
  const article = page.locator("article");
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
    await expect.poll(() => api.reads.length).toBe(2);
    await expect(article).toBeVisible();
    expect(api.reads).toEqual([current, current]);
  } finally {
    finish();
  }
  await expect(article).toBeVisible();
});

test("pagination requests one page at a time", async ({ page, api }) => {
  api.many = true;
  await page.goto("/?memory");
  await page.getByText("Next", { exact: true }).click();
  await expect(page.getByText("Run 11")).toBeVisible();
  await expect(page.getByText("Previous")).toBeEnabled();
  expect(api.reads.at(-1)).toContain("offset=10");
});

test("projects require confirmation and clear stale content on lost membership", async ({
  page,
  api,
}) => {
  api.role = "denied";
  const changes: unknown[] = [];
  await page.route("**/api/projects", (route) => {
    const req = route.request();
    if (req.method() === "POST") {
      expect(req.headers()["x-csrf-token"]).toBe("test");
      changes.push(req.postDataJSON());
      return route.fulfill({ status: 403, json: { error: "Access ended" } });
    }
    return route.fulfill({
      json: [
        {
          version: "revision",
          channel: "C1",
          root: "100.000001",
          state: "active",
          quiet: true,
          until: null,
          board: {
            goal: "Checkout migration",
            tasks: [{ text: "Run canary", done: false }],
            decisions: ["Use a queue"],
          },
        },
      ],
    });
  });
  await page.goto("/?projects");
  await expect(page.getByText("Open · Run canary")).toBeVisible();
  await expect(page.getByText(/Quiet · Indefinite retention/)).toBeVisible();
  page.once("dialog", (dialog) => dialog.dismiss());
  await page.getByRole("button", { name: "End project" }).click();
  expect(changes).toEqual([]);
  page.once("dialog", async (dialog) => {
    expect(dialog.message()).toContain("Slack keeps its messages");
    await dialog.accept();
  });
  await page.getByRole("button", { name: "Forget project" }).click();
  await expect(page.getByRole("alert")).toBeVisible();
  expect(changes).toEqual([{ version: "revision", change: "forget" }]);
  await expect(page.getByText(/Run canary/)).toHaveCount(0);
});

test("a channel note shows the author, time and how to forget it", async ({ page, api }) => {
  api.note = { ...fixture.document, saved_by: "U42", path: "channel/nexample.md" };
  await page.goto("/?memory=" + api.note.id);
  await expect(page.getByText(/Saved by @U42 on/)).toContainText("forget that");
});

test("a reviewed bookmark stays separate from Markdown and is never prefetched", async ({
  page,
  api,
}) => {
  const url = "https://approved.example/items/42";
  api.note = { ...fixture.document, link: { label: "Release tracker", url } };
  await page.goto("/?memory=" + api.note.id);
  const bookmark = page.getByRole("link", { name: "Release tracker" });
  await expect(bookmark).toHaveAttribute("href", url);
  await expect(bookmark).toHaveAttribute("rel", "noreferrer noopener");
  api.note = {
    ...fixture.document,
    link: { label: "Release tracker", url: "javascript:alert(1)" },
  };
  await page.reload();
  await expect(page.locator("article")).toBeVisible();
  await expect(bookmark).toHaveCount(0);
});

test("a nested topic resolves through the API and focuses the reader heading", async ({
  page,
  api,
}) => {
  api.nested = true;
  api.note = {
    ...fixture.document,
    path: "services/nested/checkout.md",
    title: "Nested checkout",
  };
  await page.goto("/?memory");
  const path = page.getByRole("link", { name: "services/nested/checkout.md" });
  await path.focus();
  await page.keyboard.press("Enter");
  await expect(page.getByRole("heading", { name: "Nested checkout" })).toBeFocused();
  await expect(page.locator("article strong")).toHaveText("Checkout");
  expect(api.reads.some((read) => read.includes("path=services%2Fnested%2Fcheckout.md"))).toBe(
    true,
  );
  expect(page.url()).toContain("memory=" + fixture.document.id);
  await readOnly(page);
});

test("a path filter requests only the selected page", async ({ page, api }) => {
  await page.goto("/?memory");
  await page.getByRole("button", { name: "runbooks", exact: true }).click();
  await expect.poll(() => api.reads.at(-1)).toContain("path=runbooks");
  expect(api.reads.at(-1)).toContain("limit=10&offset=0");
  await expect(page.getByText("Worker recovery")).toBeVisible();
  await expect(page.getByText("Checkout ownership")).toHaveCount(0);
});

test("long code blocks stay inside a narrow viewport", async ({ page, api }) => {
  await page.setViewportSize({ width: 320, height: 720 });
  api.note = {
    ...fixture.document,
    markdown: "```\n" + "x".repeat(400) + "\n```",
  };
  await page.goto("/?memory=" + fixture.document.id);
  await expect(page.locator("pre code")).toHaveText("x".repeat(400));
  const fit = await page.evaluate(() => ({
    viewport: innerWidth,
    page: document.documentElement.scrollWidth,
    block: document.querySelector("pre")!.getBoundingClientRect().right,
  }));
  expect(fit.page).toBeLessThanOrEqual(fit.viewport);
  expect(fit.block).toBeLessThanOrEqual(fit.viewport);
  await expect(page.getByRole("heading", { name: "Checkout ownership" })).toBeFocused();
});

test("filters are labeled, keyboard operable and explain disabled choices", async ({
  page,
  api,
}) => {
  api.role = "admin";
  await page.goto("/?memory");
  const topic = page.getByRole("combobox", { name: "Topic", exact: true });
  await topic.focus();
  await expect(topic).toBeFocused();
  await page.keyboard.press("ArrowDown");
  await expect(topic).toHaveValue("services");
  await page.getByLabel("Search notes").fill("unknown");
  await expect(page.getByText("No channels are available in these notes.")).toBeVisible();
  await expect(page.getByRole("combobox", { name: "Channel", exact: true })).toBeDisabled();
});

test("fact attribution uses the current channel and live Slack sources", async ({ page, api }) => {
  const note = {
    ...fixture.document,
    channel: "C1",
    markdown: "The team deploys on Tuesdays.",
    source_message_ts: ["100.000002"],
    origins: [
      {
        line: 1,
        actor: "U2",
        author: "Pascal (U2)",
        saved_at: "2026-12-17T03:00:00Z",
        channel: "C1",
        thread_ts: "100.000001",
        message_ts: "100.000002",
      },
    ],
  };
  api.note = note;
  await page.goto("/?memory=" + note.id);
  await expect(page.getByText(/Saved by Pascal/)).toBeVisible();
  const link = page.getByRole("link", { name: /View thread in Slack/ });
  await expect(link).toHaveAttribute(
    "href",
    "https://slack.com/archives/C1/p100000002?thread_ts=100.000001",
  );
  api.note = { ...note, source_message_ts: [] };
  await page.reload();
  await expect(page.getByText(/Saved by Pascal/)).toBeVisible();
  await expect(link).toHaveCount(0);
});
