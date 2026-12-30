import { resolve } from "node:path";
import { test as base, expect, type Page } from "@playwright/test";

const body = `## Checkout ownership

The Checkout team owns the payment flow and its on-call queue.

## Release checklist

- Run the smoke test before promoting.
- Post the rollout in the release thread.

Use **canary first** for changes to the payment worker.`;

type Document = {
  channel: string;
  channel_name: string;
  markdown: string;
  revision: number;
  can_edit: boolean;
  automatic?: boolean;
};
type Change = {
  revision: number;
  at: string;
  actor: string;
  source: string;
  kind: string;
  bytes_before: number;
  bytes_after: number;
};
type Api = {
  role: string;
  reads: string[];
  changes: Change[];
  writes: { markdown: string; revision: number }[];
  status: number;
  note: Document;
  delay?: Promise<void>;
};
const test = base.extend<{ api: Api }>({
  api: async ({ page, baseURL }, use) => {
    const api: Api = {
      role: "admin",
      reads: [],
      changes: [
        {
          revision: 1,
          at: "2026-03-04T09:30:00Z",
          actor: "U7",
          source: "slack",
          kind: "append",
          bytes_before: 0,
          bytes_after: 246,
        },
      ],
      writes: [],
      status: 200,
      note: {
        channel: "C1",
        channel_name: "engineering",
        markdown: body,
        revision: 1,
        can_edit: true,
      },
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
      if (path === "/" || /^\/assets\/[\w-]+\.(js|css|png|woff2)$/.test(path)) {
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
      const json = (value: object, status = 200) => route.fulfill({ json: value, status });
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
      if (path === "/api/workspace/usage" && route.request().method() === "GET")
        return route.fulfill({ json: { today: "2026-12-20", days: [] } });
      if (path === "/api/settings" && api.role === "admin")
        return json({
          active: true,
          revision: 1,
          channel: "C3",
          channels: [{ id: "C3", name: "restricted", active: true }],
          openrouter: null,
        });
      if (path === "/api/memory/channels" && req.method() === "GET")
        return json({
          channels: [
            {
              id: "C1",
              name: "engineering",
              preview: api.note.markdown,
              source: "automatic",
              revision: 2,
              updated_at: "2026-12-20T12:00:00Z",
            },
            { id: "C2", name: "operations" },
            { id: "D1", name: "private" },
          ],
        });
      const changesPath = /^\/api\/channels\/(C[12])\/memory-changes$/.exec(path);
      if (changesPath && req.method() === "GET") {
        if (api.status !== 200) return json({ error: "Memory unavailable." }, api.status);
        return json({
          channel: changesPath[1],
          changes: changesPath[1] === "C1" ? api.changes : [],
        });
      }
      const documentPath = /^\/api\/channels\/(C[12])\/memory-document$/.exec(path);
      if (!documentPath) return reject();
      if (req.method() === "PUT" && documentPath[1] === "C1") {
        expect(req.headers()["x-csrf-token"]).toBe("test");
        const edit = req.postDataJSON() as { markdown: string; revision: number };
        api.writes.push(edit);
        if (api.status !== 200) return json({ error: "Memory unavailable." }, api.status);
        if (edit.revision !== api.note.revision) return json({ error: "Revision changed." }, 409);
        api.changes = [
          {
            revision: edit.revision + 1,
            at: "2026-03-05T10:00:00Z",
            actor: "U1",
            source: "dashboard",
            kind: "replace",
            bytes_before: api.note.markdown.length,
            bytes_after: edit.markdown.length,
          },
          ...api.changes,
        ];
        api.note = { ...api.note, markdown: edit.markdown, revision: edit.revision + 1 };
        return json(api.note);
      }
      if (req.method() !== "GET") return reject();
      api.reads.push(path);
      const note = api.note;
      const status = api.status;
      await api.delay;
      if (status !== 200) return json({ error: "Memory unavailable." }, status);
      return json(
        documentPath[1] === "C1"
          ? note
          : {
              channel: "C2",
              channel_name: "operations",
              markdown: "",
              revision: 0,
              can_edit: false,
            },
      );
    });
    await use(api);
    expect(errors).toEqual([]);
  },
});
test.use({ timezoneId: "UTC", locale: "en-US", viewport: { width: 1440, height: 900 } });
const documentOf = (page: Page) => page.getByRole("article", { name: "MEMORY.md" });
async function capture(page: Page, name: string) {
  if (process.env.MEMORY_SCREENSHOTS) {
    await page.screenshot({
      path: resolve(process.env.MEMORY_SCREENSHOTS, name + ".jpg"),
      type: "jpeg",
      quality: 90,
    });
  }
}

