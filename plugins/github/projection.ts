import { defineRestPlugin } from "../../packages/sdk";
import { coverage, type CoverageReason } from "./coverage";

const REPOSITORIES = 30;
const SEARCH = 10;
const LIST = 20;
const SHOWN = 10;
const FILES = 20;
const CHECKS = 20;
const CHECKS_PAGE = 50;
const EXCERPT_LINES = 120;
const EXCERPT_BYTES = 5000;
const LINE = 500;

export const fullSha = (value: unknown): value is string =>
  typeof value === "string" && /^[0-9a-f]{40}$/.test(value);

export function decimalId(value: unknown): string {
  if (
    (Number.isSafeInteger(value) || typeof value === "string") &&
    /^[1-9]\d{0,19}$/.test(String(value)) &&
    BigInt(value as number | string) <= 18446744073709551615n
  ) {
    return String(value);
  }
  throw new Error("Invalid identifier");
}

/** The first `max` code points of a string, or "" for anything else. */
function clip(value: unknown, max: number) {
  return typeof value === "string" ? Array.from(value).slice(0, max).join("") : "";
}

/** A short string, or null. Nested values never pass through. */
function text(value: unknown, max = 200) {
  return typeof value === "string" ? clip(value, max) : null;
}

function int(value: unknown) {
  return Number.isSafeInteger(value) ? (value as number) : null;
}

function flag(value: unknown) {
  return typeof value === "boolean" ? value : null;
}

function rows(value: unknown, what: string): any[] {
  if (!Array.isArray(value)) throw new Error(`Missing ${what}`);
  return value;
}

function utf8(value: string) {
  let bytes = 0;
  for (const c of value) {
    const cp = c.codePointAt(0)!;
    bytes += cp < 0x80 ? 1 : cp < 0x800 ? 2 : cp < 0x10000 ? 3 : 4;
  }
  return bytes;
}

const brief = (row: any) => ({
  number: int(row?.number),
  title: clip(row?.title, 180),
  state: text(row?.state),
  author: text(row?.user?.login),
  updated: text(row?.updated_at),
});

function list(pulls: boolean) {
  return {
    plan: () => ({ limit: LIST }),
    project: (data: unknown) => {
      const all = rows(data, "list");
      return {
        // The issues endpoint also returns pull requests.
        items: all
          .filter((row) => pulls || row?.pull_request == null)
          .slice(0, SHOWN)
          .map(brief),
        possibly_more: all.length > SHOWN,
      };
    },
  };
}

const detail = {
  project: (row: any) => ({
    summary: brief(row),
    body: clip(row?.body, 2000),
    draft: flag(row?.draft),
    merged: flag(row?.merged),
    head_sha: text(row?.head?.sha),
    base: text(row?.base?.ref),
    changed_files: int(row?.changed_files),
  }),
};

function commit(row: any) {
  return {
    sha: text(row?.sha, 40),
    committed_at: text(row?.commit?.committer?.date),
    title: clip(row?.commit?.message?.split(/[\r\n]/, 1)[0], 200),
  };
}
const file = (row: any) => ({
  path: text(row?.filename, 400),
  status: text(row?.status),
  changes: int(row?.changes),
});
function changes(data: any) {
  const files = rows(data.files, "files");
  return { files: files.slice(0, 30).map(file), more_files: files.length > 30 };
}

