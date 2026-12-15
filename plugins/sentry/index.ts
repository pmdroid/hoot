// Sentry discovery and investigation reads. The Rust host in
// src/providers/sentry.rs owns the credential, every endpoint, the project,
// environment and event identity checks, cursors, time windows and links. It
// passes 64-bit counts and IDs as decimal strings, so this planner never
// converts them to JavaScript numbers. Each handler keeps only fields that are
// safe to share with the whole channel.
import { defineRestPlugin } from "../../packages/sdk";

const text = (value: unknown) => (typeof value === "string" ? value : null);
const ID = /^[1-9][0-9]{0,19}$/;
const COUNT = /^(0|[1-9][0-9]{0,19})$/;
const EVENT = /^[0-9a-fA-F]{32}$/;
const TIME = /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?(Z|[+-]\d\d:\d\d)$/;
const WORD = /^[a-z][a-z_]{0,31}$/;

const id = (value: unknown) => {
  const s = text(value);
  return s !== null && ID.test(s) ? s : null;
};
const count = (value: unknown) => {
  const s = text(value);
  return s !== null && COUNT.test(s) ? s : null;
};
const time = (value: unknown) => {
  const s = text(value);
  return s !== null && TIME.test(s) ? s : null;
};
const word = (value: unknown) => {
  const s = text(value);
  return s !== null && WORD.test(s) ? s : null;
};

// Issue titles may embed exception messages and user data. Report only an
// approved label and never a prefix of the original text.
export function category(issue: any): string {
  const kind = text(issue?.metadata?.type) ?? text(issue?.title)?.split(":", 1)[0];
  switch (kind) {
    case "TimeoutError":
    case "TimeoutException":
    case "ReadTimeout":
    case "ConnectTimeout":
      return "Timeout";
    case "ConnectionError":
    case "ConnectionRefusedError":
      return "Connection error";
    case "TypeError":
      return "Type error";
    case "ReferenceError":
      return "Reference error";
    case "ValueError":
      return "Value error";
    case "KeyError":
      return "Key error";
    case "PermissionError":
      return "Permission error";
    case "DatabaseError":
    case "OperationalError":
      return "Database error";
    default:
      return "Sentry issue";
  }
}

// Symbols, file names, types and releases pass only as short ASCII identifiers.
export function symbol(value: unknown): string {
  const s = text(value) ?? "";
  return s.length <= 120 && !/[^a-zA-Z0-9._$:/ -]/.test(s) ? s : "[redacted]";
}

const line = (value: unknown) =>
  Number.isSafeInteger(value) && (value as number) >= 0 && (value as number) <= 0xffffffff
    ? (value as number)
    : null;

// Up to 12 in-app frames, innermost first, from the innermost exception that
// has any. Variables, source context, absolute paths and modules are dropped.
function frames(event: any) {
  if (!Array.isArray(event?.entries)) throw new Error("missing entries");
  for (const entry of event.entries) {
    if (entry?.type !== "exception") continue;
    if (!Array.isArray(entry.data?.values)) throw new Error("missing exceptions");
    for (const exception of entry.data.values.slice().reverse()) {
      const stack = exception?.stacktrace?.frames;
      if (!Array.isArray(stack)) continue;
      const result = stack
        .slice()
        .reverse()
        .filter((f: any) => f?.inApp === true)
        .slice(0, 12)
        .map((f: any) => ({
          file: symbol(text(f.filename)?.split(/[\\/]/).pop()),
          line: line(f.lineNo),
          function: symbol(f.function),
        }));
      if (result.length) return result;
    }
  }
  return [];
}

function list(value: unknown, what: string): any[] {
  if (!Array.isArray(value)) throw new Error(`invalid ${what}`);
  return value;
}

// Apps setup discovery (plugins/sentry/setup.ts). Each returns one page in the
// option contract `{ items, cursor? }`. Slugs are matched against the source's
// valuePattern by the host, so anything else is dropped there too.
const SLUG = /^[a-z0-9][a-z0-9_-]{0,99}$/;
const ENVIRONMENT = /^[^\s/]{1,64}$/;
const OPTIONS = 100;

function page(input: any, project: (rows: unknown) => { items: unknown[] }) {
  if (Array.isArray(input)) return project(input);
  const result = project(input.rows);
  return {
    ...result,
    ...(input.cursor ? { cursor: input.cursor } : {}),
    complete: result.items.length === input.rows.length,
  };
}
const pagination = (args: Record<string, any>) =>
  typeof args.cursor === "string" ? { cursor: args.cursor } : {};

