import { defineHttpPlugin, mcp } from "@pmdroid/hoot";

export const QUERY_BYTES = 320;
export const MAX_RESULTS = 5;
export const TITLE_BYTES = 180;
export const URL_BYTES = 768;
export const HIGHLIGHT_BYTES = 420;
export const PUBLIC_TEST_QUERY = "W3C Web standards documentation";

// QuickJS does not provide browser URL or TextEncoder globals by default.
// Bound before projection and accept only plain, credential-free HTTPS links.
function byteLength(ch: string) {
  const point = ch.codePointAt(0)!;
  return point < 0x80 ? 1 : point < 0x800 ? 2 : point < 0x10000 ? 3 : 4;
}

function snippet(source: string, limit: number) {
  let bytes = 0;
  let out = "";
  for (const ch of source) {
    const count = byteLength(ch);
    if (bytes + count > limit) break;
    bytes += count;
    out += ch;
  }
  return out;
}

function clean(value: unknown, cap: number): string {
  if (typeof value !== "string") return "";
  return snippet(
    value
      .replace(/[\p{Cc}\p{Cf}\p{Cs}]/gu, " ")
      .replaceAll("<", "‹")
      .replaceAll(">", "›")
      .replace(/\s+/gu, " ")
      .trim(),
    cap,
  );
}

function citationUrl(value: unknown): string | null {
  if (typeof value !== "string" || value.length > URL_BYTES) return null;
  const match = /^https:\/\/([a-z0-9.-]+)(?:[/?#][\x21-\x7e]*)?$/i.exec(value);
  if (
    !match ||
    !/^(?:[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?\.)+[a-z](?:[a-z0-9-]{0,61}[a-z0-9])$/i.test(match[1])
  )
    return null;
  if (
    /[<>"'`\\|{}[\]]/.test(value) ||
    /\.(?:local|localhost|internal|test|invalid|onion)$/i.test(match[1])
  )
    return null;
  return value;
}

function searchRequest(query: string, numResults: number) {
  return mcp.callTool("web_search_exa", { query, numResults });
}

function publicQuery(value: unknown) {
  if (typeof value !== "string" || /[\p{Cc}\p{Cf}\p{Cs}]/u.test(value))
    throw new Error("Enter a short, public search query.");
  const query = value.trim();
  if (!query || snippet(query, QUERY_BYTES) !== query)
    throw new Error("Enter a short, public search query.");
  return query;
}

// The server's default is plain-text blocks, not structuredContent.
// https://github.com/exa-labs/exa-mcp-server/blob/main/src/tools/webSearch.ts
// Only the four documented header lines frame a result. Drop notices and
// never project the optional full Text: fallback.
function rows(data: unknown): unknown[] {
  const result = mcp.result(data);
  const structured = result.structuredContent;
  if (structured !== undefined) {
    if (
      structured === null ||
      typeof structured !== "object" ||
      !Array.isArray((structured as Record<string, unknown>).results)
    )
      throw new Error("Exa did not return valid search results.");
    return (structured as { results: unknown[] }).results;
  }
  const content = Array.isArray(result.content) ? result.content : [];
  if (content.length !== 1 || content[0]?.type !== "text" || typeof content[0]?.text !== "string")
    throw new Error("Exa did not return valid search results.");
  const text: string = content[0].text;
  const body = text.replace(/^(?:Note: [^\n]*\n)+\n/, "");
  if (body.trim() === "No search results found. Please try a different query.") return [];
  const blocks = body.split("\n\n---\n\n").slice(0, MAX_RESULTS);
  return blocks.map((block) => {
    const header =
      /^Title: ([^\n]*)\nURL: ([^\n]+)\nPublished: [^\n]*\nAuthor: [^\n]*(?:\n|$)/.exec(block);
    if (!header) throw new Error("Exa did not return valid search results.");
    const payload = block.slice(header[0].length);
    return {
      title: header[1],
      url: header[2],
      highlights: payload.startsWith("Highlights:\n")
        ? [payload.slice("Highlights:\n".length)]
        : [],
    };
  });
}

function project(data: unknown) {
  const results = [];
  const seen = new Set<string>();
  for (const item of rows(data).slice(0, MAX_RESULTS)) {
    if (item === null || typeof item !== "object" || Array.isArray(item)) continue;
    const row = item as Record<string, unknown>;
    const url = citationUrl(row.url);
    if (!url || seen.has(url)) continue;
    seen.add(url);
    const highlights = Array.isArray(row.highlights) ? row.highlights : [];
    results.push({
      title: clean(row.title, TITLE_BYTES) || "Untitled result",
      citation: url,
      highlight:
        highlights
          .slice(0, 3)
          .map((text) => clean(text, HIGHLIGHT_BYTES))
          .find(Boolean) ?? "",
    });
  }
  return { results };
}

export default defineHttpPlugin("exa", {
  search: {
    plan: (args) => searchRequest(publicQuery(args.query), MAX_RESULTS),
    project,
  },
  connection: {
    // Setup never uses the installer's text or a user-provided query.
    plan: () => searchRequest(PUBLIC_TEST_QUERY, 1),
    project: (data) => {
      project(data);
      return { valid: true };
    },
  },
});
