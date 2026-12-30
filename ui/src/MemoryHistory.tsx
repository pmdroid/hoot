import { useEffect, useState } from "react";
import { ApiError } from "./api";
import type { Request } from "./types";

type Entry = { id: string; at: string; text: string; thread?: string };
type Page = { channel: string; days: number; entries: Entry[]; more: boolean };
type Props = { channel: string; request: Request; admin: boolean };

export function MemoryHistory({ compact, ...props }: Props & { compact?: boolean }) {
  const [open, setOpen] = useState(false);
  return (
    <section className="panel memory-changes stack" aria-label="Daily history">
      {compact ? (
        <button
          type="button"
          className="history-toggle row"
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          <span aria-hidden="true">{open ? "▾" : "▸"}</span> Daily history
        </button>
      ) : (
        <div className="between">
          <div className="tight">
            <h2>Daily history</h2>
            <p>Earlier discussions and archived notes from this channel.</p>
          </div>
          <button
            type="button"
            className="button"
            aria-expanded={open}
            onClick={() => setOpen(!open)}
          >
            {open ? "Hide history" : "Browse history"}
          </button>
        </div>
      )}
      {open && <Browser {...props} />}
    </section>
  );
}

function Browser({ request, channel, admin }: Props) {
  const path = "channels/" + encodeURIComponent(channel) + "/memory-history";
  const [term, setTerm] = useState("");
  const [filter, changeFilter] = useState<{ query: string; before?: string }>({ query: "" });
  const [page, setPage] = useState<Page>();
  const [error, setError] = useState("");
  const [busy, setBusy] = useState(false);
  const [confirm, setConfirm] = useState<string>();
  const [days, setDays] = useState<string>();

  function setFilter(next: typeof filter) {
    setPage(undefined);
    setError("");
    setConfirm(undefined);
    changeFilter(next);
  }
  useEffect(() => {
    const controller = new AbortController();
    const signal = controller.signal;
    let pending = false;
    const load = async () => {
      if (pending) return;
      pending = true;
      try {
        const result = await request<Page>(
          path,
          filter,
          AbortSignal.any([signal, AbortSignal.timeout(20000)]),
        );
        if (signal.aborted) return;
        if (result.channel !== channel) throw new Error();
        setPage(result);
        setError("");
      } catch {
        if (!signal.aborted) {
          setPage(undefined);
          setError("Could not load history. Check your access to this channel.");
        }
      } finally {
        pending = false;
      }
    };
    void load();
    const refresh = () => {
      if (!document.hidden) void load();
    };
    window.addEventListener("focus", refresh);
    const timer = window.setInterval(refresh, 60000);
    return () => {
      controller.abort();
      window.clearInterval(timer);
      window.removeEventListener("focus", refresh);
    };
  }, [request, path, filter, channel]);

  async function edit(input: object) {
    setBusy(true);
    setError("");
    try {
      await request(path, input, undefined, "PUT");
      setDays(undefined);
      setFilter({ query: filter.query });
    } catch (e) {
      setPage(undefined);
      setError(
        e instanceof ApiError && e.status === 409
          ? "History has changed. Reload before saving."
          : "Could not update this channel’s history.",
      );
    } finally {
      setBusy(false);
      setConfirm(undefined);
    }
  }

  const keep = Number(days ?? page?.days);
  return (
    <>
      <form
        className="actions"
        onSubmit={(e) => {
          e.preventDefault();
          setFilter({ query: term.trim() });
        }}
      >
        <input
          type="search"
          style={{ flex: "1 1 12rem", minWidth: 0 }}
          placeholder="Search daily notes"
          aria-label="Search daily notes"
          value={term}
          maxLength={128}
          onChange={(e) => setTerm(e.target.value)}
        />
        <button className="button" type="submit" disabled={busy}>
          Search
        </button>
        {filter.query && (
          <button
            type="button"
            className="link"
            onClick={() => {
              setTerm("");
              setFilter({ query: "" });
            }}
          >
            Clear search
          </button>
        )}
      </form>
      {error && (
        <div className="actions">
          <p role="alert">{error}</p>
          <button
            type="button"
            className="button"
            onClick={() => setFilter({ query: filter.query })}
          >
            Reload
          </button>
        </div>
      )}
      {!page && !error && <p role="status">Loading history…</p>}
      {page && (
        <>
          {!page.entries.length && (
            <p>{filter.query ? "No matching notes." : "No saved notes yet."}</p>
          )}
          {page.entries.map((entry, i) => {
            const date = entry.at.slice(0, 10);
            return (
              <div className="tight" key={entry.id}>
                {(i === 0 || page.entries[i - 1].at.slice(0, 10) !== date) && (
                  <h3>
                    {new Date(entry.at).toLocaleDateString(undefined, {
                      dateStyle: "long",
                      timeZone: "UTC",
                    })}
                  </h3>
                )}
                <p dir="auto" style={{ overflowWrap: "anywhere" }}>
                  {entry.text}
                </p>
                <div className="actions">
                  <small>
                    <time dateTime={entry.at}>{entry.at.slice(11, 16)} UTC</time>
                  </small>
                  {entry.thread && (
                    <a href={entry.thread} target="_blank" rel="noreferrer">
                      Slack thread
                    </a>
                  )}
                  {admin &&
                    (confirm === entry.id ? (
                      <>
                        <span>Remove this note for everyone?</span>
                        <button
                          type="button"
                          className="button danger"
                          disabled={busy}
                          onClick={() => void edit({ action: "delete", id: entry.id })}
                        >
                          Confirm deletion
                        </button>
                        <button
                          type="button"
                          className="link"
                          disabled={busy}
                          onClick={() => setConfirm(undefined)}
                        >
                          Cancel
                        </button>
                      </>
                    ) : (
                      <button
                        type="button"
                        className="link"
                        disabled={busy}
                        onClick={() => setConfirm(entry.id)}
                      >
                        Delete note
                      </button>
                    ))}
                </div>
              </div>
            );
          })}
          <div className="actions">
            {filter.before && (
              <button
                type="button"
                className="link"
                disabled={busy}
                onClick={() => setFilter({ query: filter.query })}
              >
                Newest notes
              </button>
            )}
            {page.more && (
              <button
                className="button"
                type="button"
                disabled={busy}
                onClick={() => setFilter({ ...filter, before: page.entries.at(-1)?.id })}
              >
                Older notes
              </button>
            )}
          </div>
          {admin ? (
            <form
              className="stack"
              onSubmit={(e) => {
                e.preventDefault();
                void edit({ action: "retention", days: keep, previous: page.days });
              }}
            >
              <div className="actions">
                <label htmlFor="memory-days">Keep history for</label>
                <input
                  style={{ width: "6em" }}
                  id="memory-days"
                  aria-label="History retention in days"
                  type="number"
                  min={1}
                  max={3650}
                  required
                  value={days ?? page.days}
                  onChange={(e) => setDays(e.target.value)}
                />
                <span>days</span>
                <button className="button" disabled={busy || keep === page.days} type="submit">
                  {keep < page.days ? "Save and delete older notes" : "Save retention"}
                </button>
              </div>
              {keep > 0 && keep < page.days && (
                <p role="alert">
                  Saving will permanently delete notes older than {keep} days for everyone in this
                  channel.
                </p>
              )}
            </form>
          ) : (
            <p>History is kept for {page.days} days.</p>
          )}
        </>
      )}
    </>
  );
}
