import { useUnsavedChanges } from "./guard";
import { Heading } from "./shared";
import { ChannelName } from "./WorkspaceUsage";
import { Pencil, Search, ChevronRight } from "lucide-react";
import { useLocation, useNavigate } from "react-router";
import { useCallback, useEffect, useRef, useState, type FormEvent } from "react";
import { ApiError } from "./api";
import { SelectRow } from "./controls";
import { MemoryHistory } from "./MemoryHistory";
import { Markdown } from "./Markdown";
import type { Channel, Request } from "./types";

export const description = "Shared context Hoot and your team can edit, one document per channel.";
const channelId = /^C[A-Z0-9]{1,63}$/;
type MemorySummary = Channel & {
  preview?: string;
  revision?: number;
  updated_at?: string | null;
  source?: string | null;
};
type ChannelChoices = { channels: MemorySummary[] };

function excerpt(text?: string) {
  return text
    ?.split(/\r?\n/)
    .map((line) => line.replace(/^\s*(?:#{1,6} |[-*>] )/, "").trim())
    .filter(Boolean)
    .join(" · ");
}

function MemoryStamp({ item }: { item: MemorySummary }) {
  if (!item.revision) return null;
  const date = item.updated_at ? new Date(item.updated_at) : null;
  const source =
    item.source === "automatic"
      ? "Automatic"
      : item.source === "dashboard"
        ? "Dashboard"
        : item.source === "slack"
          ? "Slack"
          : null;
  return (
    <small className="memory-stamp">
      {source && <span>{source} · </span>}v{item.revision}
      {date && (
        <time dateTime={item.updated_at ?? undefined} title={date.toLocaleString()}>
          {date.toLocaleDateString(undefined, { month: "short", day: "numeric", year: "numeric" })}
        </time>
      )}
    </small>
  );
}
type MemoryDocument = {
  channel: string;
  channel_name: string;
  markdown: string;
  revision: number;
  can_edit: boolean;
  automatic: boolean;
};

type MemoryChange = {
  revision: number;
  at: string;
  actor: string;
  source: string;
  kind: string;
  bytes_before: number;
  bytes_after: number;
};
type MemoryChanges = { channel: string; changes: MemoryChange[] };
const sources: Record<string, string> = {
  dashboard: "Saved in the dashboard by",
  slack: "Saved by Hoot, asked in Slack by",
};
const kinds: Record<string, string> = { replace: "Replaced", append: "Added to", edit: "Edited" };

type Loaded<T> = { request: Request; path: string; data?: T; error?: string; denied?: boolean };

function statusOf(error: unknown) {
  return error instanceof ApiError ? error.status : 0;
}

function deniesAccess(status: number) {
  return status === 401 || status === 403 || status === 404;
}

function useMemory<T extends { revision?: number } | ChannelChoices>(
  request: Request,
  path: string,
) {
  const [result, setResult] = useState<Loaded<T>>();
  const [attempt, retry] = useState(0);
  const invalidated = useRef(0);
  const current = result?.request === request && result.path === path ? result : undefined;

  const accept = useCallback(
    (data: T, fromRead = true) => {
      setResult((previous) => {
        const same = previous?.request === request && previous.path === path ? previous : undefined;
        if (!fromRead && same?.denied) return previous;
        const old = same?.data;
        // A focus-triggered GET may finish after a save. Do not reinstate that stale version.
        if (
          old &&
          "revision" in old &&
          "revision" in data &&
          (old.revision ?? 0) > (data.revision ?? 0)
        )
          return previous;
        return { request, path, data };
      });
    },
    [request, path],
  );

  useEffect(() => {
    let controller: AbortController | undefined;
    let timer: number;
    let pending = false;
    function load() {
      if (pending || document.hidden || !path) return;
      window.clearTimeout(timer);
      pending = true;
      controller = new AbortController();
      const { signal } = controller;
      const started = invalidated.current;
      request<T>(path, undefined, AbortSignal.any([signal, AbortSignal.timeout(20000)]))
        .then((data) => {
          if (!signal.aborted && started === invalidated.current) accept(data);
        })
        .catch((error) => {
          if (signal.aborted || started !== invalidated.current) return;
          const status = statusOf(error);
          setResult((previous) => {
            const data =
              !deniesAccess(status) && previous?.request === request && previous.path === path
                ? previous.data
                : undefined;
            return {
              request,
              path,
              data,
              denied: deniesAccess(status),
              error: deniesAccess(status)
                ? "Memory access has ended. Sign in again or check your Slack access."
                : "Could not refresh Memory. Try again.",
            };
          });
        })
        .finally(() => {
          if (signal.aborted) return;
          pending = false;
          timer = window.setTimeout(load, 60000);
        });
    }
    load();
    window.addEventListener("focus", load);
    document.addEventListener("visibilitychange", load);
    return () => {
      controller?.abort();
      window.clearTimeout(timer);
      window.removeEventListener("focus", load);
      document.removeEventListener("visibilitychange", load);
    };
  }, [request, path, attempt, accept]);

  return {
    ...current,
    accept,
    deny: () => {
      invalidated.current++;
      setResult({
        request,
        path,
        error: "Memory access has ended. Sign in again or check your Slack access.",
        denied: true,
      });
    },
    retry: () => retry((n) => n + 1),
  };
}

function channelLabel(name: string, id: string) {
  return name.trim() ? "#" + name.trim().replace(/^#/, "") : id;
}

export function Memory({
  request,
  admin,
  lockedChannel,
  onDenied,
  onAllMemory,
  onChannel,
}: {
  request: Request;
  admin?: boolean;
  lockedChannel?: string;
  onDenied?: () => void;
  onChannel?: (id: string) => void;
  onAllMemory?: () => void;
}) {
  const [switching, setSwitching] = useState(false);
  const [toggleError, setToggleError] = useState<string>();
  const route = useNavigate();
  const [query, setQuery] = useState("");
  const search = useLocation().search;
  const selected = lockedChannel || new URLSearchParams(search).get("memory_channel") || "";
  const choices = useMemory<ChannelChoices>(
    request,
    lockedChannel ? "" : selected ? "memory/channels" : "memory/channels?previews=true",
  );
  const channels = (choices.data?.channels ?? []).filter(({ id }) => channelId.test(id));
  const valid =
    channelId.test(selected) && (!!lockedChannel || channels.some(({ id }) => id === selected));
  const path = valid ? "channels/" + encodeURIComponent(selected) + "/memory-document" : "";
  const resource = useMemory<MemoryDocument>(request, path);
  const doc = resource.data?.channel === selected ? resource.data : undefined;
  useEffect(() => {
    if (resource.denied) onDenied?.();
  }, [resource.denied, onDenied]);

  function open(channel: string) {
    void route("/?memory&" + new URLSearchParams({ memory_channel: channel }).toString());
  }

  if (!selected) {
    const needle = query.trim().replace(/^#/, "").toLowerCase();
    const matches = channels.filter((c) =>
      (c.name + " " + (c.preview ?? "")).toLowerCase().includes(needle),
    );
    return (
      <>
        <div className="between report-heading">
          <div>
            <Heading>Memory</Heading>
            <p>Shared context Hoot remembers separately for each channel.</p>
          </div>
          <label className="report-search row">
            <Search size={16} />
            <input
              type="search"
              placeholder="Search memories"
              aria-label="Search memories"
              value={query}
              onChange={(e) => setQuery(e.target.value)}
            />
          </label>
        </div>
        {choices.error && (
          <div className="between">
            <p role="alert">{choices.error}</p>
            <button className="button" onClick={choices.retry}>
              Retry
            </button>
          </div>
        )}
        {!choices.data && !choices.error && <p role="status">Loading Memory…</p>}
        {choices.data && (
          <section className="panel" aria-label="Channel memory">
            {matches.map((c) => (
              <button
                key={c.id}
                className="report-item memory-row row"
                onClick={() => (onChannel ?? open)(c.id)}
              >
                <ChannelName name={c.name} />
                <span className="grow">{excerpt(c.preview) || "No saved memory"}</span>
                <MemoryStamp item={c} />
                <ChevronRight size={16} />
              </button>
            ))}
            {!matches.length && (
              <p className="overview-footer">
                {channels.length ? "No matching memories." : "No channels with available memory."}
              </p>
            )}
          </section>
        )}
      </>
    );
  }
  const actions = lockedChannel && onAllMemory && (
    <div className="actions">
      <button type="button" className="link" onClick={onAllMemory}>
        All memory
      </button>
    </div>
  );

  const invalid =
    !!selected && (!channelId.test(selected) || (!lockedChannel && !!choices.data && !valid));
  const mismatch = !!resource.data && !doc;
  const error = invalid
    ? "Memory is unavailable in this channel."
    : mismatch
      ? "Hoot could not verify the channel for this document."
      : resource.error || choices.error;
  return (
    <section className="stack memory" aria-label="Channel memory">
      {actions}
      {!lockedChannel && (
        <div className="between">
          <Heading>Memory</Heading>
          <button className="link" onClick={() => void route("/?memory")}>
            All memory
          </button>
        </div>
      )}
      {!lockedChannel && !!channels.length && (
        <SelectRow
          label="Channel"
          value={valid ? selected : ""}
          options={[
            ...(!valid ? [{ value: "", label: "Select a channel" }] : []),
            ...channels.map(({ id, name }) => ({ value: id, label: channelLabel(name, id) })),
          ]}
          onChange={open}
        />
      )}
      {error && (
        <div className="actions">
          <p role="alert">{error}</p>
          {!invalid && !mismatch && (
            <button
              type="button"
              className="button"
              onClick={resource.error ? resource.retry : choices.retry}
            >
              Retry
            </button>
          )}
        </div>
      )}
      {doc ? (
        <>
          <div className={lockedChannel ? "panel channel-memory-card" : "stack"}>
            <Document
              inChannel={!!lockedChannel}
              key={selected + ":" + doc.can_edit}
              doc={doc}
              save={async (markdown, revision, signal) => {
                try {
                  const saved = await request<MemoryDocument>(
                    path,
                    { markdown, revision },
                    signal,
                    "PUT",
                  );
                  if (saved.channel !== selected) {
                    resource.deny();
                    return;
                  }
                  resource.accept(saved, false);
                } catch (error) {
                  if (signal.aborted) return;
                  if (deniesAccess(statusOf(error))) resource.deny();
                  if (statusOf(error) === 409) resource.retry();
                  throw error;
                }
              }}
            />
            {typeof doc.automatic === "boolean" && (
              <div className="between memory-automatic">
                <p>
                  Automatic memory is {doc.automatic ? "on" : "off"}.{" "}
                  {!lockedChannel &&
                    doc.automatic &&
                    "After a minute of quiet, Hoot can add facts, preferences and decisions from new messages to MEMORY.md."}
                </p>
                {admin && (
                  <button
                    type="button"
                    className="button"
                    disabled={switching}
                    onClick={async () => {
                      setSwitching(true);
                      setToggleError(undefined);
                      try {
                        await request(
                          "channels/" + encodeURIComponent(selected) + "/automatic-memory",
                          { enabled: !doc.automatic },
                          undefined,
                          "PUT",
                        );
                      } catch (error) {
                        if (deniesAccess(statusOf(error))) resource.deny();
                        else setToggleError("Could not change automatic memory. Please try again.");
                      } finally {
                        setSwitching(false);
                        resource.retry();
                      }
                    }}
                  >
                    {doc.automatic ? "Turn off automatic memory" : "Turn on automatic memory"}
                  </button>
                )}
              </div>
            )}
            {toggleError && <p role="alert">{toggleError}</p>}
            <MemoryHistory
              key={selected + ":" + doc.revision}
              request={request}
              channel={selected}
              admin={!!admin}
              compact={!!lockedChannel}
            />
          </div>
          <Changes request={request} channel={selected} revision={doc.revision} />
        </>
      ) : (
        !error && <p role="status">Loading Memory…</p>
      )}
    </section>
  );
}

/** Who changed the document lately. The list carries sizes, never document text. */
function Changes({
  request,
  channel,
  revision,
}: {
  request: Request;
  channel: string;
  revision: number;
}) {
  const [history, setHistory] = useState<MemoryChanges>();
  useEffect(() => {
    const controller = new AbortController();
    const { signal } = controller;
    request<MemoryChanges>(
      "channels/" + encodeURIComponent(channel) + "/memory-changes",
      undefined,
      AbortSignal.any([signal, AbortSignal.timeout(20000)]),
    )
      .then((data) => {
        if (!signal.aborted) setHistory(data);
      })
      .catch(() => {
        if (!signal.aborted) setHistory(undefined);
      });
    return () => controller.abort();
  }, [request, channel, revision]);
  // Asked again after every new revision; a failed read only hides this secondary list.
  const changes = history?.channel === channel ? history.changes : [];
  if (!changes.length) return null;
  return (
    <section className="panel memory-changes" aria-label="Recent changes">
      <h2>Recent changes</h2>
      <ul>
        {changes.map((change) => (
          <li key={change.revision}>
            <time dateTime={change.at}>{new Date(change.at).toLocaleString()}</time>
            <span>
              {change.source === "automatic" ? (
                "Saved automatically by Hoot"
              ) : (
                <>
                  {sources[change.source] ?? "Changed by"} <code>{change.actor}</code>
                </>
              )}
            </span>
            <small>
              {kinds[change.kind] ?? "Changed"} · {change.bytes_before.toLocaleString()} →{" "}
              {change.bytes_after.toLocaleString()} bytes
            </small>
          </li>
        ))}
      </ul>
    </section>
  );
}

function Document({
  inChannel,
  doc,
  save,
}: {
  inChannel: boolean;
  doc: MemoryDocument;
  save: (markdown: string, revision: number, signal: AbortSignal) => Promise<void>;
}) {
  const [draft, setDraft] = useState<{ markdown: string; revision: number }>();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const inFlight = useRef<AbortController>(null);
  const button = useRef<HTMLButtonElement>(null);
  const editor = useRef<HTMLTextAreaElement>(null);
  const restoreFocus = useRef(false);
  const editing = doc.can_edit && !!draft;
  useUnsavedChanges(inChannel && editing && draft.markdown !== doc.markdown);

  useEffect(() => () => inFlight.current?.abort(), []);
  useEffect(() => {
    if (editing) editor.current?.focus();
    else if (restoreFocus.current) button.current?.focus();
  }, [editing]);

  function close() {
    restoreFocus.current = true;
    setDraft(undefined);
    setError(undefined);
  }

  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!doc.can_edit || !draft || inFlight.current || draft.revision !== doc.revision) return;
    const controller = new AbortController();
    inFlight.current = controller;
    setError(undefined);
    setSaving(true);
    try {
      await save(draft.markdown, draft.revision, controller.signal);
      if (!controller.signal.aborted) close();
    } catch (error) {
      if (!controller.signal.aborted)
        setError(
          statusOf(error) === 409
            ? "This document changed while you were editing. Copy your draft if needed, then close and reopen the editor."
            : "Could not save Memory. Your draft has been kept.",
        );
    } finally {
      if (!controller.signal.aborted) setSaving(false);
      if (inFlight.current === controller) inFlight.current = null;
    }
  }

  return (
    <article className="panel memory-document" aria-label="MEMORY.md">
      <header className="memory-document-header">
        <div className="tight">
          <h2>{inChannel ? "Channel memory" : "MEMORY.md"}</h2>
          {!inChannel && <p>{channelLabel(doc.channel_name, doc.channel)}</p>}
        </div>
        {doc.can_edit && !editing && (
          <button
            type="button"
            className="button"
            ref={button}
            onClick={() => setDraft({ markdown: doc.markdown, revision: doc.revision })}
          >
            {inChannel && <Pencil size={14} />} Edit
          </button>
        )}
      </header>
      {editing && draft ? (
        <form className="stack memory-document-content" onSubmit={(event) => void submit(event)}>
          <label htmlFor="memory-markdown">Markdown</label>
          <textarea
            id="memory-markdown"
            ref={editor}
            rows={12}
            spellCheck={false}
            value={draft.markdown}
            readOnly={saving}
            onChange={(event) => setDraft({ ...draft, markdown: event.target.value })}
          />
          {(error || draft.revision !== doc.revision) && (
            <p role="alert">
              {error ||
                "This document changed while you were editing. Copy your draft if needed, then close and reopen the editor."}
            </p>
          )}
          {!draft.markdown.trim() && doc.markdown.trim() && (
            <p>
              Clearing this document also erases daily notes and stored thread history for everyone
              in the channel. Only an admin can clear saved daily notes.
            </p>
          )}
          <div className="actions">
            <button
              type="submit"
              className="button primary"
              disabled={
                saving || draft.revision !== doc.revision || draft.markdown === doc.markdown
              }
            >
              {saving ? "Saving…" : "Save"}
            </button>
            <button type="button" className="button" disabled={saving} onClick={close}>
              Cancel
            </button>
          </div>
        </form>
      ) : (
        <div className="memory-document-content">
          {doc.markdown.trim() ? (
            <Markdown text={doc.markdown} />
          ) : (
            <p className="memory-empty">This document is empty.</p>
          )}
        </div>
      )}
    </article>
  );
}