test("one plain document per channel, including empty channels, with same-document navigation", async ({
  page,
  api,
}) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await expect(document.getByRole("heading", { name: "Checkout ownership" })).toBeVisible();
  await expect(document).not.toContainText(/saved by|updated|revision history/i);
  const channel = page.getByRole("combobox", { name: "Channel" });
  await expect(channel.locator("option")).toHaveText(["#engineering", "#operations"]);
  await capture(page, "memory-desktop");
  await page.evaluate(() => {
    window.document.documentElement.dataset.sameDocument = "yes";
  });
  await channel.selectOption("C2");
  await expect(document).toContainText("This document is empty.");
  await expect(document.getByRole("button", { name: "Edit" })).toHaveCount(0);
  await expect(page.getByText("Checkout ownership")).toHaveCount(0);
  await capture(page, "memory-empty-desktop");
  await page.goBack();
  await expect(document).toContainText("Checkout ownership");
  await page.goForward();
  await expect(document).toContainText("This document is empty.");
  await expect(page.locator("html")).toHaveAttribute("data-same-document", "yes");
  await channel.selectOption("C1");
  await expect(document).toContainText("Checkout ownership");
  expect(api.reads.every((path) => !path.includes("/D1/"))).toBe(true);
});

test("editor saves plain Markdown with the read revision and retains the new body", async ({
  page,
  api,
}) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await document.getByRole("button", { name: "Edit" }).click();
  const editor = page.getByRole("textbox", { name: "Markdown" });
  await expect(editor).toHaveValue(body);
  await capture(page, "memory-editor-desktop");
  const markdown = "## On-call\n\nUse the new rota.";
  await editor.fill(markdown);
  await document.getByRole("button", { name: "Save" }).click();
  await expect(document.getByRole("heading", { name: "On-call" })).toBeVisible();
  await expect(document.getByRole("button", { name: "Edit" })).toBeFocused();
  expect(api.writes).toEqual([{ markdown, revision: 1 }]);
  await page.reload();
  await expect(document).toContainText("Use the new rota.");
});

test("recent changes name who saved each one and how, without document text", async ({
  page,
  api,
}) => {
  await page.goto("/?memory&memory_channel=C1");
  const changes = page.getByRole("region", { name: "Recent changes" });
  await expect(changes.getByRole("listitem")).toHaveText([
    /Saved by Hoot, asked in Slack by U7.*Added to · 0 → 246 bytes/,
  ]);
  await expect(changes).not.toContainText("Checkout");
  const document = documentOf(page);
  await document.getByRole("button", { name: "Edit" }).click();
  await page.getByRole("textbox", { name: "Markdown" }).fill("Use the new rota.");
  await document.getByRole("button", { name: "Save" }).click();
  await expect(changes.getByRole("listitem")).toHaveText([
    /Saved in the dashboard by U1.*Replaced · 246 → 17 bytes/,
    /asked in Slack by U7/,
  ]);
  expect(api.writes).toEqual([{ markdown: "Use the new rota.", revision: 1 }]);
  await page.getByRole("combobox", { name: "Channel" }).selectOption("C2");
  await expect(documentOf(page)).toContainText("This document is empty.");
  await expect(changes).toHaveCount(0);
});

