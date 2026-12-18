import { useEffect, useRef, useState } from "react";
import { ApiError } from "./api";
import { SearchField, SelectRow } from "./controls";
import { Markdown } from "./Markdown";
import { Projects } from "./Projects";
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
  revision?: number;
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
  origins?: {
    line: number;
    actor: string;
    author: string;
    saved_at: string;
    channel: string;
    thread_ts: string;
    message_ts: string;
  }[];
  revisions: { id: string; revision?: number; updated_at: string }[];
};

function date(value: string) {
  return new Date(value).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
}

type Loaded = { request: Request; path: string; data?: Results | Note; error?: string };

function useMemory(request: Request, path: string) {
  const [result, setResult] = useState<Loaded>();
  const [attempt, retry] = useState(0);
  useEffect(() => {
    let controller: AbortController;
    let timer: number;
    let pending = false;
    function load() {
      if (pending || document.hidden || !path) return;
      window.clearTimeout(timer);
      pending = true;
      controller = new AbortController();
      const { signal } = controller;
      request<Results | Note>(
        path,
        undefined,
        AbortSignal.any([signal, AbortSignal.timeout(20000)]),
      )
        .then((data) => {
          if (signal.aborted) return;
          setResult({ request, path, data });
        })
        .catch((error) => {
          if (signal.aborted) return;
          const status = error instanceof ApiError ? error.status : 0;
          setResult({
            request,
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
        })
        .finally(() => {
          if (signal.aborted) return;
          pending = false;
          timer = window.setTimeout(load, 60000);
        });
    }
    function refresh() {
      // Focus and visibility can both fire when returning to a tab. Keep the
      // current scoped view mounted while one revalidation is in flight.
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
  const current = result && result.request === request && result.path === path ? result : undefined;
  return {
    ...current,
    retry: () => {
      setResult((previous) => (previous?.error ? undefined : previous));
      retry((n) => n + 1);
    },
  };
}

const empty = { q: "", topic: "", channel: "", path: "", offset: 0 };
type Filters = typeof empty;

function initialFilters(channel = ""): Filters {
  const path = new URLSearchParams(location.search).get("path") || "";
  return { ...empty, channel, ...(path ? { path } : {}) };
}

function listing({ q, channel, topic, path, offset }: Filters) {
  const params = new URLSearchParams({ limit: String(limit), offset: String(offset) });
  if (q) params.set("q", q);
  if (channel) params.set("channel", channel);
  if (topic) params.set("topic", topic);
  if (path) params.set("path", path);
  return "memory?" + params;
}

function destination() {
  const params = new URLSearchParams(location.search);
  return { id: params.get("memory") || "", revision: params.get("revision") || "" };
}

function scoped(path: string, channel?: string) {
  if (!channel) return path;
  const separator = path.includes("?") ? "&" : "?";
  return path + separator + "channel=" + encodeURIComponent(channel);
}

export function Memory({
  request,
  lockedChannel,
  onAllMemory,
}: {
  request: Request;
  lockedChannel?: string;
  onAllMemory?: () => void;
}) {
  const [view, setView] = useState<"notes" | "projects">("notes");
  const [{ id, revision }, select] = useState(destination);
  const [filters, setFilters] = useState(() => initialFilters(lockedChannel));
  const [search, setSearch] = useState("");
  const [resolving, setResolving] = useState<{
    request: Request;
    path: string;
    error?: string;
  }>();
  const pathController = useRef<AbortController | undefined>(undefined);
  const resolution = resolving?.request === request ? resolving : undefined;
  const reading = !!(id || revision);
  const valid = uuid.test(id) && (!revision || uuid.test(revision));
  const path = reading
    ? valid
      ? scoped("memory/" + id + (revision ? "/revisions/" + revision : ""), lockedChannel)
      : ""
    : listing({ ...filters, channel: lockedChannel || filters.channel });
  const { data, error: failure, retry } = useMemory(request, path);
  const error = path ? failure : "This note or revision is unavailable.";
  const results = data && "items" in data ? data : undefined;
  // Defense in depth: a channel-scoped view never renders another channel's
  // record, even if a listing leaks one.
  const shown =
    results && lockedChannel
      ? { ...results, items: results.items.filter((item) => item.channel === lockedChannel) }
      : results;
  useEffect(() => {
    if (lockedChannel) {
      const params = new URLSearchParams({ channel: lockedChannel, tab: "memory" });
      if (id) params.set("memory", id);
      if (revision) params.set("revision", revision);
      history.replaceState(null, "", "/?" + params);
      return;
    }
    const next = id
      ? "/?memory=" +
        encodeURIComponent(id) +
        (revision ? "&revision=" + encodeURIComponent(revision) : "")
      : "/?memory";
    history.replaceState(null, "", next);
  }, [id, revision, lockedChannel]);
  useEffect(() => () => pathController.current?.abort(), [request]);
  useEffect(() => {
    const timeout = window.setTimeout(
      () => setFilters((f) => (f.q === search ? f : { ...f, q: search, offset: 0 })),
      300,
    );
    return () => window.clearTimeout(timeout);
  }, [search]);
  function open(id = "", revision = "") {
    pathController.current?.abort();
    setResolving(undefined);
    select({ id, revision });
    window.scrollTo(0, 0);
  }
  function filterPath(next: string) {
    setFilters((f) => ({ ...f, path: next, offset: 0 }));
  }
  async function openPath(logical: string) {
    pathController.current?.abort();
    const controller = new AbortController();
    pathController.current = controller;
    setResolving({ request, path: logical });
    try {
      const params = new URLSearchParams({ path: logical, limit: "1", offset: "0" });
      if (lockedChannel) params.set("channel", lockedChannel);
      const page = await request<Results>(
        "memory?" + params,
        undefined,
        AbortSignal.any([controller.signal, AbortSignal.timeout(20000)]),
      );
      if (controller.signal.aborted) return;
      const item = page.items.find((candidate) => candidate.path === logical);
      if (!item || !uuid.test(item.id)) {
        setResolving({ request, path: logical, error: "This note is unavailable." });
        return;
      }
      setResolving(undefined);
      open(item.id);
    } catch (error) {
      if (controller.signal.aborted) return;
      const status = error instanceof ApiError ? error.status : 0;
      setResolving({
        request,
        path: logical,
        error:
          status === 401 || status === 403
            ? "Memory access has ended. Sign in again or check your Slack access."
            : "This note is unavailable.",
      });
    }
  }
  function filter(key: "topic" | "channel", label: string) {
    const choices = Object.keys(key === "topic" ? (shown?.topics ?? {}) : (shown?.channels ?? {}));
    const selected = filters[key];
    return (
      <SelectRow
        label={label}
        value={selected}
        options={[
          { value: "", label: `All ${key}s` },
          ...(selected && !choices.includes(selected)
            ? [{ value: selected, label: `Selected ${key}` }]
            : []),
          ...choices.map((value) => ({ value, label: value })),
        ]}
        disabled={!choices.length && !selected}
        reason={`No ${key}s are available in these notes.`}
        onChange={(value) => setFilters({ ...filters, [key]: value, path: "", offset: 0 })}
      />
    );
  }
  const filtered = !!(search || filters.channel || filters.topic || filters.path);
  const tabs = lockedChannel ? (
    <div className="actions" role="group" aria-label="Memory view">
      <button
        type="button"
        className={view === "notes" ? "button primary" : "button"}
        aria-pressed={view === "notes"}
        onClick={() => setView("notes")}
      >
        Notes
      </button>
      <button
        type="button"
        className={view === "projects" ? "button primary" : "button"}
        aria-pressed={view === "projects"}
        onClick={() => setView("projects")}
      >
        Projects
      </button>
      {onAllMemory && (
        <button type="button" className="link" onClick={onAllMemory}>
          All memory
        </button>
      )}
    </div>
  ) : null;
  const memoryClass = lockedChannel ? "panel pad stack memory channel-memory-card" : "stack memory";
  const filtersPanel = (
    <div className="memory-filters">
      <SearchField
        label="Search notes"
        value={search}
        onChange={setSearch}
        placeholder="Title, file or text"
        maxLength={256}
      />
      {!lockedChannel && filter("channel", "Channel")}
      {filter("topic", "Topic")}
      {filtered && (
        <button
          className="link"
          onClick={() => {
            setSearch("");
            setFilters({ ...empty, channel: lockedChannel || "" });
          }}
        >
          Clear filters
        </button>
      )}
    </div>
  );
  if (view === "projects")
    return (
      <section className={memoryClass} aria-label="Projects view">
        {lockedChannel && <h2>Memory</h2>}
        {tabs}
        <Projects request={request} channel={lockedChannel} />
      </section>
    );
  return (
    <section className={memoryClass} aria-label="Notes">
      {lockedChannel && <h2>Memory</h2>}
      {tabs}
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
      ) : lockedChannel ? (
        <details className="channel-memory-filters">
          <summary>Search and filter notes</summary>
          {filtersPanel}
        </details>
      ) : (
        filtersPanel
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
        <>
          <Overview
            results={shown ?? results}
            filters={filters}
            filterPath={filterPath}
            openPath={openPath}
            resolving={resolution}
          />
          <Index
            results={shown ?? results}
            channelScoped={Boolean(lockedChannel)}
            filtered={filtered}
            open={open}
            offset={filters.offset}
            turn={(offset) => {
              setFilters({ ...filters, offset });
              window.scrollTo(0, 0);
            }}
          />
        </>
      ) : (
        "markdown" in data &&
        data.id === id && (
          <Reader note={data} revision={revision} choose={(value) => open(id, value)} />
        )
      )}
    </section>
  );
}

type Branch = { count: number; files: Results["items"]; dirs: Map<string, Branch> };

function branches(results: Results) {
  const root: Branch = { count: results.total, files: [], dirs: new Map() };
  for (const [topic, count] of Object.entries(results.topics)) {
    let node = root;
    for (const part of topic.split("/").filter(Boolean)) {
      let child = node.dirs.get(part);
      if (!child) {
        child = { count: 0, files: [], dirs: new Map() };
        node.dirs.set(part, child);
      }
      node = child;
    }
    node.count += count;
  }
  for (const item of results.items) {
    const parts = item.path.split("/").slice(0, -1);
    let node = root;
    for (const part of parts) {
      let child = node.dirs.get(part);
      if (!child) {
        child = { count: 0, files: [], dirs: new Map() };
        node.dirs.set(part, child);
      }
      node = child;
    }
    node.files.push(item);
  }
  return root;
}

function TreeBranch({
  name,
  prefix,
  node,
  depth,
  filters,
  filterPath,
  openPath,
  resolving,
}: {
  name: string;
  prefix: string;
  node: Branch;
  depth: number;
  filters: Filters;
  filterPath: (path: string) => void;
  openPath: (path: string) => void;
  resolving?: { path: string; error?: string };
}) {
  return (
    <li>
      <div className="row">
        <button
          className="link"
          aria-label={prefix}
          aria-pressed={filters.path === prefix}
          onClick={() => filterPath(prefix)}
        >
          {name}
        </button>
        {depth === 0 && node.count > 0 && <small>{node.count}</small>}
      </div>
      {(node.dirs.size > 0 || node.files.length > 0) && (
        <ul className="plain stack memory-branch">
          {Array.from(node.dirs, ([child, branch]) => (
            <TreeBranch
              key={prefix + "/" + child}
              name={child}
              prefix={prefix + "/" + child}
              node={branch}
              depth={depth + 1}
              filters={filters}
              filterPath={filterPath}
              openPath={openPath}
              resolving={resolving}
            />
          ))}
          {node.files.map((file) => (
            <li key={file.id}>
              <a
                href={"?memory&path=" + encodeURIComponent(file.path)}
                aria-label={file.title + " — " + file.path}
                aria-disabled={resolving?.path === file.path}
                onClick={(event) => {
                  event.preventDefault();
                  openPath(file.path);
                }}
              >
                <code>{file.path}</code>
              </a>
            </li>
          ))}
        </ul>
      )}
    </li>
  );
}

function Overview({
  results,
  filters,
  filterPath,
  openPath,
  resolving,
}: {
  results: Results;
  filters: Filters;
  filterPath: (path: string) => void;
  openPath: (path: string) => void;
  resolving?: { path: string; error?: string };
}) {
  const root = branches(results);
  return (
    <section className="panel pad stack memory-overview" aria-label="MEMORY.md overview">
      <div className="between">
        <div className="tight">
          <h2>MEMORY.md</h2>
          <p>Visible notes by topic. Open a logical path to resolve its authorized file.</p>
        </div>
        {filters.path && (
          <button className="link" onClick={() => filterPath("")}>
            All topics
          </button>
        )}
      </div>
      <nav aria-label="Memory topic tree">
        <ul className="plain stack">
          {Array.from(root.dirs, ([topic, branch]) => (
            <TreeBranch
              key={topic}
              name={topic}
              prefix={topic}
              node={branch}
              depth={0}
              filters={filters}
              filterPath={filterPath}
              openPath={openPath}
              resolving={resolving}
            />
          ))}
        </ul>
      </nav>
      {resolving?.error && <p role="alert">{resolving.error}</p>}
    </section>
  );
}

function Index({
  results,
  channelScoped,
  filtered,
  open,
  offset,
  turn,
}: {
  results: Results;
  channelScoped: boolean;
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
          {channelScoped
            ? `${items.length} ${items.length === 1 ? "note" : "notes"} on this page`
            : `${total} visible ${total === 1 ? "note" : "notes"} · ${count} ${count === 1 ? "channel" : "channels"}`}
        </strong>
        {!channelScoped && last_updated && <p>Last updated {date(last_updated)}</p>}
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
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    heading.current?.focus({ preventScroll: true });
  }, [note.id, note.updated_at, revision]);
  const sources = /^C[A-Z0-9]{1,63}$/.test(note.channel)
    ? note.source_message_ts.filter((ts) => /^\d{1,12}\.\d{6}$/.test(ts))
    : [];
  return (
    <div className="grid wide">
      <article className="panel pad stack">
        <div className="tight">
          <code>{note.path}</code>
          <h2 ref={heading} tabIndex={-1}>
            {note.title}
          </h2>
          <p>
            {revision ? "Previous revision" : "Current version"}
            {note.revision !== undefined && ` · Revision ${note.revision}`} · Updated{" "}
            {date(note.updated_at)}
          </p>
        </div>
        <Markdown text={note.markdown} />
        {!!note.origins?.length && (
          <section className="tight divider">
            <h3>Fact sources</h3>
            {note.origins.map((origin) => (
              <div className="tight" key={origin.line}>
                {note.markdown.includes("\n") && (
                  <p>{note.markdown.split("\n")[origin.line - 1]}</p>
                )}
                <small>
                  Saved by {origin.author} on {date(origin.saved_at)} · {note.channel}
                  {origin.channel === note.channel &&
                    sources.includes(origin.message_ts) &&
                    /^\d{1,12}\.\d{6}$/.test(origin.thread_ts) && (
                      <>
                        {" "}
                        ·{" "}
                        <a
                          href={`https://slack.com/archives/${note.channel}/p${origin.message_ts.replace(".", "")}?thread_ts=${origin.thread_ts}`}
                          target="_blank"
                          rel="noopener noreferrer"
                        >
                          View thread in Slack ↗
                        </a>
                      </>
                    )}
                </small>
              </div>
            ))}
          </section>
        )}
        {note.link?.url.startsWith("https://") && (
          <p>
            Saved link ·{" "}
            <a
              href={note.link.url}
              target="_blank"
              rel="noreferrer noopener"
              referrerPolicy="no-referrer"
            >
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
            <p>
              Learned {date(note.learned_at)}. The author or a Hoot admin can ask Hoot in this
              channel to “forget that” followed by the exact note.
            </p>
          )}
          <p>
            When someone corrects Hoot in a Slack conversation, Hoot revises this note. Earlier
            versions stay readable under Revision history.
          </p>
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
              {item.revision !== undefined && `Revision ${item.revision} · `}
              {date(item.updated_at)}
            </button>
          ))}
        </div>
      </aside>
    </div>
  );
}
