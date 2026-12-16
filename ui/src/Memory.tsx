import { useEffect, useState } from "react";
import { ApiError } from "./api";
import { Markdown } from "./Markdown";
import type { Request } from "./types";

export const description =
  "Hoot learns from Slack conversations and updates these notes in the background.";
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const limit = 10;
type FileInfo = {
  saved_by?: string;
  id: string;
  title: string;
  path: string;
  channel: string;
  updated_at: string;
};
type Results = {
  items: (FileInfo & { snippet: string })[];
  total: number;
  last_updated: string | null;
  channels: Record<string, number>;
  topics: Record<string, number>;
};
type Note = FileInfo & {
  markdown: string;
  link?: { label: string; url: string };
  learned_at: string;
  source_message_ts: string[];
  revisions: { id: string; updated_at: string }[];
};

function date(value: string) {
  return new Date(value).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

function useMemory(request: Request, path: string) {
  const [result, setResult] = useState<{ path: string; data?: Results | Note; error?: string }>();
  const [attempt, retry] = useState(0);
  useEffect(() => {
    let controller: AbortController;
    let timer: number;
    function load(clear = true) {
      controller?.abort();
      window.clearTimeout(timer);
      if (clear) setResult(undefined);
      if (document.hidden || !path) return;
      controller = new AbortController();
      const { signal } = controller;
      request<Results | Note>(
        path,
        undefined,
        AbortSignal.any([signal, AbortSignal.timeout(20000)]),
      )
        .then((data) => {
          if (signal.aborted) return;
          setResult({ path, data });
          timer = window.setTimeout(() => load(false), 60000);
        })
        .catch((error) => {
          if (signal.aborted) return;
          const status = error instanceof ApiError ? error.status : 0;
          setResult({
            path,
            error:
              status === 404
                ? "This note or revision is unavailable."
                : status === 401 || status === 403
                  ? "Memory access has ended. Sign in again or check your Slack access."
                  : status === 400
                    ? "Check your filters. Search supports up to 256 bytes."
                    : "Could not load Memory. Try again.",
          });
        });
    }
    function refresh() {
      load();
    }
    load();
    window.addEventListener("focus", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      controller?.abort();
      window.clearTimeout(timer);
      window.removeEventListener("focus", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, [request, path, attempt]);
  return { ...(result?.path === path ? result : {}), retry: () => retry((n) => n + 1) };
}

const empty = { q: "", topic: "", channel: "", offset: 0 };
type Filters = typeof empty;

function listing({ q, channel, topic, offset }: Filters) {
  const params = new URLSearchParams({ limit: String(limit), offset: String(offset) });
  if (q) params.set("q", q);
  if (channel) params.set("channel", channel);
  if (topic) params.set("topic", topic);
  return "memory?" + params;
}

function destination() {
  const params = new URLSearchParams(location.search);
  return { id: params.get("memory") || "", revision: params.get("revision") || "" };
}

export function Memory({ request }: { request: Request }) {
  const [{ id, revision }, select] = useState(destination);
  const [filters, setFilters] = useState(empty);
  const [search, setSearch] = useState("");
  const reading = !!(id || revision);
  const valid = uuid.test(id) && (!revision || uuid.test(revision));
  const path = reading
    ? valid
      ? "memory/" + id + (revision ? "/revisions/" + revision : "")
      : ""
    : listing(filters);
  const { data, error: failure, retry } = useMemory(request, path);
  const error = path ? failure : "This note or revision is unavailable.";
  const results = data && "items" in data ? data : undefined;
  useEffect(() => {
    const next = id
      ? "/?memory=" +
        encodeURIComponent(id) +
        (revision ? "&revision=" + encodeURIComponent(revision) : "")
      : "/?memory";
    history.replaceState(null, "", next);
  }, [id, revision]);
  useEffect(() => {
    const timeout = window.setTimeout(
      () => setFilters((f) => (f.q === search ? f : { ...f, q: search, offset: 0 })),
      300,
    );
    return () => window.clearTimeout(timeout);
  }, [search]);

  function open(id = "", revision = "") {
    select({ id, revision });
    window.scrollTo(0, 0);
  }
  function filter(key: "topic" | "channel", label: string) {
    const choices = Object.keys(
      key === "topic" ? (results?.topics ?? {}) : (results?.channels ?? {}),
    );
    const selected = filters[key];
    return (
      <label className="tight">
        {label}
        <select
          value={selected}
          onChange={(event) => setFilters({ ...filters, [key]: event.target.value, offset: 0 })}
        >
          <option value="">All {key}s</option>
          {selected && !choices.includes(selected) && (
            <option value={selected}>Selected {key}</option>
          )}
          {choices.map((value) => (
            <option key={value}>{value}</option>
          ))}
        </select>
      </label>
    );
  }
  const filtered = !!(search || filters.channel || filters.topic);
  return (
    <section className="stack memory" aria-label="Notes">
      {reading ? (
        <div className="actions">
          <button className="link" onClick={() => open()}>
            ← All notes
          </button>
          {revision && uuid.test(id) && (
            <button className="link" onClick={() => open(id)}>
              Current version
            </button>
          )}
        </div>
      ) : (
        <div className="memory-filters">
          <label className="tight">
            Search notes
            <input
              type="search"
              autoComplete="off"
              maxLength={256}
              placeholder="Title, file or text"
              value={search}
              onChange={(event) => setSearch(event.target.value)}
            />
          </label>
          {filter("channel", "Channel")}
          {filter("topic", "Topic")}
          {filtered && (
            <button
              className="link"
              onClick={() => {
                setSearch("");
                setFilters(empty);
              }}
            >
              Clear filters
            </button>
          )}
        </div>
      )}
      {error ? (
        <div className="actions">
          <p role="alert">{error}</p>
          {path && (
            <button className="button" onClick={retry}>
              Retry
            </button>
          )}
        </div>
      ) : !data ? (
        <p role="status">Loading notes…</p>
      ) : results ? (
        <Index
          results={results}
          filtered={filtered}
          open={open}
          offset={filters.offset}
          turn={(offset) => {
            setFilters({ ...filters, offset });
            window.scrollTo(0, 0);
          }}
        />
      ) : (
        "markdown" in data &&
        data.id === id && (
          <Reader note={data} revision={revision} choose={(value) => open(id, value)} />
        )
      )}
    </section>
  );
}

function Index({
  results,
  filtered,
  open,
  offset,
  turn,
}: {
  results: Results;
  filtered: boolean;
  open: (id: string) => void;
  offset: number;
  turn: (offset: number) => void;
}) {
  const { items, total, channels, last_updated } = results;
  const count = Object.keys(channels).length;
  const groups = new Map<string, Results["items"]>();
  for (const item of items) {
    const topic = item.path.split("/")[0];
    const group = groups.get(topic) ?? [];
    group.push(item);
    groups.set(topic, group);
  }
  return (
    <>
      <div className="between memory-summary" role="status">
        <strong>
          {total} visible {total === 1 ? "note" : "notes"} · {count}{" "}
          {count === 1 ? "channel" : "channels"}
        </strong>
        {last_updated && <p>Last updated {date(last_updated)}</p>}
      </div>
      {!items.length && (
        <p className="panel pad">
          {offset
            ? "No more notes on this page."
            : filtered
              ? "No matching notes. Try clearing the filters."
              : "No notes are visible in your channels yet."}
        </p>
      )}
      {Array.from(groups, ([topic, files]) => (
        <section className="panel pad" key={topic}>
          <h2>{topic.charAt(0).toUpperCase() + topic.slice(1)}</h2>
          {files.map((file) => (
            <button key={file.id} className="step" onClick={() => open(file.id)}>
              <span className="tight grow">
                <strong>{file.title}</strong>
                <small>{file.snippet.replace(/\*\*([^*]+)\*\*/g, "$1")}</small>
                <code>
                  {file.path} · {file.channel}
                </code>
              </span>
              <small>
                {file.saved_by && `Saved by @${file.saved_by} · `}
                {date(file.updated_at)}
              </small>
              <span aria-hidden="true">→</span>
            </button>
          ))}
        </section>
      ))}
      {(offset > 0 || total > limit) && (
        <div className="between">
          <button className="button" disabled={!offset} onClick={() => turn(offset - limit)}>
            Previous
          </button>
          <span>Page {offset / limit + 1}</span>
          <button
            className="button"
            disabled={offset + limit >= total}
            onClick={() => turn(offset + limit)}
          >
            Next
          </button>
        </div>
      )}
    </>
  );
}

function Reader({
  note,
  revision,
  choose,
}: {
  note: Note;
  revision: string;
  choose: (id: string) => void;
}) {
  const sources = /^C[A-Z0-9]{1,63}$/.test(note.channel)
    ? note.source_message_ts.filter((ts) => /^\d{1,12}\.\d{6}$/.test(ts))
    : [];
  return (
    <div className="grid wide">
      <article className="panel pad stack">
        <div className="tight">
          <code>{note.path}</code>
          <h2>{note.title}</h2>
          <p>
            {revision ? "Previous revision" : "Current version"} · Updated {date(note.updated_at)}
          </p>
        </div>
        <Markdown text={note.markdown} />
        {note.link?.url.startsWith("https://") && (
          <p>
            Saved link ·{" "}
            <a href={note.link.url} target="_blank" rel="noreferrer noopener">
              {note.link.label}
            </a>
          </p>
        )}
      </article>
      <aside className="panel pad stack">
        <div className="tight">
          <h3>Channels with access</h3>
          <p>{note.channel}</p>
          {note.saved_by ? (
            <p>
              Saved by @{note.saved_by} on {date(note.updated_at)}. The author or a Hoot admin can
              ask Hoot in this channel to “forget that” followed by the exact note.
            </p>
          ) : (
            <p>Learned {date(note.learned_at)}</p>
          )}
        </div>
        <div className="tight divider">
          <h3>Source conversations</h3>
          {sources.length ? (
            sources.map((ts, i) => (
              <a
                key={ts}
                href={"https://slack.com/archives/" + note.channel + "/p" + ts.replace(".", "")}
                target="_blank"
                rel="noopener noreferrer"
              >
                Open message {i + 1} in Slack ↗
              </a>
            ))
          ) : (
            <p>No source messages available.</p>
          )}
        </div>
        <div className="tight divider">
          <h3>Revision history</h3>
          {!note.revisions.length && <p>No earlier revisions.</p>}
          {note.revisions.map((item) => (
            <button
              key={item.id}
              className="link"
              disabled={item.id === revision}
              onClick={() => choose(item.id)}
            >
              {date(item.updated_at)}
            </button>
          ))}
        </div>
      </aside>
    </div>
  );
}