test("stale save never overwrites newer Markdown and keeps the draft", async ({ page, api }) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await document.getByRole("button", { name: "Edit" }).click();
  const editor = page.getByRole("textbox", { name: "Markdown" });
  await editor.fill("My draft");
  api.note = { ...api.note, markdown: "Edited by Hoot", revision: 2 };
  await document.getByRole("button", { name: "Save" }).click();
  await expect(document.getByRole("alert")).toContainText("This document changed");
  await expect(editor).toHaveValue("My draft");
  await expect(document.getByRole("button", { name: "Save" })).toBeDisabled();
  await document.getByRole("button", { name: "Cancel" }).click();
  await expect(document).toContainText("Edited by Hoot");
});

test("permission loss clears the document and unsaved draft", async ({ page, api }) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await document.getByRole("button", { name: "Edit" }).click();
  await page.getByRole("textbox", { name: "Markdown" }).fill("Sensitive unsaved draft");
  api.status = 403;
  await page.evaluate(() => window.dispatchEvent(new Event("focus")));
  await expect(page.getByText(/Memory access has ended/)).toBeVisible();
  await expect(document).toHaveCount(0);
  await expect(page.locator("textarea")).toHaveCount(0);
  api.status = 200;
  await page.getByRole("button", { name: "Retry", exact: true }).click();
  await expect(document).toContainText("Checkout ownership");
});

test("a stale successful read cannot undo a save-time access denial", async ({ page, api }) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await document.getByRole("button", { name: "Edit" }).click();
  await document.getByRole("textbox", { name: "Markdown" }).fill("Private draft");
  let finish: () => void = () => {};
  api.delay = new Promise<void>((resolve) => {
    finish = resolve;
  });
  try {
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect.poll(() => api.reads.length).toBe(2);
    api.status = 403;
    await document.getByRole("button", { name: "Save" }).click();
    await expect(page.getByText(/Memory access has ended/)).toBeVisible();
    const delayed = page.waitForResponse(
      (response) =>
        response.request().method() === "GET" && response.url().endsWith("/memory-document"),
    );
    finish();
    expect((await delayed).status()).toBe(200);
    await expect(page.getByText(/Memory access has ended/)).toBeVisible();
    await expect(document).toHaveCount(0);
  } finally {
    finish();
  }
});

test("wrong-scope document responses never render their body", async ({ page, api }) => {
  api.note = { ...api.note, channel: "D1", markdown: "Private DM document" };
  await page.goto("/?memory&memory_channel=C1");
  await expect(page.getByRole("alert")).toContainText("could not verify the channel");
  await expect(page.getByText("Private DM document")).toHaveCount(0);
});

test("focus and visibility retain the same document during delayed refresh", async ({
  page,
  api,
}) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await expect(document).toContainText("Checkout ownership");
  let finish: () => void = () => {};
  api.delay = new Promise<void>((resolve) => {
    finish = resolve;
  });
  try {
    await page.evaluate(() => {
      window.dispatchEvent(new Event("focus"));
      window.document.dispatchEvent(new Event("visibilitychange"));
    });
    await expect.poll(() => api.reads.length).toBe(2);
    await expect(document).toContainText("Checkout ownership");
  } finally {
    finish();
  }
});

test("delayed refresh cannot replace a newer saved revision", async ({ page, api }) => {
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await document.getByRole("button", { name: "Edit" }).click();
  await page.getByRole("textbox", { name: "Markdown" }).fill("New document");
  let finish: () => void = () => {};
  api.delay = new Promise<void>((resolve) => {
    finish = resolve;
  });
  try {
    await page.evaluate(() => window.dispatchEvent(new Event("focus")));
    await expect.poll(() => api.reads.length).toBe(2);
    await document.getByRole("button", { name: "Save" }).click();
    await expect(document).toContainText("New document");
    const refreshed = page.waitForResponse(
      (response) =>
        response.request().method() === "GET" && response.url().endsWith("/memory-document"),
    );
    finish();
    await refreshed;
    await expect(document).toContainText("New document");
  } finally {
    finish();
  }
});

test("Markdown renders inertly without loading embedded or linked destinations", async ({
  page,
  api,
}) => {
  api.note = {
    ...api.note,
    can_edit: false,
    markdown:
      "Safe text ![hidden](https://example.test/private) [external](https://example.test) <iframe src='https://example.test'></iframe> <script>alert('unsafe')</script>",
  };
  await page.goto("/?memory&memory_channel=C1");
  const document = documentOf(page);
  await expect(document).toContainText("Safe text");
  await expect(document.locator("img, iframe, a, script")).toHaveCount(0);
  await expect(document.getByRole("button", { name: "Edit" })).toHaveCount(0);
});