function slugs(rows: unknown, what: string, args: Record<string, any>) {
  const query = (text(args.query) ?? "").toLowerCase();
  const limit = Number.isSafeInteger(args.limit) ? Math.min(args.limit, OPTIONS) : OPTIONS;
  return {
    items: list(rows, what)
      .map((row: any) => ({ slug: text(row?.slug), name: text(row?.name) ?? text(row?.slug) }))
      .filter((row) => row.slug !== null && SLUG.test(row.slug))
      .filter((row) => !query || `${row.slug} ${row.name}`.toLowerCase().includes(query))
      .slice(0, limit),
  };
}

export default defineRestPlugin("sentry", {
  setup_organizations: {
    plan: (args) => ({
      ...pagination(args),
      limit: Number.isSafeInteger(args.limit) ? args.limit : OPTIONS,
    }),
    project: (input, args) => page(input, (rows) => slugs(rows, "organizations", args)),
  },
  setup_projects: {
    plan: (args) => ({
      ...pagination(args),
      org: String(args.organization ?? ""),
      limit: Number.isSafeInteger(args.limit) ? args.limit : OPTIONS,
      ...(typeof args.query === "string" ? { query: args.query } : {}),
    }),
    project: (input, args) => page(input, (rows) => slugs(rows, "projects", args)),
  },
  setup_environments: {
    plan: (args) => ({
      ...pagination(args),
      org: String(args.organization ?? ""),
      project: String(args.project ?? ""),
      ...(args.limit ? { limit: args.limit } : {}),
    }),
    project: (input) =>
      page(input, (rows) => ({
        items: list(rows, "environments")
          .map((row: any) => text(row?.name))
          .filter((name): name is string => name !== null && ENVIRONMENT.test(name))
          .slice(0, OPTIONS)
          .map((name) => ({ name })),
      })),
  },
  // One organization's project slugs, already validated by the host. Returns
  // matches from `offset` and the index of the first match that did not fit.
  projects: {
    project: (names, args) => {
      const query = text(args.query) ?? "";
      const remaining = Number.isSafeInteger(args.remaining) ? args.remaining : 0;
      const start = Number.isSafeInteger(args.offset) ? args.offset : 0;
      const rows = list(names, "projects");
      const projects: string[] = [];
      for (let i = start; i < rows.length; i++) {
        const name = `${args.org}/${text(rows[i])}`;
        if (!name.toLowerCase().includes(query)) continue;
        if (projects.length >= remaining) return { projects, next: i };
        projects.push(name);
      }
      return { projects, next: null };
    },
  },
  environments: {
    project: (names, args) => ({
      project: args.project,
      environments: list(names, "environments").filter((n) => typeof n === "string"),
    }),
  },
  // The host validated scope, IDs and time-range counts for each row.
  issues: {
    project: (rows) => ({
      issues: list(rows, "issues")
        .slice(0, 5)
        .map((issue: any) => ({
          id: id(issue?.id),
          category: category(issue),
          count: count(issue?.count),
        })),
    }),
  },
  details: {
    project: (issue) => ({
      issue: id(issue?.id),
      category: category(issue),
      level: word(issue?.level),
      status: word(issue?.status),
      first_seen: time(issue?.firstSeen),
      last_seen: time(issue?.lastSeen),
      count: count(issue?.count),
    }),
  },
  stack: {
    project: (event) => ({
      event: EVENT.test(text(event?.eventID) ?? "") ? event.eventID : null,
      in_app_frames: frames(event),
    }),
  },
  events: {
    plan: () => ({ limit: 10 }),
    project: (data) => ({
      events: list(data?.data, "events")
        .slice(0, 10)
        .map((row: any) => ({
          event_id: EVENT.test(text(row?.id) ?? "") ? row.id : null,
          issue_id: id(row?.["issue.id"]),
          timestamp: time(row?.timestamp),
          type: symbol(row?.["error.type"]),
          release: symbol(row?.release),
        })),
    }),
  },
  // The host already kept only releases created inside the requested window.
  releases: {
    plan: () => ({ limit: 25 }),
    project: (rows) => ({
      project_releases: list(rows, "releases")
        .slice(0, 10)
        .map((release: any) => ({
          version:
            typeof release?.version === "string"
              ? Array.from(release.version as string)
                  .slice(0, 100)
                  .join("")
              : null,
          created: time(release?.dateCreated),
        })),
    }),
  },
});
