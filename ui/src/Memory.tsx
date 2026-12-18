import { useLocation, useNavigate } from "react-router";
import { useEffect, useRef, useState } from "react";
import { ApiError } from "./api";
import { SelectRow } from "./controls";
import { Markdown } from "./Markdown";
import { Projects } from "./Projects";
import type { Request } from "./types";

export const description =
  "Hoot learns from Slack conversations and updates these notes in the background.";
const uuid = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/;
const channelId = /^C[A-Z0-9]{1,63}$/;
type ChannelChoices = {
  channels: Record<string, number>;
  channel_names?: Record<string, string>;
  items?: FileInfo[];
};
type MemoryDocument = {
  channel: string;
  channel_name?: string;
  sections: (FileInfo & { markdown: string })[];
  updated_at?: string | null;
  truncated?: boolean;
};
type FileInfo = {
  saved_by?: string;
  id: string;
  title: string;
  path?: string;
  channel: string;
  updated_at: string;
  revision?: number;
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

type Loaded<T> = { request: Request; path: string; data?: T; error?: string };

function useMemory<T>(request: Request, path: string) {
  const [result, setResult] = useState<Loaded<T>>();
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
      request<T>(path, undefined, AbortSignal.any([signal, AbortSignal.timeout(20000)]))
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
                    ? "This Memory address is invalid."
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

export function Memory({
  request,
  lockedChannel,
  onAllMemory,
}: {
  request: Request;
  lockedChannel?: string;
  onAllMemory?: () => void;
}) {
  const route = useNavigate();
  const params = new URLSearchParams(useLocation().search);
  const rawId = params.get("memory") || "";
  const oldPath = params.get("path") || "";
  const revision = params.get("revision") || "";
  const wanted = lockedChannel || params.get("memory_channel") || "";
  const [view, setView] = useState<"notes" | "projects">("notes");
  const active = view === "notes";
  const pathLookup = useMemory<ChannelChoices>(
    request,
    active && !rawId && oldPath.endsWith(".md")
      ? "memory?" +
          new URLSearchParams({
            path: oldPath,
            limit: "1",
            ...(lockedChannel ? { channel: lockedChannel } : {}),
          })
      : "",
  );
  const item = pathLookup.data?.items?.find(
    (section) =>
      section.path === oldPath &&
      channelId.test(section.channel) &&
      (!lockedChannel || lockedChannel === section.channel),
  );
  const id = rawId || item?.id || "";
  const validLegacy = uuid.test(id) && (!revision || uuid.test(revision));
  const legacyPath =
    active && validLegacy
      ? "memory/" +
        id +
        (revision ? "/revisions/" + revision : "") +
        (lockedChannel ? "?channel=" + encodeURIComponent(lockedChannel) : "")
      : "";
  const legacy = useMemory<Note>(request, legacyPath);
  const choices = useMemory<ChannelChoices>(
    request,
    active && !lockedChannel ? "memory?limit=1&channel_names=true" : "",
  );
  const channels = Object.keys(choices.data?.channels ?? {}).filter((value) =>
    channelId.test(value),
  );
  const legacyChannel = legacy.data?.channel;
  const selected =
    wanted ||
    (legacyChannel && channelId.test(legacyChannel) ? legacyChannel : "") ||
    (!id && !revision && !lockedChannel ? (channels[0] ?? "") : "");
  const validChannel = channelId.test(selected);
  const aggregate = useMemory<MemoryDocument>(
    request,
    active && validChannel && !validLegacy
      ? "channels/" + encodeURIComponent(selected) + "/memory-document"
      : "",
  );
  const doc = aggregate.data?.channel === selected ? aggregate.data : undefined;
  function label(channel: string) {
    const name = (
      choices.data?.channel_names?.[channel] ?? (doc?.channel === channel ? doc.channel_name : "")
    )?.trim();
    return name ? "#" + name.replace(/^#/, "") : channel;
  }
  const inspected =
    legacy.data &&
    legacy.data.channel === selected &&
    legacy.data.id === id &&
    !legacy.data.path?.startsWith("personal/")
      ? legacy.data
      : undefined;

  function open(channel: string, section = "", history = "") {
    const query = new URLSearchParams();
    if (lockedChannel) {
      query.set("channel", lockedChannel);
      query.set("tab", "memory");
    } else if (channel) query.set("memory_channel", channel);
    if (!lockedChannel || section) query.set("memory", section);
    if (history) query.set("revision", history);
    void route("/?" + query.toString());
  }

  const tabs = lockedChannel ? (
    <div className="actions" role="group" aria-label="Memory view">
      <button
        type="button"
        className={active ? "button primary" : "button"}
        aria-pressed={active}
        onClick={() => setView("notes")}
      >
        Notes
      </button>
      <button
        type="button"
        className={active ? "button" : "button primary"}
        aria-pressed={!active}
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
  if (!active)
    return (
      <section className={memoryClass} aria-label="Projects view">
        <h2>Memory</h2>
        {tabs}
        <Projects request={request} channel={lockedChannel} />
      </section>
    );

  const addressError =
    ((id || revision) && !validLegacy) || (wanted && !validChannel)
      ? "This Memory address is invalid."
      : undefined;
  const scopeError =
    (legacy.data && !inspected) || (aggregate.data && !doc)
      ? "This memory is unavailable in the selected channel."
      : undefined;
  const error =
    addressError ||
    scopeError ||
    pathLookup.error ||
    legacy.error ||
    aggregate.error ||
    (!selected ? choices.error : undefined);
  return (
    <section className={memoryClass} aria-label="Channel memory">
      {lockedChannel && <h2>Memory</h2>}
      {tabs}
      {!lockedChannel && (
        <SelectRow
          label="Channel"
          value={selected || ""}
          options={[
            ...(selected && !channels.includes(selected)
              ? [{ value: selected, label: label(selected) }]
              : []),
            ...(!selected ? [{ value: "", label: "Select a channel" }] : []),
            ...channels.map((channel) => ({ value: channel, label: label(channel) })),
          ]}
          disabled={!channels.length}
          reason="No channels with visible memory."
          onChange={(value) => open(value)}
        />
      )}
      {error ? (
        <div className="actions">
          <p role="alert">{error}</p>
          {!addressError && !scopeError && (
            <button
              type="button"
              className="button"
              onClick={
                pathLookup.error
                  ? pathLookup.retry
                  : legacy.error
                    ? legacy.retry
                    : aggregate.error
                      ? aggregate.retry
                      : choices.retry
              }
            >
              Retry
            </button>
          )}
          {validLegacy && (
            <button type="button" className="link" onClick={() => open(selected)}>
              Back to current memory
            </button>
          )}
        </div>
      ) : validLegacy && !inspected ? (
        <p role="status">Loading Memory…</p>
      ) : inspected ? (
        <>
          <button type="button" className="link" onClick={() => open(selected)}>
            ← Back to MEMORY.md
          </button>
          <Reader
            note={inspected}
            revision={revision}
            choose={(value) => open(selected, id, value)}
          />
        </>
      ) : !selected && choices.data ? (
        <p className="panel pad">No channel memory is visible yet.</p>
      ) : !doc ? (
        <p role="status">Loading Memory…</p>
      ) : (
        <article className="panel pad stack" aria-label="MEMORY.md">
          <div className="tight">
            <h2>MEMORY.md</h2>
            <p>
              {label(selected)}
              {doc.updated_at && " · Updated " + date(doc.updated_at)}
            </p>
          </div>
          {!doc.sections.length && <p>No saved context is visible in this channel yet.</p>}
          {doc.sections
            .filter(
              (section) => section.channel === selected && !section.path?.startsWith("personal/"),
            )
            .map((section) => (
              <section key={section.id} className="divider stack" aria-label={section.title}>
                <h3>{section.title}</h3>
                <Markdown text={section.markdown} />
                <p className="row">
                  <small>
                    {section.saved_by ? "Saved by @" + section.saved_by + " · " : ""}
                    {date(section.updated_at)}
                  </small>
                  <button type="button" className="link" onClick={() => open(selected, section.id)}>
                    Sources and revision history
                  </button>
                </p>
              </section>
            ))}
          {doc.truncated && <p>Some sections are omitted from this view.</p>}
        </article>
      )}
    </section>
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
          <code>MEMORY.md</code>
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
          {revision && (
            <button type="button" className="link" onClick={() => choose("")}>
              Current version
            </button>
          )}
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