export const projections = defineRestPlugin("github", {
  // Apps setup (plugins/github/setup.ts): one page of repositories the saved
  // installation or user grant reaches, in the option contract `{ items, cursor? }`.
  setup_repositories: {
    plan: (args) => ({
      limit: Number.isSafeInteger(args.limit) ? Math.min(args.limit, 100) : 100,
      ...(typeof args.cursor === "string" && /^[1-9][0-9]{0,3}$/.test(args.cursor)
        ? { page: Number(args.cursor) }
        : {}),
    }),
    project: (data, args) => {
      const limit = Number.isSafeInteger(args.limit) ? Math.min(args.limit, 100) : 100;
      const items = rows(data?.repositories, "repositories")
        .map((row) => ({
          full_name: text(row?.full_name, 140),
          description: text(row?.description, 300),
        }))
        .filter((row) => row.full_name !== null)
        .slice(0, limit);
      const page = typeof args.cursor === "string" ? Number(args.cursor) : 1;
      return items.length === limit && page < 100 ? { items, cursor: String(page + 1) } : { items };
    },
  },
  repositories: {
    plan: () => ({ limit: REPOSITORIES }),
    project: (data, args) => {
      const repositories = rows(data?.repositories, "repositories").map((row) => ({
        repo: text(row?.repo, 100),
        default_branch: text(row?.default_branch),
      }));
      return {
        owner: args.owner,
        page: args.page,
        possibly_more: repositories.length === REPOSITORIES,
        repositories,
      };
    },
  },
  search: {
    plan: () => ({ limit: SEARCH }),
    project: (data) => ({
      paths: rows(data?.items, "search")
        .map((row) => text(row?.path, 400))
        .filter((path) => path !== null)
        .slice(0, SEARCH),
      total: int(data?.total_count),
      incomplete: flag(data?.incomplete_results),
    }),
  },
  contents: {
    project: (data, args) => {
      const lines = rows(data?.lines, "lines");
      let text = "";
      let bytes = 0;
      let clipped = false;
      let i = 0;
      while (i < lines.length && i < EXCERPT_LINES && bytes < EXCERPT_BYTES) {
        const line = lines[i++];
        if (typeof line !== "string") throw new Error("Invalid line");
        const part = clip(line, LINE);
        clipped ||= part !== line;
        text += part + "\n";
        bytes += utf8(part) + 1;
      }
      return {
        path: args.path,
        sha: typeof data.sha === "string" ? data.sha : null,
        start_line: args.start,
        text,
        more: i < lines.length,
        long_lines_clipped: clipped,
      };
    },
  },
  pulls: list(true),
  issues: list(false),
  pull: {
    project: (row) => ({
      ...detail.project(row),
      merge_commit_sha: text(row.merge_commit_sha),
      merged_at: text(row.merged_at),
    }),
  },
  commit: {
    project: (row) => ({
      ...commit(row),
      parents: rows(row.parents, "parents")
        .slice(0, 30)
        .map((parent) => text(parent?.sha, 40)),
      ...changes(row),
    }),
  },
  compare: {
    project: (row) => {
      const commits = rows(row.commits, "commits");
      const status = text(row.status);
      return {
        status,
        ahead_by: int(row.ahead_by),
        behind_by: int(row.behind_by),
        base_in_head: status === "ahead" || status === "identical",
        commits: commits.slice(0, 20).map(commit),
        more_commits: commits.length > 20 || (int(row.total_commits) ?? 0) > 20,
        ...changes(row),
      };
    },
  },
  issue: detail,
  files: {
    plan: () => ({ limit: FILES }),
    project: (data) => ({
      files: rows(data, "files").slice(0, FILES).map(file),
      limit: FILES,
    }),
  },
  checks: {
    plan: (args) => ({
      limit: CHECKS_PAGE,
      ...(args.page !== undefined ? { page: args.page } : {}),
      ...(args.filter !== undefined ? { filter: args.filter } : {}),
    }),
    project: (data, args) => {
      const page = args.page ?? 1;
      const filter = args.filter ?? "latest";
      if (!Number.isInteger(page) || page < 1 || page > 10) throw new Error("Invalid page");
      if (filter !== "latest" && filter !== "all") throw new Error("Invalid filter");
      if (page > 1 && !fullSha(args.git_ref))
        throw new Error("Page above 1 requires a 40-character SHA");
      const all = rows(data?.check_runs, "checks");
      let sha: string | null = fullSha(args.git_ref) ? args.git_ref : null;
      for (const row of all) {
        if (!fullSha(row?.head_sha)) throw new Error("Missing check run SHA");
        if (sha === null) sha = row.head_sha;
        else if (sha !== row.head_sha) throw new Error("Check run SHA mismatch");
      }
      const counts = {
        success: 0,
        failure: 0,
        timed_out: 0,
        cancelled: 0,
        skipped: 0,
        neutral: 0,
        action_required: 0,
        stale: 0,
        pending: 0,
        other: 0,
      } as Record<string, number>;
      const mapped = all.map((row) => {
        const entry = {
          id: decimalId(row?.id),
          name: text(row?.name),
          app: text(row?.app?.slug),
          status: text(row?.status),
          conclusion: text(row?.conclusion),
          started: text(row?.started_at),
          completed: text(row?.completed_at),
        };
        const key =
          entry.status !== "completed"
            ? "pending"
            : entry.conclusion && CHECK_CONCLUSIONS.has(entry.conclusion)
              ? entry.conclusion
              : "other";
        counts[key]++;
        return entry;
      });
      const checks = mapped.sort(compareChecks).slice(0, CHECKS);
      const rawTotal = int(data?.total_count);
      const total = rawTotal !== null && rawTotal >= 0 ? rawTotal : null;
      const seen = all.length;
      const offset = (page - 1) * CHECKS_PAGE;
      const reason: CoverageReason | null =
        total === null
          ? "unknown_total"
          : offset + seen < total
            ? "more_pages"
            : seen - counts.success > CHECKS
              ? "row_cap"
              : null;
      const target = sha ? sha.slice(0, 7) : clip(args.git_ref, 200) || "unknown ref";
      const scope = `check runs at ${target}, ${filter === "all" ? "all runs" : "latest only"}${page > 1 ? `, page ${page}` : ""}`;
      return {
        sha,
        page,
        filter,
        ...coverage({ scope, pages: 1, seen, total, reason }),
        counts,
        checks,
      };
    },
  },
});

const CHECK_CONCLUSIONS = new Set([
  "success",
  "failure",
  "timed_out",
  "cancelled",
  "skipped",
  "neutral",
  "action_required",
  "stale",
]);
type CheckKey = {
  id: string;
  status: string | null;
  conclusion: string | null;
  started: string | null;
  completed: string | null;
};
const instant = (value: string | null) => {
  const ms = value ? Date.parse(value) : NaN;
  return Number.isFinite(ms) ? ms : -Infinity;
};
const rankTime = (a: number, b: number) => (a === b ? 0 : b > a ? 1 : -1);
const checkTime = (row: CheckKey) => {
  const done = instant(row.completed);
  return done !== -Infinity ? done : instant(row.started);
};
function compareChecks(a: CheckKey, b: CheckKey) {
  const aSuccess = a.status === "completed" && a.conclusion === "success" ? 1 : 0;
  const bSuccess = b.status === "completed" && b.conclusion === "success" ? 1 : 0;
  if (aSuccess !== bSuccess) return aSuccess - bSuccess;
  const primary = rankTime(checkTime(a), checkTime(b));
  if (primary !== 0) return primary;
  const secondary = rankTime(instant(a.started), instant(b.started));
  if (secondary !== 0) return secondary;
  const [aId, bId] = [BigInt(a.id), BigInt(b.id)];
  return bId > aId ? 1 : bId < aId ? -1 : 0;
}

export const operations = projections.operations!;
export function project(operation: string, data: unknown, args: Record<string, any>) {
  return projections.run({ operation, args, results: [data] });
}
