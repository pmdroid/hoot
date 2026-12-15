// GitHub repository reads. The Rust host checks installation membership,
// validates repositories, paths and refs, decodes files, blocks binary and
// secret content, removes patches and performs every request. This planner
// only picks page sizes and reduces each response to fields safe to share.
import { defineRestPlugin } from "../../packages/sdk";

const REPOSITORIES = 30;
const SEARCH = 10;
const LIST = 20;
const SHOWN = 10;
const FILES = 20;
const CHECKS = 20;
const EXCERPT_LINES = 120;
const EXCERPT_BYTES = 5000;
const LINE = 500;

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

export default defineRestPlugin("github", {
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
    // The host sends at most 121 lines of at most 501 code points, so the
    // excerpt can report a further line and clipped lines accurately.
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
  pull: detail,
  issue: detail,
  files: {
    plan: () => ({ limit: FILES }),
    project: (data) => ({
      files: rows(data, "files")
        .slice(0, FILES)
        .map((row) => ({
          path: text(row?.filename, 400),
          status: text(row?.status),
          changes: int(row?.changes),
        })),
      limit: FILES,
    }),
  },
  checks: {
    plan: () => ({ limit: CHECKS }),
    project: (data) => ({
      total: int(data?.total_count),
      checks: rows(data?.check_runs, "checks")
        .slice(0, CHECKS)
        .map((row) => ({
          name: text(row?.name),
          status: text(row?.status),
          conclusion: text(row?.conclusion),
        })),
    }),
  },
});
