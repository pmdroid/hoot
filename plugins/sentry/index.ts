import { coverage, iso, resolveWindow } from "../window";
import {
  definePlugin,
  defineRestPlugin,
  mcp,
  type Invocation,
  type Step,
} from "../../packages/sdk";
const text = (value: unknown) => (typeof value === "string" ? value : null);
const hasControls = (value: string) =>
  Array.from(value).some((ch) => {
    const code = ch.codePointAt(0)!;
    return code < 0x20 || (code >= 0x7f && code <= 0x9f);
  });
export const VERSION = new RegExp(String.raw`^(?!\.\.?$)[^/\\\x00-\x1f\x7f-\x9f]{1,200}$`, "u");
const versionOf = (value: unknown) =>
  typeof value === "string" && VERSION.test(value) ? value : null;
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

function mcpData(reply: unknown): any {
  const result = mcp.result(reply) as any;
  if (result.structuredContent && typeof result.structuredContent === "object")
    return result.structuredContent;
  const blocks = Array.isArray(result.content) ? result.content : [];
  const block = blocks.find((item: any) => item?.type === "text");
  if (typeof block?.text !== "string") throw new Error("Invalid Sentry MCP response");
  try {
    return JSON.parse(block.text);
  } catch {
    throw new Error("Invalid Sentry MCP response");
  }
}

// Apps setup discovery (plugins/sentry/setup.ts). Each returns one page in the
// option contract `{ items, cursor? }`. Slugs are matched against the source's
// valuePattern by the host, so anything else is dropped there too.
const SLUG = /^[a-z0-9][a-z0-9_-]{0,99}$/;
const ENVIRONMENT = /^[^\s/]{1,64}$/;
const OPTIONS = 100;

function nextCursor(header: string) {
  const next = header
    .split(",")
    .map((entry) => {
      const attributes = new Map<string, string>();
      for (const attr of entry.split(";").slice(1)) {
        const match = /^([^=]+)=(?:"([^"]*)"|([^"]*))$/.exec(attr.trim());
        if (match) attributes.set(match[1], match[2] ?? match[3]);
      }
      return attributes;
    })
    .find((attrs) => attrs.get("rel") === "next" && attrs.get("results") === "true");
  if (!next) return undefined;
  const cursor = next.get("cursor") ?? "";
  check(cursor && encodeURIComponent(cursor).replace(/%../g, "x").length <= 512);
  return cursor;
}

function page(input: any, project: (rows: unknown) => { items: unknown[] }) {
  if (Array.isArray(input)) return project(input);
  const result = project(input.rows);
  const cursor = nextCursor(input.links ?? "") ?? input.cursor;
  return {
    ...result,
    ...(cursor ? { cursor } : {}),
    complete: result.items.length === input.rows.length,
  };
}
const pagination = (args: Record<string, any>): Record<string, string> =>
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

