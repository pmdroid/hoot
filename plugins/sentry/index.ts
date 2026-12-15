import { defineRestPlugin } from "../../packages/sdk";

const text = (s: any) => (typeof s === "string" ? s : null);
function category(issue: any) {
  const kind =
    text(issue.metadata?.type) ?? text(issue.title)?.split(":", 1)[0];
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
function symbol(value: unknown) {
  const s = text(value) ?? "";
  return s.length <= 120 && !/[^a-zA-Z0-9._$:\/ -]/.test(s) ? s : "[redacted]";
}
function frames(data: any) {
  if (!Array.isArray(data.entries)) throw Error("missing entries");
  for (const entry of data.entries) {
    if (entry.type !== "exception") continue;
    if (!Array.isArray(entry.data?.values)) throw Error("missing exceptions");
    for (const ex of entry.data.values.slice().reverse()) {
      const stack = ex.stacktrace?.frames;
      if (!Array.isArray(stack)) continue;
      const result = stack
        .slice()
        .reverse()
        .filter((f: any) => f.inApp === true)
        .slice(0, 12)
        .map((f: any) => ({
          file: symbol(text(f.filename)?.split(/[\\/]/).pop()),
          line:
            Number.isSafeInteger(f.lineNo) && f.lineNo >= 0 ? f.lineNo : null,
          function: symbol(f.function),
        }));
      if (result.length) return result;
    }
  }
  return [];
}
export default defineRestPlugin("sentry", {
  projects: {
    project: (names: string[], a) => {
      const projects: string[] = [];
      for (let i = a.offset; i < names.length; i++) {
        const name = a.org + "/" + names[i];
        if (!name.toLowerCase().includes(a.query.toLowerCase())) continue;
        if (projects.length === a.remaining) return { projects, next: i };
        projects.push(name);
      }
      return { projects, next: null };
    },
  },
  environments: {
    project: (environments, a) => ({ project: a.project, environments }),
  },
  issues: {
    project: (rows) => ({
      issues: rows
        .slice(0, 5)
        .map((i: any) => ({ id: i.id, category: category(i), count: i.count })),
    }),
  },
  details: {
    project: (d) => ({
      issue: d.id,
      category: category(d),
      level: text(d.level),
      status: text(d.status),
      first_seen: text(d.firstSeen),
      last_seen: text(d.lastSeen),
      count: text(d.count),
    }),
  },
  stack: { project: (d) => ({ event: d.eventID, in_app_frames: frames(d) }) },
  events: {
    plan: () => ({
      limit: 10,
      fields: ["id", "issue.id", "timestamp", "error.type", "release"],
    }),
    project: (d) => ({
      events: d.data.slice(0, 10).map((row: any) => ({
        event_id: text(row.id),
        issue_id: text(row["issue.id"]),
        timestamp: text(row.timestamp),
        type: symbol(row["error.type"]),
        release: symbol(row.release),
      })),
    }),
  },
  releases: {
    plan: () => ({ limit: 25 }),
    project: (rows, a) => ({
      project_releases: rows
        .filter(
          (r: any) =>
            typeof r.dateCreated === "string" &&
            /^\d{4}-\d\d-\d\dT/.test(r.dateCreated) &&
            Date.parse(r.dateCreated) >= a.since,
        )
        .slice(0, 10)
        .map((r: any) => ({
          version:
            typeof r.version === "string"
              ? Array.from(r.version).slice(0, 100).join("")
              : null,
          created: r.dateCreated,
        })),
    }),
  },
});
