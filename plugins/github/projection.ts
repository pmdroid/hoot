import { defineRestPlugin } from "../../packages/sdk";
import { absoluteRange, iso } from "../window";
import { coverage, type CoverageReason } from "./coverage";
import { redact } from "./redact";

const REPOSITORIES = 30;
const SEARCH = 10;
const LIST = 20;
const SHOWN = 10;
const FILES = 20;
const CHECKS = 20;
const CHECKS_PAGE = 50;
const WORKFLOWS = 30,
  RUNS = 30,
  RUNS_PAGE = 50;
const COMMITS = 30;
const COMMIT_PULLS = 10;
const STATUS_PAGE = 100;
const STATUS_CONTEXTS = 30;
const ANNOTATION_PAGE = 50;
const ANNOTATIONS = 20;
const SEARCH_ISSUES = 20;
const ISSUE_EXCERPT = 300;
const COMMENTS = 20;
const COMMENT_EXCERPT = 500;
const LABELS = 100;
const MILESTONES = 30;
const RELEASES = 30;
const DEPLOYMENTS = 30;
const DEPLOYMENT_STATUSES = 20;
const DEPLOYMENT_STATUS_PAGE = 100;
const same = (a: unknown, b: string) =>
  typeof a === "string" && a.toLowerCase() === b.toLowerCase();
const when = (value: unknown) => {
  const ms = Date.parse(typeof value === "string" ? value : "");
  return Number.isFinite(ms) ? ms : -Infinity;
};
const newest = (
  a: { id?: string | null; created: string | null },
  b: { id?: string | null; created: string | null },
) => {
  const byTime = when(b.created) - when(a.created);
  if (byTime !== 0) return byTime;
  if (!a.id || !b.id) return 0;
  const [ai, bi] = [BigInt(a.id), BigInt(b.id)];
  return bi > ai ? 1 : bi < ai ? -1 : 0;
};
const EXCERPT_LINES = 120;
const EXCERPT_BYTES = 5000;
const LINE = 500;

export const fullSha = (value: unknown): value is string =>
  typeof value === "string" && /^[0-9a-f]{40}$/.test(value);