const projection = defineRestPlugin("sentry", {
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
      first_release: versionOf(issue?.firstRelease?.version),
      last_release: versionOf(issue?.lastRelease?.version),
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

function check(ok: unknown): asserts ok {
  if (!ok) throw new Error("Invalid scope or response");
}
const segment = (x: unknown): x is string =>
  typeof x === "string" && /^[A-Za-z0-9._-]{1,64}$/.test(x) && x !== "." && x !== "..";
const organization = (x: unknown) => segment(x) && !/[._]/.test(x);
const decimal = (n: unknown) => {
  const s = Number.isSafeInteger(n) ? String(n) : text(n);
  return s && COUNT.test(s) && (s.length < 20 || s <= "18446744073709551615") ? s : null;
};
function positive(n: unknown) {
  const value = decimal(n);
  check(value && value !== "0");
  return value;
}
const done = (data: unknown, link = ""): Step => ({ done: { data, link } });

const MCP_SETUP = {
  setup_organizations: "find_organizations",
  setup_projects: "find_projects",
} as const;

function setupMcp({ operation, args, results }: Invocation): Step {
  check(operation === "setup_organizations" || operation === "setup_projects");
  const cursor = typeof args.cursor === "string" ? args.cursor : undefined;
  if (cursor !== undefined)
    check(cursor.length > 0 && cursor.length <= 4096 && !hasControls(cursor));
  const query = typeof args.query === "string" ? args.query : undefined;
  if (query !== undefined) check(query.length <= 256 && !hasControls(query));
  if (!results.length) {
    if (operation === "setup_organizations") {
      const variables = { ...(cursor ? { cursor } : {}), ...(query ? { query } : {}) };
      return {
        call: {
          operation,
          params: {},
          query: {},
          body: mcp.callTool(MCP_SETUP.setup_organizations, variables).body,
        },
      } as Step;
    }
    const organizationSlug = text(args.organization) ?? "";
    check(segment(organizationSlug) && organization(organizationSlug));
    const variables = {
      organizationSlug,
      ...(cursor ? { cursor } : {}),
      ...(query ? { query } : {}),
    };
    return {
      call: {
        operation,
        params: {},
        query: {},
        body: mcp.callTool(MCP_SETUP.setup_projects, variables).body,
      },
    } as Step;
  }
  const payload = mcpData(results[0]);
  const limit = Number.isSafeInteger(args.limit)
    ? Math.min(args.limit as number, OPTIONS)
    : OPTIONS;
  const lower = (query ?? "").toLowerCase();
  const rows =
    operation === "setup_organizations"
      ? list(payload?.organizations, "organizations")
          .map((row: any) => text(row?.slug))
          .filter(
            (slug): slug is string =>
              slug !== null &&
              SLUG.test(slug) &&
              organization(slug) &&
              (!lower || slug.toLowerCase().includes(lower)),
          )
      : list(payload?.projects, "projects")
          .map((row: any) => text(row?.slug))
          .filter(
            (slug): slug is string =>
              slug !== null && SLUG.test(slug) && (!lower || slug.toLowerCase().includes(lower)),
          );
  const items = rows.slice(0, limit).map((slug) => ({ slug, name: slug }));
  check(typeof payload?.hasMore === "boolean");
  const next = payload.hasMore ? text(payload?.nextCursor) : null;
  check(
    !payload.hasMore ||
      (next !== null && next.length > 0 && next.length <= 4096 && !hasControls(next)),
  );
  const complete = next === null && rows.length <= limit;
  return done(next === null ? { items, complete } : { items, cursor: next, complete });
}

function scoped({ resource, operation, args, results, now, links = [] }: Invocation): Step {
  check(resource && Number.isSafeInteger(now));
  if (operation === "verify")
    resource = { ...args, project_id: args.project_id || "0" } as Record<string, string>;
  const all = resource.project_id === "*";
  let index = 0;
  // Replay only the deterministic prefix of this read. A missing page
  // suspends the planner until the broker supplies its checked response.
  function read(
    name: string,
    params: Record<string, string>,
    query: Record<string, string | number | string[]> = {},
  ) {
    if (index === results.length) {
      if (name === "organizations" || name === "projects") {
        const cursor = typeof query.cursor === "string" ? query.cursor : undefined;
        const variables =
          name === "organizations"
            ? cursor
              ? { cursor }
              : {}
            : { organizationSlug: params.org, ...(cursor ? { cursor } : {}) };
        const tool = name === "organizations" ? "find_organizations" : "find_projects";
        throw new RequestStep({
          call: {
            operation: name,
            params: {},
            query: {},
            body: mcp.callTool(tool, variables).body,
          },
        });
      }
      throw new RequestStep({ call: { operation: name, params, query, body: null } });
    }
    return results[index++];
  }
  function directory(name: string, params: Record<string, string>) {
    const values = new Set<string>();
    let cursor = "";
    for (let page = 0; page < 20; page++) {
      const response = read(name, params, cursor ? { cursor } : {});
      const hosted = name === "organizations" || name === "projects";
      const data = hosted ? mcpData(response) : response;
      const rows =
        name === "organizations"
          ? list(data?.organizations, "organizations")
          : name === "projects"
            ? list(data?.projects, "projects")
            : list(data, name);
      for (const row of rows) {
        const value = name === "environments" ? row.name : row.slug;
        check(typeof value === "string");
        if (
          segment(value) &&
          (name !== "organizations" || organization(value)) &&
          (name !== "environments" || value !== "None")
        )
          values.add(value);
      }
      check(values.size <= 2000);
      if (hosted) {
        check(typeof data?.hasMore === "boolean");
        const next = data.hasMore ? text(data?.nextCursor) : null;
        if (data.hasMore)
          check(
            next !== null &&
              next.length > 0 &&
              next.length <= 512 &&
              !hasControls(next) &&
              encodeURIComponent(next).replace(/%../g, "x").length <= 512,
          );
        cursor = next ?? "";
      } else cursor = nextCursor(links[index - 1] ?? "") ?? "";
      if (!cursor) return [...values].sort();
    }
    throw new Error("Incomplete directory");
  }
  if (operation === "configure" || (operation === "verify" && all)) {
    if (args.target === "all" || all) {
      if (!all) check(args.org == null && args.project == null && args.environment == null);
      for (const org of directory("organizations", {}).slice(0, 20)) {
        if (directory("projects", { org }).length)
          return done({ org: "*", project: "*", environment: "*", project_id: "*" });
      }
      throw new Error("No accessible projects");
    }
    check(args.target == null);
    const scope: Record<string, string> = {};
    for (const field of ["org", "project", "environment"]) {
      const value = args[field];
      if (value != null) {
        check(
          segment(value) &&
            (field !== "org" || organization(value)) &&
            (field !== "environment" || value !== "None"),
        );
        scope[field] = value;
      } else {
        const options = directory(
          field === "org" ? "organizations" : field === "project" ? "projects" : "environments",
          scope,
        );
        check(options.length);
        if (options.length > 1) return done({ choose: field, options, scope });
        scope[field] = options[0];
      }
    }
    const step = scoped({
      operation: "verify",
      args: scope,
      results: results.slice(index),
      resource: {},
      now,
    });
    if ("done" in step) return done({ ...scope, ...(step.done.data as object) });
    return step;
  }
  if (!all)
    check(
      organization(resource.org) &&
        segment(resource.project) &&
        segment(resource.environment) &&
        resource.environment !== "None" &&
        (operation === "verify" || positive(resource.project_id)),
    );
  if (operation === "projects") {
    const orgs = all ? directory("organizations", {}) : [resource.org];
    const [start, offset] = (args.after ?? "0:0").split(":").map(Number);
    check(
      (args.after ?? "0:0") === start + ":" + offset &&
        start >= 0 &&
        start <= orgs.length &&
        offset >= 0 &&
        offset <= 2000,
    );
    const projects: string[] = [];
    for (let i = start; i < orgs.length; i++) {
      if (i - start >= 5) return done({ projects, next_cursor: i + ":0" });
      const org = orgs[i];
      const names = all ? directory("projects", { org }) : [resource.project];
      for (let j = i === start ? offset : 0; j < names.length; j++) {
        const name = org + "/" + names[j];
        if (!name.toLowerCase().includes((args.query ?? "").toLowerCase())) continue;
        if (projects.length === 25) return done({ projects, next_cursor: i + ":" + j });
        projects.push(name);
      }
    }
    return done({ projects, next_cursor: null });
  }
  const fixed = resource.org + "/" + resource.project;
  const name = all ? args.project : fixed;
  check(
    typeof name === "string" && (operation === "verify" || !args.project || args.project === name),
  );
  const [org, project] = name.split("/");
  check(organization(org) && segment(project) && name === org + "/" + project);
  const params = { org, project };
  if (operation === "environments")
    return done({
      project: name,
      environments: all ? directory("environments", params) : [resource.environment],
    });
  const environment = all ? args.environment : resource.environment;
  if (!["releases", "release", "deploys"].includes(operation))
    check(
      segment(environment) &&
        environment !== "None" &&
        (!args.environment || args.environment === environment),
    );
  const history =
    operation === "events" || operation === "releases"
      ? resolveWindow(args, now!, operation === "events" ? 1440 : 43200)
      : undefined;
  let projectId = resource.project_id;
  if (all || operation === "verify") {
    const target = read("resolve", params);
    check(target.slug === project && target.organization.slug === org);
    projectId = positive(target.id);
    check(all || !args.project_id || resource.project_id === projectId);
  }
  if (operation === "verify")
    check(read("environment", { ...params, environment }).name === environment);
  const base = "https://" + org + ".sentry.io/";
  const suffix = "/?project=" + projectId;
  const scopedSuffix = suffix + "&environment=" + environment;
  const issueLink = (id: string) => base + "issues/" + id + scopedSuffix;
  const minutes = operation === "verify" ? 1 : args.minutes;
  const end = history?.end ?? Math.floor(now! / 1000) * 1000;
  const start = history?.start ?? end - minutes * 60000;
  const window = () => ({ project: projectId, environment, start: iso(start), end: iso(end) });
  function identity(row: any) {
    check(
      row.project.id === projectId &&
        row.project.slug === project &&
        (row.environment === undefined || row.environment === environment),
    );
    check(typeof row.id === "string");
    return positive(row.id);
  }
  function reduce(data: any) {
    const step = projection.run({ operation, args, results: [data] });
    check("done" in step);
    return step.done.data;
  }
  switch (operation) {
    case "verify":
    case "issues": {
      check(Number.isInteger(minutes) && minutes >= 1 && minutes <= 60);
      const rows = read(
        "issues",
        { org },
        { ...window(), query: "", sort: "date", limit: operation === "verify" ? 1 : 5 },
      );
      const issues = list(rows, "issues")
        .slice(0, 5)
        .map((row) => {
          const id = identity(row);
          const count = decimal(row.count);
          check(count);
          return all
            ? { id, count, category: category(row) }
            : { id, count, title: category(row), citation: issueLink(id) };
        });
      if (operation === "verify") return done({ project_id: projectId });
      const range = { from: iso(start), to: iso(end), issues };
      return all
        ? done({ ...range, project: name, environment }, base + "issues" + scopedSuffix)
        : done({ ...range, source: "sentry_list_issues", minutes });
    }
    case "details": {
      const row = read(operation, { org, issue: positive(args.issue_id) }, { environment });
      check(identity(row) === args.issue_id);
      return done(reduce({ ...row, count: decimal(row.count) }), issueLink(row.id));
    }
    case "stack": {
      check(EVENT.test(args.event_id));
      const issue = positive(args.issue_id);
      const row = read(operation, { ...params, event: args.event_id }, { environment });
      const tags = list(row.tags, "tags").filter((t) => t.key === "environment");
      check(
        row.groupID === issue &&
          row.eventID === args.event_id &&
          tags.length &&
          tags.every((t) => t.value === environment),
      );
      return done(reduce(row), issueLink(issue));
    }
    case "events": {
      const result = read(
        operation,
        { org },
        {
          ...window(),
          dataset: "errors",
          query: args.query,
          sort: "-timestamp",
          per_page: 10,
          field: ["id", "issue.id", "timestamp", "error.type", "release"],
        },
      );
      const data = list(result.data, "events")
        .slice(0, 10)
        .map((row) => {
          check(
            (row.environment === undefined || row.environment === environment) &&
              (row["project.id"] === undefined || decimal(row["project.id"]) === projectId),
          );
          return { ...row, "issue.id": decimal(row["issue.id"]) };
        });
      const matches = data.filter((row) => {
        const ms = Date.parse(time(row.timestamp) ?? "");
        return ms >= start && ms < end;
      });
      const partial =
        matches.length !== data.length ||
        data.length === 10 ||
        !!nextCursor(links[index - 1] ?? "");
      return done(
        {
          ...(reduce({ data: matches }) as object),
          project: name,
          environment,
          source:
            history!.mode === "absolute" ? "sentry_search_events_range" : "sentry_search_events",
          coverage: coverage(
            history!,
            matches.map((row) => Date.parse(row.timestamp)),
            partial,
          ),
        },
        base + "issues" + scopedSuffix,
      );
    }
    case "release":
    case "deploys": {
      const version = versionOf(args.version);
      check(version);
      const release = read("release", { ...params, version });
      check(release?.version === version);
      const link = base + "releases" + suffix;
      const visible = (row: any) =>
        typeof row?.environment === "string" &&
        ENVIRONMENT.test(row.environment) &&
        (all || row.environment === environment);
      if (operation === "deploys") {
        const deploys = list(read("deploys", { org, version }), "deploys")
          .filter(visible)
          .slice(0, 10)
          .map((row) => ({
            environment: row.environment,
            started: time(row.dateStarted),
            finished: time(row.dateFinished),
          }));
        return done({ deploys, deployment_unknown: !deploys.some((row) => row.finished) }, link);
      }
      const commit = release.lastCommit;
      const repository = text(commit?.repository?.name);
      const sha = text(commit?.id);
      const last_commit =
        sha &&
        /^[0-9a-f]{7,40}$/.test(sha) &&
        repository &&
        /^[A-Za-z0-9._-]{1,100}(?:\/[A-Za-z0-9._-]{1,100})?$/.test(repository)
          ? { sha, repository }
          : null;
      const deploy = release.lastDeploy;
      return done(
        {
          version,
          created: time(release.dateCreated),
          released: time(release.dateReleased),
          last_commit,
          revision_unknown: last_commit === null,
          last_deploy: visible(deploy)
            ? { environment: deploy.environment, finished: time(deploy.dateFinished) }
            : null,
          commit_count: line(release.commitCount),
          first_event: time(release.firstEvent),
          last_event: time(release.lastEvent),
        },
        link,
      );
    }
    case "releases": {
      // Project releases have no absolute filter. Follow bounded pages by
      // cursor only, never the URL supplied by the provider.
      const rows = [];
      let cursor = "";
      let partial = false;
      for (let page = 0; page < 4; page++) {
        const query: Record<string, string | number> = { per_page: 25 };
        if (cursor) query.cursor = cursor;
        const batch = list(read(operation, params, query), "releases");
        for (const row of batch) {
          const date = Date.parse(time(row.dateCreated) ?? "");
          if (!Number.isFinite(date)) partial = true;
          else if (date >= start && date < end) rows.push({ ...row, dateCreated: iso(date) });
        }
        const next = nextCursor(links[index - 1] ?? "");
        if (!next) {
          if (batch.length >= 25 && !links[index - 1]) partial = true;
          break;
        }
        if (rows.length >= 10 || page === 3 || history!.mode === "relative") {
          partial = true;
          break;
        }
        cursor = next;
      }
      return done(
        {
          ...(reduce(rows) as object),
          project: name,
          source:
            history!.mode === "absolute" ? "sentry_list_releases_range" : "sentry_list_releases",
          coverage: coverage(
            history!,
            rows.slice(0, 10).map((row) => Date.parse(row.dateCreated)),
            partial || rows.length > 10,
          ),
        },
        base + "releases" + suffix,
      );
    }
    default:
      throw new Error("Unsupported operation");
  }
}

class RequestStep {
  constructor(readonly step: Step) {}
}

export default definePlugin({
  id: "sentry",
  operations: [...projection.operations!, "release", "deploys", "configure", "verify"],
  run(input) {
    if (input.operation === "citation") {
      const match =
        /^https:\/\/([A-Za-z0-9-]{1,64})\.sentry\.io\/(issues|releases)(?:\/(\d+))?\/\?project=(\d+)(?:&environment=([a-zA-Z0-9._-]{1,64}))?$/.exec(
          input.args.url,
        );
      check(match && input.resource);
      const [, org, path, id, project, env] = match;
      const r = input.resource;
      check(positive(project) && (!env || (segment(env) && env !== "None")));
      check(
        r.project_id === "*" ||
          (org === r.org && project === r.project_id && (!env || env === r.environment)),
      );
      if (path === "releases") {
        check(!env && !id);
        return done({ label: "Sentry releases" });
      }
      if (id) {
        check(env);
        return done({ label: "Sentry #" + positive(id) });
      }
      return done({ label: "Sentry issues" });
    }
    if (
      !input.resource &&
      (input.operation === "setup_organizations" || input.operation === "setup_projects")
    )
      return setupMcp(input);
    if (!input.resource) return projection.run(input);
    try {
      return scoped(input);
    } catch (error) {
      if (error instanceof RequestStep) return error.step;
      throw error;
    }
  },
});
