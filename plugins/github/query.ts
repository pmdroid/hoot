export type SearchKind = "issue" | "pr";

export interface SearchFilters {
  text?: string;
  in?: "title" | "body" | "comments";
  state?: "open" | "closed" | "all" | "merged";
  author?: string;
  assignee?: string;
  labels?: string[];
  milestone?: string;
  time_field?: "created" | "updated" | "merged";
  start?: string;
  end?: string;
  base?: string;
  head?: string;
  review_requested?: string;
  reviewed_by?: string;
}

const clean = (value: string) => value.replace(/["\\]/g, "");

/** Build one reviewed GitHub issue or pull request search query. */
export function searchQuery(
  kind: SearchKind,
  owner: string,
  repo: string,
  filters: SearchFilters = {},
) {
  const parts = [`repo:${owner}/${repo}`, kind === "issue" ? "is:issue" : "is:pr"];
  if (filters.text !== undefined) {
    const text = clean(filters.text);
    if (!text.trim()) throw new Error("Invalid search text");
    parts.push(`"${text}"`);
  }
  if (filters.in !== undefined) parts.push(`in:${filters.in}`);
  if (filters.state !== undefined && filters.state !== "all") {
    if (filters.state === "merged") {
      if (kind !== "pr") throw new Error("Invalid state");
      parts.push("is:merged");
    } else {
      parts.push(`state:${filters.state}`);
    }
  }
  if (filters.author !== undefined) parts.push(`author:${filters.author}`);
  if (filters.assignee !== undefined) parts.push(`assignee:${filters.assignee}`);
  if (filters.base !== undefined) parts.push(`base:${filters.base}`);
  if (filters.head !== undefined) parts.push(`head:${filters.head}`);
  if (filters.review_requested !== undefined)
    parts.push(`review-requested:${filters.review_requested}`);
  if (filters.reviewed_by !== undefined) parts.push(`reviewed-by:${filters.reviewed_by}`);
  if (filters.labels !== undefined)
    for (const label of filters.labels) {
      const value = clean(label);
      if (!value.trim()) throw new Error("Invalid label");
      parts.push(`label:"${value}"`);
    }
  if (filters.milestone !== undefined) {
    const value = clean(filters.milestone);
    if (!value.trim()) throw new Error("Invalid milestone");
    parts.push(`milestone:"${value}"`);
  }
  if (filters.time_field !== undefined) {
    if (filters.start === undefined || filters.end === undefined)
      throw new Error("Missing search window");
    parts.push(`${filters.time_field}:${filters.start}..${filters.end}`);
  }
  return parts.join(" ");
}