export function path(value: unknown): value is string {
  return (
    typeof value === "string" &&
    value.length <= 400 &&
    encodeURIComponent(value).replace(/%../g, "x").length <= 400 &&
    value
      .split("/")
      .every(
        (p) =>
          p &&
          p !== "." &&
          p !== ".." &&
          !/[\\\p{Cc}]/u.test(p) &&
          !/^(?:\.git|\.npmrc|\.netrc|id_rsa|id_ed25519|credentials)$|^\.env|\.(?:key|pem)$/i.test(
            p,
          ),
      )
  );
}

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
const releaseRow = (row: any) => ({
  id: decimalId(row?.id),
  tag: text(row?.tag_name, 100),
  name: text(row?.name, 200),
  draft: flag(row?.draft),
  prerelease: flag(row?.prerelease),
  created: text(row?.created_at),
  published: text(row?.published_at),
  target: text(row?.target_commitish),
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
      return (data.more ?? items.length === limit) && page < 100
        ? { items, cursor: String(page + 1) }
        : { items };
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
      requested_reviewers: (Array.isArray(row?.requested_reviewers) ? row.requested_reviewers : [])
        .slice(0, 10)
        .map((user: any) => text(typeof user === "string" ? user : user?.login, 100))
        .filter((login: string | null): login is string => login !== null),
      requested_teams: (Array.isArray(row?.requested_teams) ? row.requested_teams : [])
        .slice(0, 10)
        .map((team: any) => text(typeof team === "string" ? team : team?.slug, 100))
        .filter((slug: string | null): slug is string => slug !== null),
      head_ref: text(row?.head?.ref),
      mergeable: flag(row?.mergeable),
      mergeable_state: text(row?.mergeable_state),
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
  commits: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 20) throw new Error("Invalid page");
      if (!fullSha(args.tip_sha)) throw new Error("Missing tip SHA");
      const tip = args.tip_sha;
      const since = text(args.since, 32);
      const until = text(args.until, 32);
      const path = typeof args.path === "string" ? text(args.path, 400) : null;
      const all = rows(data, "commits");
      const commits = all.slice(0, COMMITS).map((row) => {
        if (!fullSha(row?.sha)) throw new Error("Missing commit SHA");
        const parents = rows(row?.parents, "parents")
          .slice(0, 4)
          .map((parent: any) => {
            if (!fullSha(parent?.sha)) throw new Error("Missing parent SHA");
            return parent.sha;
          });
        const message = typeof row?.commit?.message === "string" ? row.commit.message : "";
        return {
          sha: row.sha,
          parents,
          title: clip(message.split(/\r?\n/, 1)[0], 200),
          committed: text(row?.commit?.committer?.date),
          authored: text(row?.commit?.author?.date),
          author: text(row?.author?.login),
        };
      });
      const reason: CoverageReason | null =
        all.length > COMMITS ? "row_cap" : all.length === COMMITS ? "more_pages" : null;
      const interval = since !== null && until !== null ? `${since}..${until}` : "no time window";
      const pathPart = path !== null ? `, path ${clip(path, 100)}` : "";
      const pagePart = page > 1 ? `, page ${page}` : "";
      const scope = clip(
        `commits at ${tip} in ${clip(args.repo, 60)}${pagePart}${pathPart}, ${interval} (committer time)`,
        300,
      );
      return {
        tip_sha: tip,
        since,
        until,
        time_field: "commit",
        path,
        page,
        ...coverage({ scope, pages: 1, seen: all.length, total: null, reason }),
        commits,
      };
    },
  },
  commit_pulls: {
    project: (data, args) => {
      const raw = rows(data, "pull_requests");
      const owner = text(args.owner, 100);
      const repo = text(args.repo, 100);
      if (owner === null || repo === null) throw new Error("Missing repository");
      const full = `${owner}/${repo}`;
      if (typeof args.sha !== "string" || !/^[0-9a-f]{7,40}$/.test(args.sha))
        throw new Error("Invalid commit SHA");
      const sha = args.sha;
      const repoName = (value: any): string | null => {
        if (typeof value?.full_name === "string") return value.full_name;
        const login = value?.owner?.login;
        return typeof login === "string" && typeof value?.name === "string"
          ? `${login}/${value.name}`
          : null;
      };
      let other_repository = 0;
      const rowsOut: any[] = [];
      for (const pr of raw) {
        const baseRepo = repoName(pr?.base?.repo);
        if (baseRepo === null || !same(baseRepo, full)) {
          other_repository++;
          continue;
        }
        const headRepo = repoName(pr?.head?.repo);
        const merge = fullSha(pr?.merge_commit_sha) ? pr.merge_commit_sha : null;
        rowsOut.push({
          number: int(pr?.number),
          title: clip(pr?.title, 200),
          state: text(pr?.state),
          merged: flag(pr?.merged),
          merged_at: text(pr?.merged_at),
          base: text(pr?.base?.ref),
          merge_commit_sha: merge,
          from_fork: headRepo !== null && !same(headRepo, full),
          relation:
            merge !== null && merge.startsWith(sha.toLowerCase()) ? "merge_commit" : "contained",
        });
      }
      const reason: CoverageReason | null = rowsOut.length > COMMIT_PULLS ? "row_cap" : null;
      const scope = clip(`pull requests for commit ${sha} in ${full}`, 300);
      return {
        sha,
        other_repository,
        ...coverage({
          scope,
          pages: 1,
          seen: raw.length,
          total: raw.length,
          reason,
        }),
        pull_requests: rowsOut.slice(0, COMMIT_PULLS),
      };
    },
  },
  annotations: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 5) throw new Error("Invalid page");
      if (typeof args.check_run_id !== "string" || !/^[1-9][0-9]{0,19}$/.test(args.check_run_id))
        throw new Error("Invalid check run ID");
      const all = rows(data, "annotations");
      const rank = (level: string) => (level === "failure" ? 0 : level === "warning" ? 1 : 2);
      const mapped = all.map((row, index) => {
        const level = text(row?.annotation_level, 20);
        if (level !== "failure" && level !== "warning" && level !== "notice")
          throw new Error("Invalid annotation level");
        const title = redact(typeof row?.title === "string" ? row.title : "");
        const message = redact(typeof row?.message === "string" ? row.message : "");
        return {
          rank: rank(level),
          index,
          redactions: title.redactions + message.redactions,
          row: {
            level,
            path: path(row?.path) ? row.path : null,
            start_line: int(row?.start_line),
            end_line: int(row?.end_line),
            title: clip(title.text, 200),
            message: clip(message.text, 500),
          },
        };
      });
      mapped.sort((a, b) => a.rank - b.rank || a.index - b.index);
      const shown = mapped.slice(0, ANNOTATIONS);
      const reason: CoverageReason | null =
        all.length >= ANNOTATION_PAGE ? "more_pages" : all.length > ANNOTATIONS ? "row_cap" : null;
      const scope = clip(
        `annotations for check run ${args.check_run_id} in ${clip(args.repo, 80) || "repo"}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        check_run_id: args.check_run_id,
        page,
        ...coverage({ scope, pages: 1, seen: all.length, total: null, reason }),
        redactions: shown.reduce((sum, item) => sum + item.redactions, 0),
        annotations: shown.map((item) => item.row),
      };
    },
  },
  statuses: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 5) throw new Error("Invalid page");
      if (typeof args.sha !== "string" || !/^[0-9a-f]{7,40}$/.test(args.sha))
        throw new Error("Invalid commit SHA");
      const all = rows(data, "statuses");
      const groups = new Map<string, any[]>();
      for (const row of all) {
        const context = text(row?.context, 200);
        if (context === null) throw new Error("Missing status context");
        const list = groups.get(context) ?? [];
        list.push(row);
        groups.set(context, list);
      }
      const time = (row: any) => {
        const ms = Date.parse(text(row?.updated_at) ?? text(row?.created_at) ?? "");
        return Number.isFinite(ms) ? ms : -Infinity;
      };
      const counts = { success: 0, failure: 0, error: 0, pending: 0 };
      const contexts = [];
      for (const [context, list] of groups) {
        list.sort((a, b) => time(b) - time(a));
        const newest = list[0];
        const state = text(newest?.state, 40);
        if (state === null) throw new Error("Missing status state");
        if (state === "success" || state === "failure" || state === "error" || state === "pending")
          counts[state]++;
        const earlier: string[] = [];
        for (const row of list.slice(1)) {
          const older = text(row?.state, 40);
          if (older !== null && older !== state && !earlier.includes(older) && earlier.length < 3)
            earlier.push(older);
        }
        const oldest = list[list.length - 1];
        contexts.push({
          context,
          state,
          updated: text(newest?.updated_at ?? newest?.created_at),
          created: text(oldest?.created_at ?? oldest?.updated_at),
          earlier_states: earlier,
        });
      }
      const reason: CoverageReason | null =
        all.length >= STATUS_PAGE
          ? "more_pages"
          : contexts.length > STATUS_CONTEXTS
            ? "row_cap"
            : null;
      const scope = clip(
        `commit statuses for ${args.sha} in ${clip(args.repo, 80) || "repo"}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        sha: args.sha,
        page,
        ...coverage({ scope, pages: 1, seen: all.length, total: null, reason }),
        counts,
        contexts: contexts.slice(0, STATUS_CONTEXTS),
      };
    },
  },
  search_issues: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 50) throw new Error("Invalid page");
      const raw = rows(data?.items, "issues");
      const totalRaw = int(data?.total_count);
      const total = totalRaw !== null && totalRaw >= 0 ? totalRaw : null;
      const incomplete = data?.incomplete_results === true;
      const more =
        total === null
          ? raw.length >= SEARCH_ISSUES
          : (page - 1) * SEARCH_ISSUES + raw.length < total;
      const reason: CoverageReason | null =
        total !== null && total > 1000
          ? "search_cap"
          : incomplete
            ? "incomplete"
            : raw.length > SEARCH_ISSUES
              ? "row_cap"
              : more
                ? "more_pages"
                : null;
      const time_field = text(args.time_field, 20);
      const start = text(args.start, 32);
      const end = text(args.end, 32);
      const is_pr = args.kind === "pr";
      const rowsOut = [];
      for (const row of raw) {
        if (is_pr ? row?.pull_request == null : row?.pull_request != null) continue;
        const labels: string[] = [];
        if (Array.isArray(row?.labels))
          for (const label of row.labels) {
            const name = text(label?.name, 50);
            if (name !== null && labels.length < 5) labels.push(name);
          }
        if (is_pr) {
          rowsOut.push({
            number: int(row?.number),
            title: clip(row?.title, 200),
            state: text(row?.state),
            draft: flag(row?.draft),
            author: text(row?.user?.login),
            created: text(row?.created_at),
            updated: text(row?.updated_at),
            closed: text(row?.closed_at),
            merged_at: text(row?.pull_request?.merged_at ?? row?.merged_at),
            labels,
          });
        } else {
          const body = redact(typeof row?.body === "string" ? row.body : "");
          rowsOut.push({
            number: int(row?.number),
            title: clip(row?.title, 200),
            state: text(row?.state),
            author: text(row?.user?.login),
            created: text(row?.created_at),
            updated: text(row?.updated_at),
            closed: text(row?.closed_at),
            comments: int(row?.comments),
            labels,
            excerpt: clip(body.text, ISSUE_EXCERPT),
          });
        }
      }
      const scopeParts = [
        `${is_pr ? "pull request" : "issue"} search in ${clip(args.owner, 60)}/${clip(args.repo, 60)}`,
      ];
      if (typeof args.text === "string") scopeParts.push(`for "${clip(args.text, 60)}"`);
      if (time_field !== null && start !== null && end !== null)
        scopeParts.push(`${time_field} ${start}..${end}`);
      if (page > 1) scopeParts.push(`page ${page}`);
      const common = {
        page,
        time_field:
          time_field === "created" || time_field === "updated" || time_field === "merged"
            ? time_field
            : null,
        start,
        end,
        ...coverage({
          scope: clip(scopeParts.join(", "), 300),
          pages: 1,
          seen: raw.length,
          total,
          reason,
        }),
      };
      return is_pr
        ? { ...common, pull_requests: rowsOut.slice(0, SEARCH_ISSUES) }
        : { ...common, issues: rowsOut.slice(0, SEARCH_ISSUES) };
    },
  },
  reviews: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 20) throw new Error("Invalid page");
      const raw = rows(data, "reviews");
      const rowsOut = raw.slice(0, 30).map((row) => {
        const body = redact(typeof row?.body === "string" ? row.body : "");
        return {
          id: decimalId(row?.id),
          author: text(row?.user?.login),
          state: text(row?.state, 40),
          submitted: text(row?.submitted_at),
          commit: text(row?.commit_id, 40),
          excerpt: clip(body.text, ISSUE_EXCERPT),
        };
      });
      const reason: CoverageReason | null =
        raw.length > 30 ? "row_cap" : raw.length === 30 ? "more_pages" : null;
      const scope = clip(
        `reviews on ${clip(args.owner, 60)}/${clip(args.repo, 60)} #${args.number}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        number: args.number,
        page,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        reviews: rowsOut,
      };
    },
  },
  review_comments: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 5) throw new Error("Invalid page");
      const raw = rows(data, "comments");
      const groups = new Map<string, any[]>();
      for (const row of raw) {
        const id = decimalId(row?.id);
        const key = row?.in_reply_to_id != null ? decimalId(row.in_reply_to_id) : id;
        const list = groups.get(key) ?? [];
        list.push(row);
        groups.set(key, list);
      }
      const threads = [];
      for (const [thread_id, list] of groups) {
        const first = list[0];
        const last = list[list.length - 1];
        const body = redact(typeof first?.body === "string" ? first.body : "");
        threads.push({
          thread_id,
          path: text(first?.path, 400),
          line: int(first?.line),
          commit: text(first?.commit_id, 40),
          outdated: first?.line == null,
          author: text(first?.user?.login),
          created: text(first?.created_at),
          replies: Math.max(0, list.length - 1),
          last_author: text(last?.user?.login),
          last_updated: text(last?.updated_at ?? last?.created_at),
          excerpt: clip(body.text, ISSUE_EXCERPT),
          resolved: "unknown",
        });
      }
      const reason: CoverageReason | null =
        raw.length >= 100 ? "more_pages" : threads.length > 20 ? "row_cap" : null;
      const scope = clip(
        `review threads on ${clip(args.owner, 60)}/${clip(args.repo, 60)} #${args.number}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        number: args.number,
        page,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        threads: threads.slice(0, 20),
      };
    },
  },
  comments: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 20) throw new Error("Invalid page");
      const raw = rows(data, "comments");
      const comments = raw.slice(0, COMMENTS).map((row) => {
        const body = redact(typeof row?.body === "string" ? row.body : "");
        return {
          id: decimalId(row?.id),
          author: text(row?.user?.login),
          created: text(row?.created_at),
          updated: text(row?.updated_at),
          excerpt: clip(body.text, COMMENT_EXCERPT),
        };
      });
      const reason: CoverageReason | null =
        raw.length > COMMENTS ? "row_cap" : raw.length === COMMENTS ? "more_pages" : null;
      const scope = clip(
        `comments on ${clip(args.owner, 60)}/${clip(args.repo, 60)} #${args.number}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        number: args.number,
        page,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        comments,
      };
    },
  },
  labels: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 10) throw new Error("Invalid page");
      const raw = rows(data, "labels");
      const reason: CoverageReason | null =
        raw.length > LABELS ? "row_cap" : raw.length === LABELS ? "more_pages" : null;
      const scope = clip(
        `labels in ${clip(args.owner, 60)}/${clip(args.repo, 60)}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        page,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        labels: raw.slice(0, LABELS).map((row) => ({
          name: clip(row?.name, 100),
          description: text(row?.description, 500),
        })),
      };
    },
  },
  milestones: {
    project: (data, args) => {
      const raw = rows(data, "milestones");
      const state = text(args.state, 20) ?? "open";
      const reason: CoverageReason | null =
        raw.length > MILESTONES ? "row_cap" : raw.length === MILESTONES ? "more_pages" : null;
      const scope = clip(
        `milestones in ${clip(args.owner, 60)}/${clip(args.repo, 60)}, state ${state}`,
        300,
      );
      return {
        state,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        milestones: raw.slice(0, MILESTONES).map((row) => ({
          number: int(row?.number),
          title: clip(row?.title, 200),
          state: text(row?.state),
          due: text(row?.due_on),
          open_issues: int(row?.open_issues),
          closed_issues: int(row?.closed_issues),
        })),
      };
    },
  },
  releases: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 10) throw new Error("Invalid page");
      const raw = rows(data, "releases");
      const reason: CoverageReason | null =
        raw.length > RELEASES ? "row_cap" : raw.length === RELEASES ? "more_pages" : null;
      const scope = clip(
        `releases in ${clip(args.owner, 60)}/${clip(args.repo, 60)}${page > 1 ? `, page ${page}` : ""}`,
        300,
      );
      return {
        page,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        releases: raw.slice(0, RELEASES).map(releaseRow),
      };
    },
  },
  release_tag: {
    project: (row, args) => {
      const tag = text(args.tag, 100);
      if (tag === null) throw new Error("Invalid tag");
      const notes = redact(typeof row?.body === "string" ? row.body : "");
      return { ...releaseRow(row), notes: clip(notes.text, 1000) };
    },
  },
  tag_commit: {
    project: (row, args) => {
      const tag = text(args.tag, 100);
      if (tag === null) throw new Error("Invalid tag");
      return {
        tag,
        sha: text(row?.sha, 40),
        committed: text(row?.commit?.committer?.date),
      };
    },
  },
  environments: {
    project: (data, args) => {
      const raw = rows(data?.environments, "environments");
      const names: string[] = [];
      for (const row of raw) {
        const name = text(row?.name, 100);
        if (name !== null && names.length < 30) names.push(name);
      }
      const rawTotal = int(data?.total_count);
      const total = rawTotal !== null && rawTotal >= 0 ? rawTotal : null;
      const reason: CoverageReason | null =
        raw.length > 30
          ? "row_cap"
          : total === null
            ? raw.length >= 30
              ? "more_pages"
              : null
            : raw.length < total
              ? "more_pages"
              : null;
      const scope = clip(`environments in ${clip(args.owner, 60)}/${clip(args.repo, 60)}`, 300);
      return {
        ...coverage({ scope, pages: 1, seen: raw.length, total, reason }),
        environments: names,
      };
    },
  },
  deployments: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 20) throw new Error("Invalid page");
      const raw = rows(data, "deployments");
      const mapped = raw
        .map((row) => ({
          id: decimalId(row?.id),
          environment: text(row?.environment),
          sha: text(row?.sha, 40),
          ref: text(row?.ref, 200),
          created: text(row?.created_at),
          updated: text(row?.updated_at),
        }))
        .sort(newest);
      const reason: CoverageReason | null =
        raw.length > DEPLOYMENTS ? "row_cap" : raw.length === DEPLOYMENTS ? "more_pages" : null;
      const parts = [`deployments in ${clip(args.owner, 60)}/${clip(args.repo, 60)}`];
      if (typeof args.environment === "string")
        parts.push(`environment ${clip(args.environment, 50)}`);
      if (typeof args.sha === "string") parts.push(`sha ${clip(args.sha, 40)}`);
      if (page > 1) parts.push(`page ${page}`);
      return {
        page,
        ...coverage({
          scope: clip(parts.join(", "), 300),
          pages: 1,
          seen: raw.length,
          total: null,
          reason,
        }),
        deployments: mapped.slice(0, DEPLOYMENTS),
      };
    },
  },
  deployment_statuses: {
    project: (data, args) => {
      const raw = rows(data, "statuses");
      if (typeof args.deployment_id !== "string" || !/^[1-9][0-9]{0,19}$/.test(args.deployment_id))
        throw new Error("Invalid deployment ID");
      const mapped = raw
        .map((row, index) => ({
          index,
          state: text(row?.state, 40),
          created: text(row?.created_at),
          environment: text(row?.environment),
        }))
        .sort((a, b) => when(b.created) - when(a.created) || a.index - b.index)
        .slice(0, DEPLOYMENT_STATUSES)
        .map(({ state, created, environment }) => ({ state, created, environment }));
      const reason: CoverageReason | null =
        raw.length >= DEPLOYMENT_STATUS_PAGE
          ? "more_pages"
          : raw.length > DEPLOYMENT_STATUSES
            ? "row_cap"
            : null;
      const scope = clip(
        `deployment statuses for ${args.deployment_id} in ${clip(args.owner, 60)}/${clip(args.repo, 60)}`,
        300,
      );
      return {
        deployment_id: args.deployment_id,
        ...coverage({ scope, pages: 1, seen: raw.length, total: null, reason }),
        statuses: mapped,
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
  workflows: {
    project: (data, args) => {
      const page = args.page ?? 1;
      if (!Number.isInteger(page) || page < 1 || page > 10) throw new Error("Invalid page");
      const all = rows(data?.workflows, "workflows");
      const seen = all.length,
        rawTotal = int(data?.total_count);
      const total = rawTotal !== null && rawTotal >= 0 ? rawTotal : null;
      const reason: CoverageReason | null =
        total === null
          ? "unknown_total"
          : (page - 1) * WORKFLOWS + seen < total
            ? "more_pages"
            : seen > WORKFLOWS
              ? "row_cap"
              : null;
      const scope = `workflows in ${clip(args.repo, 100) || "repo"}${page > 1 ? `, page ${page}` : ""}`;
      const workflows = all.slice(0, WORKFLOWS).map((row) => ({
        id: decimalId(row?.id),
        name: text(row?.name),
        path: text(row?.path, 400),
        state: text(row?.state),
      }));
      return { page, ...coverage({ scope, pages: 1, seen, total, reason }), workflows };
    },
  },
  runs: {
    project: (data, args) => {
      const startPage = args.page ?? 1;
      if (!Number.isInteger(startPage) || startPage < 1 || startPage > 20)
        throw new Error("Invalid page");
      const { start: s, end: e } = absoluteRange(args.start, args.end, 1440);
      const pages = Array.isArray(data?.pages) ? data.pages : [data];
      const workflowId = args.workflow_id !== undefined ? decimalId(args.workflow_id) : null;
      const seenIds = new Set<string>(),
        unique: ReturnType<typeof workflowRun>[] = [];
      let rawCount = 0,
        lastLen = 0;
      for (const p of pages) {
        const pageRows = rows(p?.workflow_runs, "runs");
        rawCount += pageRows.length;
        lastLen = pageRows.length;
        for (const r of pageRows) {
          const entry = workflowRun(r);
          if (!seenIds.has(entry.id)) {
            seenIds.add(entry.id);
            unique.push(entry);
          }
        }
      }
      const seen = unique.length;
      const filtered = workflowId ? unique.filter((r) => r.workflow_id === workflowId) : unique;
      const counts = Object.fromEntries(
        [...CHECK_CONCLUSIONS, "pending", "other"].map((k) => [k, 0]),
      );
      for (const r of filtered)
        counts[
          r.status !== "completed"
            ? "pending"
            : r.conclusion && CHECK_CONCLUSIONS.has(r.conclusion)
              ? r.conclusion
              : "other"
        ]++;
      const runs = filtered.sort(compareRuns).slice(0, RUNS);
      const rawTotal = int(pages[pages.length - 1]?.total_count);
      const total = rawTotal !== null && rawTotal >= 0 ? rawTotal : null;
      const more = (startPage - 1) * RUNS_PAGE + rawCount < (total ?? 0);
      const reason: CoverageReason | null =
        total === null
          ? "unknown_total"
          : total > 1000
            ? "search_cap"
            : data?.budget_stopped === true
              ? "request_budget"
              : more
                ? lastLen === 0
                  ? "incomplete"
                  : "more_pages"
                : filtered.length - counts.success > RUNS
                  ? "row_cap"
                  : null;
      const suffix = "; runs created before the window and re-run inside it are not included";
      const parts = [`workflow runs in ${clip(args.repo, 80) || "repo"}`];
      if (args.branch) parts.push(`head ${clip(args.branch, 60)}`);
      if (args.event) parts.push(`event ${clip(args.event, 30)}`);
      if (args.status) parts.push(`status ${clip(args.status, 20)}`);
      if (workflowId) parts.push(`workflow ${workflowId}`);
      if (startPage > 1) parts.push(`page ${startPage}`);
      const scope = `${clip(parts.join(", "), 300 - suffix.length)}${suffix}`;
      return {
        start: iso(s),
        end: iso(e),
        time_field: "created",
        page: startPage,
        ...coverage({ scope, pages: pages.length, seen, total, reason }),
        counts,
        runs,
      };
    },
  },
  run: { project: (row) => workflowRun(row) },
  attempt: {
    project: (data, args) => {
      const attempt = args.attempt;
      if (!Number.isInteger(attempt) || attempt < 1 || attempt > 50)
        throw new Error("Invalid attempt");
      const run_id = decimalId(data?.id);
      if (run_id !== decimalId(args.run_id) || data?.run_attempt !== attempt)
        throw new Error("Workflow run attempt mismatch");
      return {
        run_id,
        attempt,
        sha: fullSha(data?.head_sha) ? data.head_sha : null,
        status: text(data?.status),
        conclusion: text(data?.conclusion),
        started: text(data?.run_started_at),
        updated: text(data?.updated_at),
        previous_attempt: attempt > 1 ? attempt - 1 : null,
      };
    },
  },
  jobs: {
    project: (data, args) => {
      const startPage = args.page ?? 1,
        attempt = args.attempt;
      if (!Number.isInteger(startPage) || startPage < 1 || startPage > 20)
        throw new Error("Invalid page");
      if (!Number.isInteger(attempt) || attempt < 1 || attempt > 50)
        throw new Error("Invalid attempt");
      const run_id = decimalId(args.run_id);
      const pages = Array.isArray(data?.pages) ? data.pages : [data];
      let sha: string | null = null,
        rawCount = 0,
        lastLen = 0;
      const seenIds = new Set<string>(),
        unique: ReturnType<typeof workflowJob>[] = [];
      for (const p of pages) {
        const pageRows = rows(p?.jobs, "jobs");
        rawCount += pageRows.length;
        lastLen = pageRows.length;
        for (const r of pageRows) {
          if (decimalId(r?.run_id) !== run_id) throw new Error("Job run ID mismatch");
          if (!fullSha(r?.head_sha)) throw new Error("Missing job SHA");
          if (sha === null) sha = r.head_sha;
          else if (sha !== r.head_sha) throw new Error("Job SHA mismatch");
          const entry = workflowJob(r);
          if (!seenIds.has(entry.id)) {
            seenIds.add(entry.id);
            unique.push(entry);
          }
        }
      }
      const counts = Object.fromEntries(
        [...CHECK_CONCLUSIONS, "pending", "other"].map((k) => [k, 0]),
      );
      for (const j of unique)
        counts[
          j.status !== "completed"
            ? "pending"
            : j.conclusion && CHECK_CONCLUSIONS.has(j.conclusion)
              ? j.conclusion
              : "other"
        ]++;
      const jobs = unique.sort(compareChecks).slice(0, 30);
      const rawTotal = int(pages[pages.length - 1]?.total_count);
      const total = rawTotal !== null && rawTotal >= 0 ? rawTotal : null;
      const more = (startPage - 1) * 50 + rawCount < (total ?? 0);
      const reason: CoverageReason | null =
        total === null
          ? "unknown_total"
          : data?.budget_stopped === true
            ? "request_budget"
            : more
              ? lastLen === 0
                ? "incomplete"
                : "more_pages"
              : unique.length - counts.success > 30
                ? "row_cap"
                : null;
      const scope = `jobs in ${clip(args.repo, 80) || "repo"} run ${run_id} attempt ${attempt}${startPage > 1 ? `, page ${startPage}` : ""}`;
      return {
        run_id,
        attempt,
        sha,
        page: startPage,
        ...coverage({ scope, pages: pages.length, seen: unique.length, total, reason }),
        counts,
        jobs,
      };
    },
  },
  job: {
    project: (row, args) => {
      const id = decimalId(row?.id);
      const allSteps = Array.isArray(row?.steps) ? row.steps : [];
      const steps = allSteps.slice(0, 40).map((s: any) => ({
        number: int(s?.number),
        name: text(s?.name),
        status: text(s?.status),
        conclusion: text(s?.conclusion),
        started: text(s?.started_at),
        completed: text(s?.completed_at),
      }));
      const scope = `steps for job ${id} in ${clip(args.repo, 80) || "repo"}`;
      return {
        ...workflowJob(row),
        run_id: decimalId(row?.run_id),
        sha: fullSha(row?.head_sha) ? row.head_sha : null,
        ...coverage({
          scope,
          pages: 1,
          seen: allSteps.length,
          total: allSteps.length,
          reason: allSteps.length > 40 ? "row_cap" : null,
        }),
        steps,
      };
    },
  },
});

const FAILED_STEPS = new Set(["failure", "timed_out", "action_required"]);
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
export const RUN_STATUSES =
  "completed action_required cancelled failure neutral skipped stale success timed_out in_progress queued requested waiting pending".split(
    " ",
  ) as [string, ...string[]];
const workflowRun = (row: any) => ({
  id: decimalId(row?.id),
  workflow_id: decimalId(row?.workflow_id),
  name: text(row?.name),
  number: int(row?.run_number),
  attempt: int(row?.run_attempt),
  event: text(row?.event),
  branch: text(row?.head_branch),
  sha: text(row?.head_sha, 40),
  pr_base: Array.isArray(row?.pull_requests) ? text(row.pull_requests[0]?.base?.ref) : null,
  status: text(row?.status),
  conclusion: text(row?.conclusion),
  created: text(row?.created_at),
  started: text(row?.run_started_at),
  updated: text(row?.updated_at),
});
function firstFailedStep(steps: unknown) {
  if (!Array.isArray(steps)) return null;
  let best: { number: number; name: string | null } | null = null;
  for (const s of steps) {
    const num = int(s?.number);
    if (num !== null && num >= 1 && FAILED_STEPS.has(s?.conclusion) && (!best || num < best.number))
      best = { number: num, name: text(s?.name) };
  }
  return best;
}
const workflowJob = (row: any) => ({
  id: decimalId(row?.id),
  name: text(row?.name),
  attempt: int(row?.run_attempt),
  status: text(row?.status),
  conclusion: text(row?.conclusion),
  started: text(row?.started_at),
  completed: text(row?.completed_at),
  first_failed_step: firstFailedStep(row?.steps),
});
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
type RunRow = ReturnType<typeof workflowRun>;
const runTime = (r: RunRow) =>
  [r.updated, r.started, r.created].map(instant).find((ms) => ms !== -Infinity) ?? -Infinity;
function compareRuns(a: RunRow, b: RunRow) {
  const ok = (r: RunRow) => (r.status === "completed" && r.conclusion === "success" ? 1 : 0);
  if (ok(a) !== ok(b)) return ok(a) - ok(b);
  const p = rankTime(runTime(a), runTime(b)) || rankTime(instant(a.created), instant(b.created));
  if (p !== 0) return p;
  const [ai, bi] = [BigInt(a.id), BigInt(b.id)];
  return bi > ai ? 1 : bi < ai ? -1 : 0;
}

export const operations = projections.operations!;
export function project(operation: string, data: unknown, args: Record<string, any>) {
  return projections.run({ operation, args, results: [data] });
}