test("automatic notes share the editable document and survive turning off learning", async ({
  page,
  api,
}) => {
  api.note.automatic = true;
  api.note.markdown += "\n\n- U7 — The team uses a green label.";
  api.changes[0].source = "automatic";
  await page.route("**/api/channels/C1/automatic-memory", (route) => {
    const req = route.request();
    expect(req.headers()["x-csrf-token"]).toBe("test");
    expect(req.method()).toBe("PUT");
    api.note.automatic = req.postDataJSON().enabled;
    return route.fulfill({ json: { enabled: api.note.automatic } });
  });
  await page.goto("/?memory&memory_channel=C1");
  await expect(page.getByText("Saved automatically by Hoot")).toBeVisible();
  await page.getByRole("button", { name: "Turn off automatic memory" }).click();
  await expect(page.getByText("Automatic memory is off.")).toBeVisible();
  await expect(documentOf(page)).toContainText("The team uses a green label.");
});

test("daily history filters notes and confirms retention and deletion", async ({ page, api }) => {
  api.note.automatic = true;
  const note = {
    id: "a",
    at: "2026-12-22T08:30:00Z",
    text: "Bruno likes rope toys",
    thread: "https://slack.com/archives/C1/p123",
  };
  let entries = [note];
  let days = 365;
  await page.route("**/api/channels/C1/memory-history", async (route) => {
    const req = route.request();
    expect(req.headers()["x-csrf-token"]).toBe("test");
    const input = req.postDataJSON();
    if (req.method() === "PUT") {
      if (input.action === "delete") {
        expect(input.id).toBe(note.id);
        entries = [];
      } else {
        expect(input.previous).toBe(365);
        days = input.days;
      }
      return route.fulfill({ status: 204 });
    }
    return route.fulfill({
      json: {
        channel: "C1",
        days,
        entries: entries.filter((e) => e.text.includes(input.query)),
        more: false,
      },
    });
  });
  await page.goto("/?memory&memory_channel=C1");
  await page.getByRole("button", { name: "Browse history" }).click();
  const history = page.getByRole("region", { name: "Daily history" });
  await expect(history.getByRole("link", { name: "Slack thread" })).toHaveAttribute(
    "href",
    note.thread,
  );
  await history.evaluate((element) => element.scrollIntoView());
  await capture(page, "memory-daily");
  await history.getByRole("searchbox").fill("cats");
  await history.getByRole("button", { name: "Search", exact: true }).click();
  await expect(history).toContainText("No matching notes");
  await history.getByText("Clear search").click();
  await expect(history).toContainText(note.text);
  await history.getByRole("spinbutton").fill("30");
  await history.getByText("Save and delete older notes").click();
  await expect.poll(() => days).toBe(30);
  await history.getByText("Delete note", { exact: true }).click();
  await expect(history).toContainText("Remove this note for everyone?");
  await history.getByText("Confirm deletion").click();
  await expect(history).toContainText("No saved notes yet");
});

test("workspace memory searches previews without opening the first document", async ({
  page,
  api,
}) => {
  await page.goto("/?memory");
  const list = page.getByRole("region", { name: "Channel memory" });
  await expect(list).toContainText("Checkout ownership");
  await expect(list.locator(".memory-stamp")).toContainText("Automatic · v2");
  await expect(list.locator("time")).toHaveAttribute("datetime", "2026-12-20T12:00:00Z");
  await expect(list).not.toContainText("private");
  const search = page.getByRole("searchbox", { name: "Search memories" });
  await search.fill("#operations");
  await expect(list).toContainText("No saved memory");
  await expect(list).not.toContainText("engineering");
  await search.fill("missing");
  await expect(list).toContainText("No matching memories.");
  await search.fill("checkout");
  await expect(list).toContainText("engineering");
  await expect(list).not.toContainText("operations");
  expect(api.reads).toEqual([]);
});
