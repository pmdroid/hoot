import { EventSummary, type AppAction } from "./Activity";
import {
  lastActive,
  elapsed,
  ChannelTrend,
  durationLabel,
  rate,
  PeriodPicker,
  useWorkspaceUsage,
  ChannelLabels,
  ChannelCells,
} from "./WorkspaceUsage";
import {
  ArrowRight,
  ChevronRight,
  Clock,
  Eye,
  Copy,
  Pause as PauseIcon,
  Play,
  Pencil,
  Search,
} from "lucide-react";
import { dollars, ChannelCosts, useCosts, limit as budgetLabel } from "./Costs";
import { CustomSkills } from "./CustomSkills";
import { ChannelCiAutofix } from "./GitHubCiAutofix";
import { Link, useNavigate, useLocation } from "react-router";
import { useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent, ReactNode } from "react";
import { ApiError, client } from "./api";
import { NetworkDomain } from "./NetworkDomain";
import { Memory } from "./Memory";
import { NativeMcpChannelAccess } from "./NativeMcpChannelAccess";
import { ImageGeneration, type ImageGenerationState } from "./ImageGeneration";
import { Sandbox, type SandboxState } from "./Sandbox";
import { GitHubCache, type GitHubCacheState } from "./GitHubCache";
import { Heading, PluginMark } from "./shared";
import { ChannelPin, ShellIcon, type ShellChannel } from "./Shell";
import { Dialog, SaveBar, useDraft } from "./controls";
import { useUnsavedChanges } from "./guard";
import type { ChannelPlugin, Session, Settings } from "./types";

export const TAB_IDS = [
  "general",
  "access",
  "memory",
  "automations",
  "activity",
  // Legacy tab ids stay valid so old links reach the grouped views.
  "scheduled",
  "triggers",
  "artifacts",
] as const;
export type Tab = (typeof TAB_IDS)[number];
export type ChannelDestination =
  | { kind: "channels" }
  | { kind: "channel"; channel: string; tab: Tab };

const CHANNEL_ID = /^C[A-Z0-9]{1,63}$/;
const DESTINATION_KEY = "hoot-channel-destination";

export function parseTab(value: string | null): Tab {
  return TAB_IDS.includes(value as Tab) ? (value as Tab) : "general";
}

export function destinationFromSearch(search = location.search): ChannelDestination | undefined {
  const query = new URLSearchParams(search);
  if (query.has("channels")) return { kind: "channels" };
  const channel = query.get("channel");
  if (channel && CHANNEL_ID.test(channel)) {
    return { kind: "channel", channel, tab: parseTab(query.get("tab")) };
  }
  return undefined;
}

export function rememberDestination(destination: ChannelDestination) {
  try {
    sessionStorage.setItem(DESTINATION_KEY, JSON.stringify(destination));
  } catch {
    /* storage may be blocked */
  }
}

export function savedDestination(): ChannelDestination | undefined {
  try {
    const raw = sessionStorage.getItem(DESTINATION_KEY);
    if (!raw) return undefined;
    const value = JSON.parse(raw) as Partial<ChannelDestination>;
    if (value.kind === "channels") return { kind: "channels" };
    if (
      value.kind === "channel" &&
      typeof value.channel === "string" &&
      CHANNEL_ID.test(value.channel)
    ) {
      return { kind: "channel", channel: value.channel, tab: parseTab(value.tab ?? null) };
    }
  } catch {
    /* ignore corrupt storage */
  }
  return undefined;
}

export function clearSavedDestination() {
  try {
    sessionStorage.removeItem(DESTINATION_KEY);
  } catch {
    /* ignore */
  }
}

export function destinationUrl(destination: ChannelDestination) {
  if (destination.kind === "channels") return "/?channels";
  return "/?" + new URLSearchParams({ channel: destination.channel, tab: destination.tab });
}

function message(error: unknown, fallback = "Could not load channel.") {
  if (error instanceof ApiError) {
    if (error.status === 403 || error.status === 404)
      return "This channel is unavailable or your access has ended.";
    if (error.status === 503)
      return "Channel access is temporarily unavailable. Access is unknown until Slack can be checked.";
    return error.message || fallback;
  }
  return fallback;
}

function denied(error: unknown) {
  return error instanceof ApiError && (error.status === 403 || error.status === 404);
}

const emptyDraft = {
  mode: "",
  instructions: "",
  sleepDays: "",
  lockInstructions: false,
};

type Summary = {
  id: string;
  name: string;
  active: boolean;
  paused?: boolean;
  mode: string;
  state?: string;
  sleep_state?: string;
  sleeping?: boolean;
  sleep_after_seconds?: number;
  last_engagement_at?: string;
  behavior_revision: number;
  locks?: { mode?: boolean; instructions?: boolean };
  capabilities?: Record<string, boolean>;
  instructions?: string | null;
  channel_instructions?: string | null;
  is_admin?: boolean;
  can_edit_mode?: boolean;
  can_edit_instructions?: boolean;
  can_manage_access?: boolean;
  instruction_char_limit?: number;
  workspace_guidance?:
    | string
    | {
        revision?: number;
        instructions?: string | null;
        text?: string | null;
        updated_by?: string | null;
      };
  sleep_after_days?: number;
};

const stateLabels: Record<string, string> = {
  active: "Active",
  paused: "Paused",
  sleeping: "Sleeping",
  locked: "Locked",
};

function stateOf(row: Summary) {
  if (row.state) return row.state;
  if (row.paused || row.active === false) return "paused";
  if (row.sleeping) return "sleeping";
  return "active";
}

export function ChannelContent({
  session,
  destination,
  workspace,
  onGlobal,
  onKnown,
  onRevision,
  refreshSettings,
}: {
  session: Session;
  destination: ChannelDestination;
  workspace?: Settings;
  onGlobal: (href: string) => void;
  onKnown: (channel: ShellChannel) => void;
  onRevision: (revision: number, channel: string, active: boolean) => void;
  refreshSettings: () => void;
}) {
  const route = useNavigate();
  function go(next: ChannelDestination) {
    const href = destinationUrl(next);
    if (location.pathname + location.search !== href) void route(href);
  }
  if (destination.kind === "channels")
    return (
      <ChannelsDirectory
        csrf={session.csrf}
        session={session}
        onGlobal={onGlobal}
        onAdded={refreshSettings}
        onOpen={(channel) => go({ kind: "channel", channel, tab: "general" })}
      />
    );
  return (
    <ChannelPage
      key={destination.channel}
      workspace={workspace}
      onRevision={onRevision}
      refreshSettings={refreshSettings}
      csrf={session.csrf}
      channel={destination.channel}
      tab={destination.tab}
      onKnown={onKnown}
      onNavigate={(tab) => go({ kind: "channel", channel: destination.channel, tab })}
      onBack={() => go({ kind: "channels" })}
      onGlobal={onGlobal}
    />
  );
}

function ChannelsDirectory({
  csrf,
  session,
  onGlobal,
  onAdded,
  onOpen,
}: {
  csrf: string;
  session: Session;
  onGlobal: (href: string) => void;
  onAdded: () => void;
  onOpen: (channel: string) => void;
}) {
  const admin = session.role === "owner" || session.role === "admin";
  const [adding, setAdding] = useState(false);
  const usageRequest = useMemo(
    () => (admin ? client(new AbortController().signal, csrf) : undefined),
    [admin, csrf],
  );
  const usage = useWorkspaceUsage(usageRequest);
  const route = useNavigate();
  const location = useLocation();
  // Router transitions can lag a keystroke. Keep the controlled input synchronous
  // and use the history entry to restore the filters when returning to this page.
  const [draft, setDraft] = useState<{ query: string; status: string }>();
  const saved = draft ?? location.state?.directory;
  const query: string = typeof saved?.query === "string" ? saved.query : "";
  const status: string =
    saved?.status === "active" || saved?.status === "paused" ? saved.status : "all";
  function filter(query: string, status: string) {
    const directory = { query, status };
    setDraft(directory);
    void route(location.pathname + location.search, {
      replace: true,
      state: { directory },
    });
  }
  const filters = new URLSearchParams();
  if (query.trim()) filters.set("q", query.trim().replace(/^#/, ""));
  if (status !== "all") filters.set("active", String(status === "active"));
  const search = filters.toString();
  const paging = useRef<AbortController | null>(null);

  const [rows, setRows] = useState<Summary[]>();
  const [nextCursor, setNextCursor] = useState<string | null>(null);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string>();
  const [append, setAppend] = useState(false);

  useEffect(() => {
    const controller = new AbortController();
    const request = client(controller.signal, csrf);
    // oxlint-disable-next-line react/set-state-in-effect -- Loading is the external sync for a new query.
    setLoading(true);
    // oxlint-disable-next-line react/set-state-in-effect -- Clearing the prior query error is the external sync.
    setError(undefined);
    const timer = window.setTimeout(() => {
      request<{ channels: Summary[]; next_cursor?: string | null }>("channels?" + search)
        .then((data) => {
          if (controller.signal.aborted) return;
          setRows(data.channels);
          setNextCursor(data.next_cursor ?? null);
          setAppend(false);
          setLoading(false);
        })
        .catch((e) => {
          if (controller.signal.aborted) return;
          setRows(undefined);
          setNextCursor(null);
          setError(message(e, "Could not load channels."));
          setLoading(false);
        });
    }, 200);
    return () => {
      controller.abort();
      paging.current?.abort();
      window.clearTimeout(timer);
    };
  }, [csrf, search]);

  async function more() {
    if (!nextCursor || loading || append) return;
    const controller = new AbortController();
    paging.current = controller;
    setAppend(true);
    try {
      const params = new URLSearchParams(search);
      params.set("cursor", nextCursor);
      const data = await client(
        controller.signal,
        csrf,
      )<{
        channels: Summary[];
        next_cursor?: string | null;
      }>("channels?" + params);
      if (controller.signal.aborted) return;
      setRows((current) => {
        const seen = new Set((current ?? []).map((row) => row.id));
        return [...(current ?? []), ...data.channels.filter((row) => !seen.has(row.id))];
      });
      setNextCursor(data.next_cursor ?? null);
    } catch (e) {
      if (controller.signal.aborted) return;
      setError(message(e, "Could not load more channels."));
    } finally {
      if (!controller.signal.aborted) setAppend(false);
    }
  }

  return (
    <>
      <div className="content stack channels directory-page">
        <div className="between directory-heading">
          <div className="tight">
            <Heading>Channels</Heading>
            <p>Manage where Hoot replies and what it can access.</p>
          </div>
          {admin && <PeriodPicker period={usage.period} onChange={usage.changePeriod} />}
        </div>
        <section className="panel directory-card" aria-label="Channel directory">
          {admin && usage.failed && (
            <div className="notice between" role="alert">
              Usage data is unavailable.
              <button className="button" onClick={usage.retry}>
                Retry
              </button>
            </div>
          )}
          {adding && admin && (
            <ChannelOnboarding
              csrf={csrf}
              onCancel={() => setAdding(false)}
              onDone={(channel) => {
                setAdding(false);
                onAdded();
                onOpen(channel);
              }}
              onGlobal={onGlobal}
            />
          )}
          <div className="directory-filters">
            <label className="row">
              <Search size={17} />
              <input
                type="search"
                aria-label="Search channels"
                autoComplete="off"
                placeholder="Search channels"
                value={query}
                onChange={(event) => filter(event.target.value, status)}
              />
            </label>
            <div className="directory-switch" role="group" aria-label="Channel status">
              {["All", "Active", "Paused"].map((label) => (
                <button
                  type="button"
                  key={label}
                  aria-pressed={status === label.toLowerCase()}
                  onClick={() => filter(query, label.toLowerCase())}
                >
                  {label}
                </button>
              ))}
            </div>
            {admin && (
              <button className="button" onClick={() => setAdding(!adding)}>
                {adding ? "Close add channel" : "Add channel"}
              </button>
            )}
          </div>
          {error ? (
            <p role="alert">{error}</p>
          ) : rows === undefined || (loading && !append) ? (
            <p role="status">Loading channels…</p>
          ) : rows.length === 0 ? (
            <p>No authorized channels match.</p>
          ) : (
            <div className={admin ? "directory-rows" : "directory-rows member-rows"}>
              <ChannelLabels stats={admin} />
              {rows.map((row) => {
                const state = stateOf(row);
                const locked = !!row.locks?.instructions;
                return (
                  <Link
                    key={row.id}
                    className="usage-line"
                    aria-label={
                      "#" +
                      row.name +
                      ", " +
                      (stateLabels[state] ?? state) +
                      (locked ? ", Locked fields" : "")
                    }
                    to={destinationUrl({ kind: "channel", channel: row.id, tab: "general" })}
                  >
                    <ChannelCells
                      channel={row}
                      state={stateLabels[state] ?? state}
                      locked={locked && state !== "locked"}
                      usage={admin ? usage : undefined}
                    />
                  </Link>
                );
              })}
            </div>
          )}
          {nextCursor && !loading ? (
            <button className="button" disabled={append} onClick={more}>
              {append ? "Loading…" : "More channels"}
            </button>
          ) : null}
        </section>
      </div>
    </>
  );
}

type SlackChannel = { id: string; name: string };

/**
 * The directory onboarding flow: verify the Slack channel Hoot was invited to,
 * check the required model, then activate. Sharing sources stays in the full
 * Activation editor, which this panel links to.
 */
function ChannelOnboarding({
  csrf,
  onDone,
  onCancel,
  onGlobal,
}: {
  csrf: string;
  onDone: (channel: string) => void;
  onCancel: () => void;
  onGlobal: (href: string) => void;
}) {
  const [settings, setSettings] = useState<Settings>();
  const [available, setAvailable] = useState<SlackChannel[]>();
  const [id, setId] = useState("");
  const [verified, setVerified] = useState<SlackChannel>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();

  useEffect(() => {
    const controller = new AbortController();
    const request = client(controller.signal, csrf);
    request<Settings>("settings")
      .then((data) => {
        if (!controller.signal.aborted) setSettings(data);
      })
      .catch(() => {});
    request<{ channels: SlackChannel[] }>("channels?slack=1")
      .then((data) => {
        if (!controller.signal.aborted) setAvailable(data.channels);
      })
      .catch(() => {});
    return () => controller.abort();
  }, [csrf]);

  async function verify(target: string) {
    if (!target || busy) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    setVerified(undefined);
    try {
      const row = await client(new AbortController().signal, csrf)<SlackChannel>("channel", {
        channel: target,
      });
      setVerified(row);
      setId(row.id);
    } catch (e) {
      setError(message(e, "Could not verify that channel."));
    } finally {
      setBusy(false);
    }
  }

  async function activate() {
    if (!verified || settings?.revision == null || busy) return;
    setBusy(true);
    setError(undefined);
    try {
      await client(new AbortController().signal, csrf)("settings/activate", {
        channel: verified.id,
        revision: settings.revision,
      });
      setNotice("Hoot is active in #" + verified.name + ".");
      onDone(verified.id);
    } catch (e) {
      setError(message(e, "Could not activate this channel."));
    } finally {
      setBusy(false);
    }
  }

  const model = settings?.openrouter;
  return (
    <section className="panel pad stack" aria-label="Add channel">
      <div className="between">
        <h2>Add a channel</h2>
        <button type="button" className="link" onClick={onCancel}>
          Cancel
        </button>
      </div>
      <p className="muted">
        Invite @Hoot to the channel in Slack first. Hoot verifies your access before anything is
        activated.
      </p>
      {available?.length ? (
        <label className="tight">
          Slack channel
          <select
            value={id}
            onChange={(event) => {
              setId(event.target.value);
              setVerified(undefined);
            }}
          >
            <option value="">Choose a channel…</option>
            {available.map((item) => (
              <option key={item.id} value={item.id}>
                #{item.name} · {item.id}
              </option>
            ))}
          </select>
        </label>
      ) : null}
      <label className="tight">
        Slack channel ID
        <input
          value={id}
          placeholder="C…"
          autoComplete="off"
          spellCheck={false}
          onChange={(event) => {
            setId(event.target.value);
            setVerified(undefined);
          }}
        />
      </label>
      {!verified ? (
        <button
          type="button"
          className="button"
          disabled={busy || !id.trim()}
          onClick={() => void verify(id.trim())}
        >
          {busy ? "Verifying…" : "Verify channel"}
        </button>
      ) : (
        <div className="tight">
          <strong>#{verified.name}</strong>
          <code>{verified.id}</code>
        </div>
      )}
      <div className="tight">
        <strong>Chat model</strong>
        {model ? (
          <small>{model.model} is ready.</small>
        ) : (
          <>
            <small>Connect a model before activating Hoot.</small>
            <button
              type="button"
              className="button"
              onClick={() => onGlobal("/?settings=intelligence")}
            >
              Connect a model
            </button>
          </>
        )}
      </div>
      {settings?.pending_sources?.length ? (
        <p className="locked-reason">
          {settings.pending_sources.length} saved source
          {settings.pending_sources.length === 1 ? " is" : "s are"} waiting for channel approval.
          Review them in{" "}
          <button type="button" className="link" onClick={() => onGlobal("/?activation")}>
            Activation
          </button>
          .
        </p>
      ) : null}
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      <button
        type="button"
        className="button primary"
        disabled={busy || !verified || !model}
        onClick={() => void activate()}
      >
        {busy ? "Activating…" : "Activate Hoot"}
      </button>
    </section>
  );
}

type ResourceState<T> = {
  data?: T;
  error?: string;
  /** HTTP status of a failed request, when the host answered. */
  status?: number;
  loading: boolean;
  cursor: string | null;
  setCursor: (cursor: string | null) => void;
  retry: () => void;
};

function useChannelResource<T>(
  csrf: string,
  path: string | null,
  cursor: string | null,
  onDenied: (error: unknown) => void,
): ResourceState<T> {
  const [data, setData] = useState<T>();
  const [error, setError] = useState<string>();
  const [status, setStatus] = useState<number>();
  const [loading, setLoading] = useState(true);
  const [attempt, setAttempt] = useState(0);
  const deniedRef = useRef(onDenied);
  useEffect(() => {
    deniedRef.current = onDenied;
  }, [onDenied]);
  useEffect(() => {
    if (!path) return;
    const controller = new AbortController();
    const request = client(controller.signal, csrf);
    // oxlint-disable-next-line react/set-state-in-effect -- Starting a scoped resource request resets previous page data.
    setData(undefined);
    // oxlint-disable-next-line react/set-state-in-effect -- Starting a scoped resource request clears the previous error.
    setError(undefined);
    // oxlint-disable-next-line react/set-state-in-effect -- A new request replaces the previous status.
    setStatus(undefined);
    // oxlint-disable-next-line react/set-state-in-effect -- Starting a scoped resource request marks loading in the UI.
    setLoading(true);
    const full = cursor
      ? path + (path.includes("?") ? "&" : "?") + "cursor=" + encodeURIComponent(cursor)
      : path;
    request<T>(full)
      .then((value) => {
        if (controller.signal.aborted) return;
        setData(value);
        setLoading(false);
      })
      .catch((e) => {
        if (controller.signal.aborted) return;
        setData(undefined);
        setError(message(e));
        setStatus(e instanceof ApiError ? e.status : undefined);
        setLoading(false);
        // A 403 ends access. A 404 on a tab after the channel loaded means the
        // capability is absent, not that membership was revoked.
        if (e instanceof ApiError && (e.status === 401 || e.status === 403)) deniedRef.current(e);
      });
    return () => controller.abort();
  }, [csrf, path, cursor, attempt]);
  const [, setCursorState] = useState<string | null>(cursor);
  return {
    data,
    error,
    status,
    loading,
    cursor,
    setCursor: (next) => {
      setCursorState(next);
    },
    retry: () => setAttempt((n) => n + 1),
  };
}

// Cursor-based tabs keep their own cursor state and pass it into a resource
// whose path includes it, so each page request is explicit and abortable.
function usePagedResource<T extends { next_cursor?: string | null }>(
  csrf: string,
  basePath: string,
  onDenied: (error: unknown) => void,
) {
  const [cursor, setCursor] = useState<string | null>(null);
  const [history, setHistory] = useState<(string | null)[]>([]);
  const result = useChannelResource<T>(csrf, basePath, cursor, onDenied);
  return {
    ...result,
    next: () => {
      if (!result.data?.next_cursor) return;
      setHistory((h) => [...h, cursor]);
      setCursor(result.data?.next_cursor ?? null);
    },
    previous: () => {
      if (!history.length) return;
      const prior = history[history.length - 1];
      setHistory((h) => h.slice(0, -1));
      setCursor(prior);
    },
    hasPrevious: history.length > 0,
  };
}

function ChannelPage({
  workspace,
  onRevision,
  refreshSettings,
  csrf,
  channel,
  tab,
  onNavigate,
  onBack,
  onKnown,
  onGlobal,
}: {
  csrf: string;
  channel: string;
  tab: Tab;
  onNavigate: (tab: Tab) => void;
  onBack: () => void;
  onKnown?: (channel: ShellChannel) => void;
  workspace?: Settings;
  onRevision: (revision: number, channel: string, active: boolean) => void;
  refreshSettings: () => void;
  onGlobal: (href: string) => void;
}) {
  const [detail, setDetail] = useState<Summary>();
  const [switching, setSwitching] = useState(false);
  const [channelNotice, setChannelNotice] = useState<string>();
  const [draft, setDraft] = useState(emptyDraft);
  const [error, setError] = useState<string>();
  const [unavailable, setUnavailable] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const sequence = useRef(0);
  const known = useRef(onKnown);
  useEffect(() => {
    known.current = onKnown;
  }, [onKnown]);
  const channelApi = useMemo(() => {
    const controller = new AbortController();
    return { controller, request: client(controller.signal, csrf) };
  }, [csrf]);
  useEffect(() => () => channelApi.controller.abort(), [channelApi]);

  function syncDraft(row: Summary) {
    setDraft({
      mode: row.mode,
      instructions: row.channel_instructions ?? row.instructions ?? "",
      sleepDays: String(row.sleep_after_days ?? (row.sleep_after_seconds ?? 604800) / 86400),
      lockInstructions: !!row.locks?.instructions,
    });
  }

  useEffect(() => {
    const controller = new AbortController();
    const request = client(controller.signal, csrf);
    const id = ++sequence.current;
    // oxlint-disable-next-line react/set-state-in-effect -- Clearing the previous channel error is the external sync.
    setError(undefined);
    request<Summary>("channels/" + encodeURIComponent(channel))
      .then((row) => {
        if (controller.signal.aborted || id !== sequence.current) return;
        if (row.id !== channel) {
          setUnavailable(true);
          return;
        }
        setUnavailable(false);
        setDetail(row);
        syncDraft(row);
        if (row.name) known.current?.({ id: row.id, name: row.name });
      })
      .catch((e) => {
        if (controller.signal.aborted || id !== sequence.current) return;
        setDetail(undefined);
        setDraft(emptyDraft);
        if (denied(e)) setUnavailable(true);
        else setError(message(e));
      });
    return () => controller.abort();
  }, [channel, csrf, attempt]);

  function revoked() {
    sequence.current++;
    setDetail(undefined);
    setDraft(emptyDraft);
    setUnavailable(true);
    setError(undefined);
  }

  const selectedTab =
    tab === "artifacts"
      ? "activity"
      : tab === "scheduled" || tab === "triggers"
        ? "automations"
        : tab;

  // This component is keyed by channel. Mount each pane on its first visit,
  // keeping drafts and pagination local until we leave the channel.
  const [visited, setVisited] = useState<Tab[]>([selectedTab]);
  if (!visited.includes(selectedTab)) setVisited([...visited, selectedTab]);
  const access = useChannelResource<ChannelAccess>(
    csrf,
    detail && (visited.includes("general") || visited.includes("access"))
      ? "channels/" + encodeURIComponent(channel) + "/access"
      : null,
    null,
    revoked,
  );

  // Recheck membership independently of navigation. A background read must
  // never replace a draft or revive a channel after a permission failure.
  useEffect(() => {
    if (!detail) return;
    const admin = channelAdmin(detail);
    const controller = new AbortController();
    const request = client(controller.signal, csrf);
    let pending = false;
    async function verify() {
      if (pending || document.hidden) return;
      pending = true;
      try {
        const row = await request<Summary>("channels/" + encodeURIComponent(channel));
        if (controller.signal.aborted) return;
        if (row.id !== channel || channelAdmin(row) !== admin) revoked();
      } catch (error) {
        if (
          !controller.signal.aborted &&
          (denied(error) || (error instanceof ApiError && error.status === 401))
        )
          revoked();
      } finally {
        pending = false;
      }
    }
    document.addEventListener("visibilitychange", verify);
    const timer = window.setInterval(verify, 60000);
    return () => {
      controller.abort();
      document.removeEventListener("visibilitychange", verify);
      window.clearInterval(timer);
    };
  }, [channel, csrf, detail]);

  if (unavailable)
    return (
      <>
        <div className="channel-page channel-header">
          <Heading>Channel unavailable</Heading>
          <p>No channel data is shown because your access could not be verified.</p>
        </div>
        <div className="content stack">
          <button className="button" onClick={onBack}>
            Back to Channels
          </button>
        </div>
      </>
    );

  if (!detail)
    return (
      <>
        <div className="channel-page channel-header">
          <Heading>Channel</Heading>
          <p>Checking authorized channel access…</p>
        </div>
        <div className="content stack">
          {error ? (
            <>
              <p role="alert">{error}</p>
              <button className="button" onClick={() => setAttempt((n) => n + 1)}>
                Try again
              </button>
              <button className="button" onClick={onBack}>
                Back to Channels
              </button>
            </>
          ) : (
            <p role="status">Loading channel…</p>
          )}
        </div>
      </>
    );

  async function setActive(next: boolean) {
    if (!workspace || switching || !detail || !channelAdmin(detail)) return;
    setSwitching(true);
    setChannelNotice(undefined);
    setError(undefined);
    try {
      const saved = await channelApi.request<{ revision?: number }>(
        next ? "settings/activate" : "settings/pause-channel",
        { channel, revision: workspace.revision },
      );
      if (channelApi.controller.signal.aborted) return;
      onRevision(saved.revision ?? workspace.revision + 1, channel, next);
      setDetail(
        (row) => row && { ...row, active: next, paused: !next, state: next ? "active" : "paused" },
      );
      setChannelNotice(
        next
          ? "Hoot resumed in this channel. Other channels are unchanged."
          : "Hoot paused in this channel. Other channels are unchanged.",
      );
    } catch (e) {
      if (denied(e)) revoked();
      else
        setError(
          message(e, next ? "Could not resume this channel." : "Could not pause this channel."),
        );
    } finally {
      setSwitching(false);
    }
  }
  const paused = stateOf(detail) === "paused";
  const labels = [
    ["general", "General", "settings"],
    ["access", "Tools & access", "plug"],
    ["automations", "Automations", "clock"],
    ["memory", "Memory", "memory"],
    ["activity", "Activity", "activity"],
  ] as const;
  return (
    <>
      <div className="content stack channels channel-page">
        <div className="channel-header between wrap">
          <div className="row">
            <Heading>{detail.name ? "#" + detail.name : "Channel"}</Heading>
            <span className="usage-status" data-state={stateOf(detail)}>
              {stateLabels[stateOf(detail)] ?? stateOf(detail)}
            </span>
          </div>
          <div className="row channel-controls">
            {detail.name && <ChannelPin channel={{ id: detail.id, name: detail.name }} />}
            {workspace && channelAdmin(detail) && (
              <button
                type="button"
                className="button"
                disabled={switching}
                aria-label={paused ? "Resume this channel" : "Pause this channel"}
                onClick={() => void setActive(paused)}
              >
                {paused ? <Play size={14} /> : <PauseIcon size={14} />}
                {paused ? "Resume" : "Pause"} channel
              </button>
            )}
          </div>
        </div>
        {error && <p role="alert">{error}</p>}
        {channelNotice && <p role="status">{channelNotice}</p>}
        {workspace?.active === false && (
          <p className="locked-reason">
            The whole workspace is paused. Resuming this channel does not resume the workspace.
          </p>
        )}
        <nav className="channel-tabs" aria-label="Channel tabs">
          {labels.map(([id, label, icon]) => (
            <Link
              key={id}
              aria-label={label}
              data-short={id === "access" ? "Access" : id === "automations" ? "Schedules" : label}
              to={destinationUrl({ kind: "channel", channel, tab: id })}
              aria-current={selectedTab === id ? "page" : undefined}
            >
              <ShellIcon name={icon} />
              <span>{label}</span>
            </Link>
          ))}
        </nav>
        {visited.includes("general") && (
          <div hidden={selectedTab !== "general"}>
            <General
              connected={access}
              workspaceSettings={workspace}
              request={channelApi.request}
              csrf={csrf}
              detail={detail}
              draft={draft}
              setDraft={setDraft}
              onSaved={(row) => {
                setDetail(row);
                syncDraft(row);
              }}
              onDenied={revoked}
              onOpenAccess={() => onNavigate("access")}
              onOpenSettings={() => onGlobal("/?settings=general")}
            />
          </div>
        )}
        {visited.includes("access") && (
          <div hidden={selectedTab !== "access"}>
            <AccessTab
              access={access}
              settings={workspace}
              refreshSettings={refreshSettings}
              csrf={csrf}
              channel={channel}
              onDenied={revoked}
              onGlobal={onGlobal}
            />
          </div>
        )}
        {visited.includes("memory") && (
          <div hidden={selectedTab !== "memory"}>
            <Memory
              admin={Boolean(
                detail.is_admin || detail.capabilities?.manage_access || detail.can_manage_access,
              )}
              request={channelApi.request}
              lockedChannel={channel}
              onDenied={revoked}
              onAllMemory={workspace ? () => onGlobal("/?memory") : undefined}
            />
          </div>
        )}
        {visited.includes("automations") && (
          <div hidden={selectedTab !== "automations"}>
            <AutomationsTab
              csrf={csrf}
              channel={channel}
              onDenied={revoked}
              initial={
                tab === "triggers" ? "watches" : tab === "scheduled" ? "schedules" : undefined
              }
            />
          </div>
        )}
        {visited.includes("activity") && (
          <div hidden={selectedTab !== "activity"}>
            <ActivityHub
              channelName={detail.name}
              plugins={workspace?.plugins}
              csrf={csrf}
              channel={channel}
              onDenied={revoked}
              initial={tab === "artifacts" ? "artifacts" : undefined}
            />
          </div>
        )}
      </div>
    </>
  );
}

const MODES = [
  {
    value: "mentions",
    label: "Mentions only",
    help: "Hoot replies only when someone @mentions it.",
  },
  {
    value: "smart_sleeping",
    label: "Smart — sleeps after inactivity",
    help: "Hoot selects messages to answer and sleeps after inactivity. A mention wakes it.",
  },
  {
    value: "smart",
    label: "Smart — always awake",
    help: "Hoot checks new messages and replies when it can help.",
  },
  {
    value: "every_conversation",
    label: "Every conversation",
    help: "Hoot starts a thread for every eligible top-level message.",
  },
  {
    value: "threads",
    label: "Threads (legacy)",
    help: "Legacy thread participation: Hoot follows replies in active threads.",
  },
  {
    value: "all",
    label: "All messages (legacy)",
    help: "Legacy broad participation: Hoot answers every eligible message and reply.",
  },
] as const;

function scopePreview(mode: string, seconds: number) {
  switch (mode) {
    case "mentions":
      return "Hoot will only accept explicit @mentions in this channel.";
    case "threads":
      return "Hoot will follow eligible replies in active threads plus explicit mentions.";
    case "all":
      return "Hoot will accept eligible human posts and replies even without a mention, which can increase model calls and cost.";
    case "smart":
      return "Hoot will selectively triage eligible human posts and replies indefinitely, even without a mention.";
    case "smart_sleeping":
      return `Hoot will selectively triage eligible human posts and replies, then sleep after ${Math.round(seconds / 86400)} inactive days. Ambient messages while sleeping make no model calls; an eligible mention wakes it.`;
    case "every_conversation":
      return "Every eligible top-level human post starts one conversation; replies follow ordinary active-thread rules. No extra root is started for replies.";
    default:
      return "Review how the new participation scope affects eligible messages before saving.";
  }
}

function channelAdmin(detail: Summary) {
  const caps = detail.capabilities;
  return Boolean(
    detail.is_admin ||
    caps?.edit_locks ||
    caps?.edit_workspace_guidance ||
    caps?.manage_access ||
    detail.can_manage_access,
  );
}

function General({
  connected,
  workspaceSettings,
  request,
  csrf,
  detail,
  draft,
  setDraft,
  onSaved,
  onDenied,
  onOpenAccess,
  onOpenSettings,
}: {
  csrf: string;
  detail: Summary;
  connected: ResourceState<ChannelAccess>;
  workspaceSettings?: Settings;
  request: ReturnType<typeof client>;
  draft: typeof emptyDraft;
  setDraft: (draft: typeof emptyDraft) => void;
  onSaved: (row: Summary) => void;
  onDenied: () => void;
  onOpenAccess: () => void;
  onOpenSettings: () => void;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  const [conflict, setConflict] = useState(false);
  const [copied, setCopied] = useState(false);
  const [reloading, setReloading] = useState(false);
  const caps = detail.capabilities ?? {};
  const isAdmin = channelAdmin(detail);
  const usage = useWorkspaceUsage(isAdmin ? request : undefined);
  const stats = usage.data?.channels.get(detail.id);
  const performance = usage.windowStats?.channels[detail.id];
  const costs = useCosts(isAdmin ? request : undefined);
  const channelCost = costs.view?.channels.find((row) => row.channel === detail.id);
  const instructions = useRef<HTMLTextAreaElement>(null);
  // Only a Hoot admin can change participation; the server says who that is.
  const canMode = caps.edit_mode !== false && detail.can_edit_mode !== false;
  const canInstructions =
    caps.edit_instructions !== false &&
    detail.can_edit_instructions !== false &&
    (isAdmin || !detail.locks?.instructions);
  const apps = new Map<string, AccessEntry & { canWrite: boolean }>();
  for (const entry of connected.data?.entries ?? []) {
    if (entry.status !== "approved") continue;
    apps.set(entry.plugin, {
      ...entry,
      canWrite:
        entry.canonical_operation === "write" ||
        entry.approval_required === true ||
        apps.get(entry.plugin)?.canWrite === true,
    });
  }
  const savedInstructions = detail.channel_instructions ?? detail.instructions ?? "";
  const instructionCount = [...draft.instructions].length;
  const limit = detail.instruction_char_limit ?? 8192;
  const instructionsTooLong = instructionCount > limit;
  const sleepSeconds = Math.round(Number(draft.sleepDays || "7") * 86400);
  const modeChanged = canMode && draft.mode !== detail.mode;
  const instructionsChanged = draft.instructions !== savedInstructions;
  const sleepChanged =
    canMode &&
    Number.isFinite(sleepSeconds) &&
    sleepSeconds > 0 &&
    sleepSeconds !== (detail.sleep_after_seconds ?? 604800);
  const locksChanged = isAdmin && draft.lockInstructions !== !!detail.locks?.instructions;
  const changed = modeChanged || instructionsChanged || sleepChanged || locksChanged;
  useUnsavedChanges(changed);
  const workspace = detail.workspace_guidance;
  const workspaceText =
    typeof workspace === "string" ? workspace : (workspace?.instructions ?? workspace?.text ?? "");
  // Only the four supported participation choices are offered. A channel that
  // still uses a legacy mode keeps that option visible so it can be changed.
  const primary = ["mentions", "smart_sleeping", "smart", "every_conversation"];
  const modes = MODES.filter(
    (option) => primary.includes(option.value) || option.value === detail.mode,
  );

  async function save(event?: FormEvent) {
    event?.preventDefault();
    if (busy || !changed || instructionsTooLong) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    setConflict(false);
    const body: Record<string, unknown> = { revision: detail.behavior_revision };
    if (modeChanged) body.mode = draft.mode;
    if (instructionsChanged) body.instructions = draft.instructions;
    if (sleepChanged) body.sleep_after_seconds = sleepSeconds;
    if (locksChanged) body.locks = { instructions: draft.lockInstructions };
    try {
      const row = await client(new AbortController().signal, csrf)<Summary>(
        "channels/" + encodeURIComponent(detail.id) + "/behavior",
        body,
      );
      onSaved(row);
      setNotice("Changes saved.");
    } catch (e) {
      if (denied(e)) {
        onDenied();
        return;
      }
      if (e instanceof ApiError && e.status === 409) {
        setConflict(true);
        setError(
          "This channel changed elsewhere. Your draft is still here. Reload the latest revision before saving again.",
        );
      } else setError(message(e, "Could not save channel behavior."));
    } finally {
      setBusy(false);
    }
  }

  async function reload() {
    setReloading(true);
    setError(undefined);
    setConflict(false);
    try {
      const row = await client(
        new AbortController().signal,
        csrf,
      )<Summary>("channels/" + encodeURIComponent(detail.id));
      onSaved(row);
      setNotice("Loaded the latest channel settings.");
    } catch (e) {
      if (denied(e)) onDenied();
      else setError(message(e, "Could not reload channel."));
    } finally {
      setReloading(false);
    }
  }

  async function copy() {
    try {
      await navigator.clipboard?.writeText(detail.id);
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    } catch {
      setCopied(false);
    }
  }

  function discard() {
    setDraft({
      mode: detail.mode,
      instructions: savedInstructions,
      sleepDays: String(detail.sleep_after_days ?? (detail.sleep_after_seconds ?? 604800) / 86400),
      lockInstructions: !!detail.locks?.instructions,
    });
    setError(undefined);
    setConflict(false);
    setNotice(undefined);
  }

  return (
    <section className="channel-general mock-general" aria-label="General">
      <div className="stack mock-general-main">
        <form className="stack" onSubmit={save}>
          <div className="panel reply-options">
            <h2 className="detail-title">When should Hoot reply?</h2>
            <fieldset className="stack" disabled={busy || !canMode}>
              <legend className="mock-visually-hidden">Participation</legend>
              {!canMode && (
                <p className="locked-reason">
                  Only a Hoot admin can change how Hoot participates in this channel.
                </p>
              )}
              {modes.map((option) => (
                <label key={option.value} className="mock-choice radio-row">
                  <input
                    type="radio"
                    name="mode"
                    value={option.value}
                    checked={draft.mode === option.value}
                    disabled={busy || !canMode}
                    onChange={() => setDraft({ ...draft, mode: option.value })}
                  />
                  <span>
                    <strong>{option.label}</strong>
                    <small>{option.help}</small>
                  </span>
                </label>
              ))}
            </fieldset>
            {draft.mode === "smart_sleeping" && (
              <label className="tight">
                Sleep after inactivity (days)
                <input
                  type="number"
                  min="1"
                  step="1"
                  value={draft.sleepDays}
                  disabled={busy || !canMode}
                  onChange={(event) => setDraft({ ...draft, sleepDays: event.target.value })}
                />
              </label>
            )}
            {modeChanged && (
              <p role="status" className="preview-scope">
                Before saving:{" "}
                {scopePreview(draft.mode, Number.isFinite(sleepSeconds) ? sleepSeconds : 604800)}
              </p>
            )}
          </div>
          <div className="panel pad stack guidance-card">
            <div className="tight">
              <div className="between">
                <h2>Channel guidance</h2>
                {canInstructions && (
                  <button
                    type="button"
                    className="button"
                    onClick={() => instructions.current?.focus()}
                  >
                    <Pencil size={14} /> Edit
                  </button>
                )}
              </div>
              <textarea
                ref={instructions}
                aria-label="Channel instructions"
                placeholder={
                  workspaceText ? "Using workspace guidance" : "No channel guidance set."
                }
                rows={1}
                value={draft.instructions}
                disabled={busy || !canInstructions}
                aria-invalid={instructionsTooLong}
                onChange={(event) => setDraft({ ...draft, instructions: event.target.value })}
              />
              <small className={instructionsTooLong ? "error" : "instruction-count"}>
                {instructionCount.toLocaleString()} / {limit.toLocaleString()} characters
              </small>
            </div>
            {workspaceText && (
              <div className="channel-workspace-guidance">
                <h3>Workspace guidance</h3>
                <p>{workspaceText}</p>
              </div>
            )}
            {!canInstructions && (
              <p className="locked-reason">
                Channel instructions are locked by a Hoot admin. Ask an admin to unlock this field.
              </p>
            )}
            {instructionsTooLong && (
              <p role="alert" className="error">
                Instructions must be at most {limit.toLocaleString()} characters.
              </p>
            )}{" "}
            {isAdmin && (
              <label className="row channel-member-lock">
                <input
                  type="checkbox"
                  checked={draft.lockInstructions}
                  disabled={busy}
                  onChange={(event) =>
                    setDraft({ ...draft, lockInstructions: event.target.checked })
                  }
                />
                <span>Lock channel instructions for members</span>
              </label>
            )}
            <small>
              Channel instructions can’t grant access, change recipients, or skip approvals.
            </small>
            {error && (
              <div role="alert" className="error stack">
                <p>{error}</p>
                {conflict && (
                  <button type="button" className="button" disabled={reloading} onClick={reload}>
                    {reloading ? "Reloading…" : "Reload latest revision"}
                  </button>
                )}
              </div>
            )}
            {notice && <p role="status">{notice}</p>}
            <SaveBar
              dirty={changed}
              pending={busy}
              blocked={
                instructionsTooLong
                  ? "Instructions must be at most " + limit.toLocaleString() + " characters."
                  : undefined
              }
              onSave={() => void save()}
              onDiscard={discard}
            />
          </div>
        </form>
      </div>
      <aside className="stack mock-general-side">
        <section className="panel channel-information" aria-label="Channel information">
          <h2 className="detail-title">Channel details</h2>
          <dl>
            {isAdmin && usage.data && (
              <div>
                <dt>{usage.period === 1 ? "Today (UTC)" : "Last " + usage.period + " days"}</dt>
                <dd>
                  {(stats?.questions ?? 0).toLocaleString()}{" "}
                  {stats?.questions === 1 ? "question" : "questions"}
                </dd>
              </div>
            )}
            {stats && usage.report && (
              <div>
                <dt>Last active</dt>
                <dd>{lastActive(usage.report, detail.id, stats.last)}</dd>
              </div>
            )}
            {isAdmin && costs.view && (
              <div>
                <dt>Monthly budget</dt>
                <dd>
                  {budgetLabel(channelCost?.month_budget ?? costs.view.budget.channel_month_micros)}
                </dd>
              </div>
            )}
            {workspaceSettings?.openrouter && (
              <div>
                <dt>Model</dt>
                <dd>{workspaceSettings.openrouter.model}</dd>
              </div>
            )}
            <div>
              <dt>Channel ID</dt>
              <dd>
                <button
                  type="button"
                  className="row"
                  onClick={copy}
                  aria-label={copied ? "Copied channel ID" : "Copy channel ID"}
                >
                  <code>{detail.id}</code>
                  {copied ? "Copied" : <Copy size={14} />}
                </button>
              </dd>
            </div>
            <div>
              <dt>Last engagement</dt>
              <dd>
                {detail.last_engagement_at
                  ? new Date(detail.last_engagement_at).toLocaleString()
                  : "No qualifying engagement yet."}
              </dd>
            </div>
            {detail.mode === "smart_sleeping" && (
              <div>
                <dt>Smart mode</dt>
                <dd>
                  {detail.sleep_state === "sleeping" || detail.sleeping ? "Sleeping" : "Awake"}
                </dd>
              </div>
            )}
          </dl>
        </section>
        <section className="panel channel-app-summary">
          <div className="between detail-title">
            <h2>Connected tools</h2>
            <button
              type="button"
              className="link row"
              aria-label="Manage access for this channel"
              onClick={onOpenAccess}
            >
              Manage <ArrowRight size={15} />
            </button>
          </div>
          {connected.loading ? (
            <p role="status">Loading available apps…</p>
          ) : connected.error || connected.data?.unknown ? (
            <p>Connected apps could not be verified.</p>
          ) : apps.size ? (
            <ul className="plain mock-general-apps">
              {Array.from(apps.values()).map((entry) => (
                <li key={entry.plugin}>
                  <button type="button" className="row" onClick={onOpenAccess}>
                    <span className="mock-app-icon">
                      <PluginMark icon={entry.icon} name={entry.name} size={23} />
                    </span>
                    <strong>{entry.name}</strong>
                    <small>{entry.canWrite ? "Read & write" : "Read only"}</small>
                    <ChevronRight size={16} />
                  </button>
                </li>
              ))}
            </ul>
          ) : (
            <p>No apps are shared with this channel.</p>
          )}
        </section>
        {isAdmin && (
          <button type="button" className="link" onClick={onOpenSettings}>
            View settings <span aria-hidden="true">→</span>
          </button>
        )}
      </aside>
      {isAdmin && (
        <div className="stack channel-extras">
          {(!!performance?.runs ||
            (!!stats?.questions && (usage.period > 1 || !stats.unpriced))) && (
            <section className="panel channel-insights" aria-label="Channel insights">
              <h2 className="detail-title">Channel insights</h2>
              <dl>
                {!!stats?.questions && usage.period > 1 && (
                  <div>
                    <dt>Daily questions</dt>
                    <dd>
                      <ChannelTrend values={usage.data?.trends.get(detail.id)} />
                    </dd>
                  </div>
                )}
                {performance && performance.runs > 0 && (
                  <>
                    {usage.since && usage.coverage < usage.period && (
                      <div>
                        <dt>Run data since</dt>
                        <dd>{usage.since}</dd>
                      </div>
                    )}
                    <div>
                      <dt>Active users</dt>
                      <dd>{performance.users.toLocaleString()}</dd>
                    </div>
                    <div>
                      <dt>Successful replies</dt>
                      <dd>{rate(performance.successes, performance.runs)}</dd>
                    </div>
                    <div>
                      <dt>Average reply time</dt>
                      <dd>
                        {performance.average_ms != null
                          ? durationLabel(performance.average_ms)
                          : "—"}
                      </dd>
                    </div>
                  </>
                )}
                {stats?.questions && !stats.unpriced ? (
                  <div>
                    <dt>Cost per question</dt>
                    <dd>{dollars(stats.micros / stats.questions)}</dd>
                  </div>
                ) : null}
              </dl>
            </section>
          )}
          <ChannelCosts costs={costs} channel={detail.id} />
          <CustomSkills csrf={csrf} scope="channel" channel={detail.id} />
          <ChannelCiAutofix csrf={csrf} channel={detail.id} />
        </div>
      )}
    </section>
  );
}

type ChannelNetworkMode = "inherit" | "allowlist" | "block_all";

type NetworkRuleState = {
  mode?: ChannelNetworkMode;
  restricted?: boolean;
  revision?: number;
  origins?: string[];
};

type NetworkPolicyData = {
  ownership?: string;
  policy_source?: string;
  workspace?: NetworkRuleState;
  channel?: NetworkRuleState;
  effective_origins?: string[];
  available_origins?: string[];
};

type AccessDestination = {
  origin?: string;
  host?: string;
  port?: number;
  scheme?: string;
  plugins?: Array<{ plugin?: string; name?: string; operation?: string }>;
  policy?: {
    allowed?: boolean;
    denied_by?: string[];
    workspace?: { restricted?: boolean; allowed?: boolean; revision?: number };
    channel?: { restricted?: boolean; allowed?: boolean; revision?: number };
  };
};

type AccessEntry = {
  plugin: string;
  icon?: import("./setup").PluginIcon;
  name: string;
  connection?: string;
  connection_alias?: string;
  resource?: unknown;
  operations?: string[];
  canonical_operation?: string;
  capabilities?: string[];
  approval_required?: boolean;
  approval?: string;
  write_approval?: string;
  source?: { kind?: string; label?: string; revision?: number };
  freshness?: string;
  status?: string;
  approved?: boolean;
  unknown?: boolean;
};

type ChannelAccess = {
  entries?: AccessEntry[];
  destinations?: AccessDestination[];
  links?: Array<{ host?: string; port?: number; name?: string; label?: string }>;
  policy?: NetworkPolicyData;
  github_cache?: GitHubCacheState;
  image_generation?: ImageGenerationState;
  sandbox?: SandboxState;
  admin?: boolean;
  unknown?: boolean;
};

function AccessTab({
  access,
  settings,
  refreshSettings,
  csrf,
  channel,
  onDenied,
  onGlobal,
}: {
  access: ResourceState<ChannelAccess>;
  settings?: Settings;
  refreshSettings: () => void;
  csrf: string;
  channel: string;
  onDenied: () => void;
  onGlobal: (href: string) => void;
}) {
  const { data, error, loading, retry } = access;
  const [quickChange, setQuickChange] = useState<GrantChange>();
  const [editingAccess, setEditingAccess] = useState(false);
  const [grantNotice, setGrantNotice] = useState<string>();
  const [networkNotice, setNetworkNotice] = useState<string>();
  const [imagesNotice, setImagesNotice] = useState<string>();
  const [sandboxNotice, setSandboxNotice] = useState<string>();
  const admin = !!data?.admin;
  if (loading) return <p role="status">Loading effective access…</p>;
  if (error)
    return (
      <div className="stack">
        <p role="alert">{error}</p>
        <p>Access is unknown. Hoot never treats an unavailable resolver response as permission.</p>
        <button className="button" onClick={retry}>
          Retry access
        </button>
      </div>
    );
  const entries = data?.entries ?? [];
  const connections =
    admin && !data?.unknown ? settings?.plugins?.filter((p) => p.connection != null) : undefined;
  function grantsChanged(message?: string) {
    setQuickChange(undefined);
    setGrantNotice(message);
    retry();
    refreshSettings();
  }
  return (
    <section className="stack channel-tools" aria-label="Tools and access">
      <AppAccess
        entries={entries}
        channel={channel}
        connections={connections}
        onToggle={editingAccess ? undefined : setQuickChange}
        unknown={data?.unknown}
        onConnections={admin ? () => onGlobal("/?connections") : undefined}
      >
        {quickChange && settings && (
          <GrantEditor
            csrf={csrf}
            channel={channel}
            entries={entries}
            plugins={[quickChange.item]}
            revision={settings.revision}
            review={quickChange}
            onClose={() => setQuickChange(undefined)}
            onChanged={grantsChanged}
            onGlobal={onGlobal}
          />
        )}
        {!!connections?.length && settings && (
          <div className="stack channel-app-manage">
            <button
              type="button"
              className="link row"
              aria-expanded={editingAccess}
              onClick={() => setEditingAccess(!editingAccess)}
            >
              <Pencil size={14} aria-hidden="true" />
              {editingAccess ? "Hide access editor" : "Edit channel access"}
            </button>
            <div hidden={!editingAccess}>
              <GrantEditor
                csrf={csrf}
                channel={channel}
                entries={entries}
                plugins={settings.plugins ?? []}
                revision={settings.revision}
                compact
                onChanged={grantsChanged}
                onGlobal={onGlobal}
              />
            </div>
          </div>
        )}
        {grantNotice && <p role="status">{grantNotice}</p>}
      </AppAccess>
      {data?.policy && (
        <ChannelNetwork
          key={
            channel +
            ":" +
            (data.policy.channel?.revision ?? 0) +
            ":" +
            (data.policy.workspace?.revision ?? 0)
          }
          csrf={csrf}
          channel={channel}
          policy={data.policy}
          destinations={data.destinations ?? []}
          admin={admin}
          onChanged={(notice) => {
            setNetworkNotice(notice);
            retry();
          }}
          onEditing={() => setNetworkNotice(undefined)}
          onGlobal={onGlobal}
        />
      )}
      {networkNotice && <p role="status">{networkNotice}</p>}
      {admin && (
        <NativeMcpChannelAccess
          channel={channel}
          csrf={csrf}
          policy={data?.unknown ? undefined : data?.policy}
          onDenied={onDenied}
          onOpenConnections={() => onGlobal("/?connections")}
        />
      )}
      {data?.github_cache && !data.unknown && (
        <GitHubCache
          key={`github-cache:${channel}:${data.github_cache.revision}`}
          csrf={csrf}
          channel={channel}
          state={data.github_cache}
          admin={admin}
          onChanged={retry}
        />
      )}
      {data?.image_generation && !data.unknown && (
        <ImageGeneration
          key={`image-generation:${channel}:${data.image_generation.revision}`}
          csrf={csrf}
          channel={channel}
          state={data.image_generation}
          admin={admin}
          onChanged={(notice) => {
            setImagesNotice(notice);
            retry();
          }}
          onEditing={() => setImagesNotice(undefined)}
        />
      )}
      {imagesNotice && <p role="status">{imagesNotice}</p>}
      {data?.sandbox && !data.unknown && (
        <Sandbox
          key={`sandbox:${channel}:${data.sandbox.revision}`}
          csrf={csrf}
          channel={channel}
          state={data.sandbox}
          admin={admin}
          onChanged={(notice) => {
            setSandboxNotice(notice);
            retry();
          }}
          onEditing={() => setSandboxNotice(undefined)}
        />
      )}
      {sandboxNotice && <p role="status">{sandboxNotice}</p>}
      {!!data?.links?.length && (
        <section className="panel pad stack channel-app-links">
          <h2>App documentation</h2>
          <ul className="plain stack">
            {data.links.map((link, index) => (
              <li key={link.host + ":" + index}>
                <strong>{link.name || link.label || "App documentation"}</strong>
                {link.host && <span className="muted"> · {link.host}</span>}
              </li>
            ))}
          </ul>
        </section>
      )}
    </section>
  );
}

function AppAccess({
  channel,
  connections,
  onToggle,
  entries,
  children,
  unknown,
  onConnections,
}: {
  channel: string;
  connections?: ChannelPlugin[];
  onToggle?: (change: GrantChange) => void;
  entries: AccessEntry[];
  children?: ReactNode;
  unknown?: boolean;
  onConnections?: () => void;
}) {
  const apps = new Map<string, AccessEntry[]>();
  for (const entry of entries) {
    const group = apps.get(entry.plugin);
    if (group) group.push(entry);
    else apps.set(entry.plugin, [entry]);
  }
  // The resolver lists effective permissions. Include unshared connections
  // for admins without inferring that a configured connection grants access.
  for (const item of connections ?? []) {
    if (!apps.has(item.plugin))
      apps.set(item.plugin, [
        { plugin: item.plugin, name: item.name, icon: item.icon ?? undefined, status: "excluded" },
      ]);
  }
  return (
    <section className="panel pad stack channel-app-access" aria-label="App permissions">
      <div className="between detail-title">
        <h2>Channel tools</h2>
        {onConnections && (
          <button type="button" className="link row" onClick={onConnections}>
            Connections <ArrowRight size={15} />
          </button>
        )}
      </div>
      {unknown && (
        <p className="muted">
          Access could not be verified. Check the channel settings before relying on it.
        </p>
      )}
      {apps.size ? (
        <ul className="plain access-list">
          {Array.from(apps, ([id, [app, ...rest]]) => {
            const grants = [app, ...rest];
            const connection = connections?.find((p) => p.plugin === id);
            const shared =
              !!connection?.channels.includes(channel) ||
              !!connection?.write_channels.includes(channel);
            const approved = grants.filter((grant) => grant.status === "approved");
            const canRead = approved.some(
              ({ canonical_operation, approval_required }) =>
                canonical_operation === "read" || (!canonical_operation && !approval_required),
            );
            const canWrite = approved.some(
              ({ canonical_operation, approval_required }) =>
                canonical_operation === "write" || approval_required,
            );
            const unknown = grants.some((grant) => grant.unknown || grant.status === "unknown");
            const permission = canWrite
              ? canRead
                ? "Read and write"
                : "Write access"
              : canRead
                ? "Read only"
                : approved.length || unknown
                  ? "Access not verified"
                  : "Not enabled";
            return (
              <li className="channel-tools-row" key={id}>
                <span className="channel-access-mark">
                  <PluginMark icon={app.icon} name={app.name} size={22} />
                </span>
                <div className="tight">
                  <strong>{app.name || "Connected app"}</strong>
                  {canWrite ? (
                    <small className="muted">Writes follow the channel’s approval settings.</small>
                  ) : !canRead && (unknown || approved.length > 0) ? (
                    <small className="muted">Hoot couldn’t verify this app’s permissions.</small>
                  ) : null}
                </div>
                {connection &&
                onToggle &&
                !unknown &&
                shared === (canRead || canWrite) &&
                (shared || !approved.length) ? (
                  <>
                    {canWrite && <small>{permission}</small>}
                    <button
                      type="button"
                      role="switch"
                      className="tool-switch"
                      aria-checked={shared}
                      aria-label={(app.name || connection.name) + " access"}
                      onClick={() =>
                        onToggle({ item: connection, access: shared ? "disabled" : "read" })
                      }
                    >
                      <span />
                    </button>
                  </>
                ) : (
                  <span className="badge">{permission}</span>
                )}
              </li>
            );
          })}
        </ul>
      ) : (
        !unknown && <p className="muted">No apps are approved for this channel.</p>
      )}
      {onConnections && (
        <p className="tool-notice">
          New connections stay private until you share them with a channel.
        </p>
      )}
      {children}
    </section>
  );
}

const channelNetworkLabels: Record<ChannelNetworkMode, string> = {
  inherit: "Use workspace defaults",
  allowlist: "Only selected destinations",
  block_all: "Block all requests",
};

const channelNetworkHelp: Record<ChannelNetworkMode, string> = {
  inherit:
    "Workspace rules apply. Without workspace restrictions, an HTTPS-enabled sandbox can reach all public HTTPS sites.",
  allowlist: "Hoot can reach only the destinations you select. Workspace limits still apply.",
  block_all: "Block requests from apps and the sandbox in this channel.",
};

function originLabel(origin: string) {
  return origin.replace(/^https:\/\//, "").replace(/:443$/, "");
}

function ChannelNetwork({
  csrf,
  channel,
  policy,
  destinations,
  admin,
  onChanged,
  onEditing,
  onGlobal,
}: {
  csrf: string;
  channel: string;
  policy: NetworkPolicyData;
  destinations: AccessDestination[];
  admin: boolean;
  onChanged: (notice?: string) => void;
  onEditing: () => void;
  onGlobal: (href: string) => void;
}) {
  const rules = policy.channel;
  const currentMode = rules?.mode ?? (rules?.restricted ? "allowlist" : "inherit");
  const currentOrigins = rules?.origins ?? [];
  const workspaceOrigins = policy.workspace?.origins ?? [];
  const endpoints = destinations.map((destination) => {
    const origin =
      destination.origin ??
      (destination.scheme ?? "https") +
        "://" +
        destination.host +
        (destination.port && destination.port !== 443 ? ":" + destination.port : "");
    const names = [...new Set(destination.plugins?.map(({ name }) => name).filter(Boolean))];
    return {
      origin,
      names,
      allowed: destination.policy?.allowed,
      denied: destination.policy?.denied_by,
    };
  });
  const allowedCount = endpoints.filter(({ allowed }) => allowed === true).length;
  const blockedCount = endpoints.filter(({ allowed }) => allowed === false).length;
  const [mode, setMode] = useState<ChannelNetworkMode>(currentMode);
  const [selected, setSelected] = useState(currentOrigins);
  const candidateOrigins = policy.workspace?.restricted
    ? workspaceOrigins
    : [...new Set([...(policy.available_origins ?? []), ...selected])].sort();
  const [filter, setFilter] = useState("");
  const [preview, setPreview] = useState<{
    effective_origins?: string[];
    added_origins?: string[];
    removed_origins?: string[];
    affected_plugins?: Array<{ name?: string }>;
    workspace?: { revision?: number };
  }>();
  const [busy, setBusy] = useState(false);
  const [stale, setStale] = useState(false);
  const [error, setError] = useState<string>();
  const controller = useRef<AbortController>(null);
  useEffect(() => () => controller.current?.abort(), []);
  const revision = rules?.revision;
  const workspaceRevision = policy.workspace?.revision;
  const choices = candidateOrigins.filter((origin) => {
    const names = endpoints.find((entry) => entry.origin === origin)?.names ?? [];
    return [originLabel(origin), ...names].some((label) =>
      label?.toLowerCase().includes(filter.trim().toLowerCase()),
    );
  });
  const invalid =
    mode === "allowlist" &&
    (selected.length === 0 || selected.some((origin) => !candidateOrigins.includes(origin)));
  const dirty =
    mode !== currentMode ||
    (mode === "allowlist" &&
      (selected.length !== currentOrigins.length ||
        selected.some((origin) => !currentOrigins.includes(origin))));
  const editable = admin && revision != null;
  useUnsavedChanges(editable && dirty);
  const path = "channels/" + encodeURIComponent(channel) + "/network";

  function reset() {
    onEditing();
    setMode(currentMode);
    setSelected(currentOrigins);
    setFilter("");
    setPreview(undefined);
    setError(undefined);
    setStale(false);
  }

  async function submit(saving: boolean) {
    if (busy || invalid || stale || !dirty || revision == null || (saving && !preview)) return;
    setBusy(true);
    setError(undefined);
    const request = new AbortController();
    controller.current = request;
    try {
      const response = await client(request.signal, csrf)<NonNullable<typeof preview>>(
        path + (saving ? "" : "/preview"),
        {
          revision,
          workspace_revision: saving ? preview?.workspace?.revision : workspaceRevision,
          mode,
          origins: mode === "allowlist" ? [...selected].sort() : [],
        },
      );
      if (request.signal.aborted) return;
      if (saving) {
        setPreview(undefined);
        onChanged("Channel network rules saved.");
      } else if (workspaceRevision != null && response.workspace?.revision == null) {
        setStale(true);
        setError("Could not verify the workspace rules. Reload the latest settings and try again.");
      } else setPreview(response);
    } catch (error) {
      if (request.signal.aborted) return;
      setPreview(undefined);
      if (error instanceof ApiError && error.status === 409) {
        setStale(true);
        setError("These rules changed elsewhere. Reload the latest settings before trying again.");
      } else
        setError(
          message(
            error,
            saving ? "Could not save network rules." : "Could not review network rules.",
          ),
        );
    } finally {
      if (!request.signal.aborted) setBusy(false);
      if (controller.current === request) controller.current = null;
    }
  }

  const previewChanges = preview
    ? [...new Set([...(preview.added_origins ?? []), ...(preview.removed_origins ?? [])])]
    : [];
  const previewApps = [
    ...new Set(preview?.affected_plugins?.map(({ name }) => name).filter(Boolean)),
  ];
  return (
    <section
      id="channel-network"
      className="panel pad stack channel-network"
      aria-label="Network policy"
    >
      <div className="channel-network-heading">
        <div className="tight">
          <h2>Network rules</h2>
          <p className="muted">
            These rules limit requests from approved apps and the sandbox. Sandbox HTTPS access
            requires separate approval.
          </p>
        </div>
      </div>
      <div className="channel-network-summary">
        <div className="tight">
          <strong>Current rules: {channelNetworkLabels[currentMode]}</strong>
          <small className="muted">{channelNetworkHelp[currentMode]}</small>
        </div>
        <span className="badge">
          {allowedCount} allowed{blockedCount ? ` · ${blockedCount} blocked` : ""}
        </span>
      </div>
      {editable && (
        <div className="stack channel-network-edit">
          <fieldset className="channel-network-modes" disabled={busy}>
            <legend>Channel network mode</legend>
            {(Object.keys(channelNetworkLabels) as ChannelNetworkMode[]).map((value) => (
              <label key={value}>
                <input
                  type="radio"
                  name="channel-network-mode"
                  checked={mode === value}
                  onChange={() => {
                    onEditing();
                    setMode(value);
                    setPreview(undefined);
                    setError(undefined);
                  }}
                />
                <span className="tight">
                  <strong>{channelNetworkLabels[value]}</strong>
                  <small className="muted">{channelNetworkHelp[value]}</small>
                </span>
              </label>
            ))}
          </fieldset>
          {mode === "allowlist" && (
            <section className="stack" aria-label="Choose channel destinations">
              <div className="tight">
                <h3>Workspace-approved destinations</h3>
                <p className="muted">Add the destinations allowed in this channel.</p>
              </div>
              <NetworkDomain
                selected={selected}
                allowed={policy.workspace?.restricted ? workspaceOrigins : undefined}
                disabled={busy || stale}
                onAdd={(origin) => {
                  onEditing();
                  setSelected([...selected, origin]);
                  setFilter("");
                  setPreview(undefined);
                  setError(undefined);
                }}
              />
              {candidateOrigins.length > 0 && (
                <label className="tight">
                  Filter destinations
                  <input
                    type="search"
                    value={filter}
                    disabled={busy}
                    onChange={(event) => setFilter(event.target.value)}
                    placeholder="Search by app or domain"
                  />
                </label>
              )}
              {(choices.length > 0 ||
                selected.some((origin) => !candidateOrigins.includes(origin))) && (
                <ul className="plain">
                  {[
                    ...choices,
                    ...selected.filter((origin) => !candidateOrigins.includes(origin)),
                  ].map((origin) => {
                    const endpoint = endpoints.find((entry) => entry.origin === origin);
                    const added = selected.includes(origin);
                    return (
                      <li className="channel-network-destination" key={origin}>
                        <span className="tight">
                          <strong>{originLabel(origin)}</strong>
                          {!candidateOrigins.includes(origin) ? (
                            <small>No longer allowed by the workspace</small>
                          ) : (
                            !!endpoint?.names.length && (
                              <small className="muted">{endpoint.names.join(", ")}</small>
                            )
                          )}
                        </span>
                        {added && <span className="badge">Selected</span>}
                        <button
                          type="button"
                          className="button"
                          disabled={busy}
                          aria-label={`${added ? "Remove" : "Add"} ${originLabel(origin)}`}
                          onClick={() => {
                            onEditing();
                            setSelected(
                              added
                                ? selected.filter((value) => value !== origin)
                                : [...selected, origin],
                            );
                            setPreview(undefined);
                          }}
                        >
                          {added ? "Remove" : "Add"}
                        </button>
                      </li>
                    );
                  })}
                </ul>
              )}
              {choices.length === 0 && (
                <p className="muted">
                  {candidateOrigins.length
                    ? "No destinations match your search."
                    : "The workspace has no approved destinations to add."}
                </p>
              )}
              {invalid && (
                <small className="muted">
                  {selected.length
                    ? "Remove destinations no longer approved before reviewing."
                    : "Add at least one destination, or choose Block all requests."}
                </small>
              )}
            </section>
          )}
          {error && <p role="alert">{error}</p>}
          {stale && (
            <button type="button" className="button" onClick={() => onChanged()}>
              Reload rules
            </button>
          )}
          <div className="actions">
            <button
              type="button"
              className="button primary"
              disabled={busy || invalid || stale || !dirty}
              onClick={() => void submit(false)}
            >
              Review changes
            </button>
            <button
              type="button"
              className="button"
              disabled={busy || stale || !dirty}
              onClick={reset}
            >
              Discard changes
            </button>
          </div>
          {preview && (
            <div className="stack preview-scope" role="status">
              <strong>Review channel network rules</strong>
              <p>{channelNetworkHelp[mode]}</p>
              {mode === "allowlist" && <p>Allow only {selected.map(originLabel).join(", ")}</p>}
              {preview.effective_origins && endpoints.length > 0 && (
                <p>
                  {
                    endpoints.filter(({ origin }) => preview.effective_origins?.includes(origin))
                      .length
                  }{" "}
                  of {endpoints.length} current app destinations allowed after saving.
                </p>
              )}
              {previewChanges.length > 0 && (
                <p>Destinations changing: {previewChanges.map(originLabel).join(", ")}.</p>
              )}
              {previewApps.length > 0 && <p>Apps affected: {previewApps.join(", ")}.</p>}
              <button
                type="button"
                className="button primary"
                disabled={busy}
                onClick={() => void submit(true)}
              >
                {busy ? "Saving…" : "Save network rules"}
              </button>
            </div>
          )}
        </div>
      )}
      <section className="stack" aria-label="Current app destinations">
        <h3>Current app destinations</h3>
        {endpoints.length > 0 ? (
          <ul className="plain">
            {endpoints.map(({ origin, names, allowed, denied }) => (
              <li className="channel-network-destination" key={origin}>
                <span>
                  <strong>{originLabel(origin)}</strong>
                  {names.length > 0 && <small className="muted"> · {names.join(", ")}</small>}
                </span>
                <span className="badge">
                  {allowed === true
                    ? "Allowed"
                    : allowed === false
                      ? denied?.includes("workspace")
                        ? "Blocked by workspace"
                        : "Blocked in this channel"
                      : "Access not verified"}
                </span>
              </li>
            ))}
          </ul>
        ) : (
          <p className="muted">
            {currentMode === "block_all"
              ? "This channel’s network rules block all app requests."
              : "No app destinations are visible to you in this channel."}
          </p>
        )}
      </section>
      {admin && (
        <button
          type="button"
          className="link channel-workspace-network"
          onClick={() => onGlobal("/?settings=security")}
        >
          Manage workspace rules <span aria-hidden="true">→</span>
        </button>
      )}
    </section>
  );
}

type GrantAccess = "disabled" | "read" | "write";
const grantLabels: Record<GrantAccess, string> = {
  disabled: "Off",
  read: "Read only",
  write: "Read and write",
};

type GrantChange = { item: ChannelPlugin; access: GrantAccess };
export type GrantEditorProps = {
  csrf: string;
  channel: string;
  entries: AccessEntry[];
  plugins: ChannelPlugin[];
  /** Workspace settings revision. The editor is read-only until it loads. */
  revision?: number;
  compact?: boolean;
  review?: GrantChange;
  onClose?: () => void;
  onChanged: (message?: string) => void;
  onGlobal: (href: string) => void;
};

/**
 * One editor for channel grants, keyed by channel and connection. It writes a
 * single plugin at a time through activation so other connections keep their
 * access, shows a preview before confirming and re-fetches effective access.
 */
export function GrantEditor({
  csrf,
  channel,
  entries,
  plugins,
  revision,
  compact = false,
  review,
  onClose,
  onChanged,
  onGlobal,
}: GrantEditorProps) {
  const [changes, setChanges] = useState<Record<string, GrantAccess>>({});
  const [preview, setPreview] = useState<GrantChange | undefined>(review);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  function current(item: ChannelPlugin): GrantAccess {
    return item.write_channels.includes(channel)
      ? "write"
      : item.channels.includes(channel)
        ? "read"
        : "disabled";
  }
  const rows = plugins
    .filter((item) => item.connection != null)
    .map((item) => ({ item, entry: entries.find((entry) => entry.plugin === item.plugin) }));
  if (!rows.length) return null;
  async function confirm() {
    if (!preview || revision == null) return;
    const { item, access } = preview;
    setBusy(true);
    setError(undefined);
    try {
      await client(new AbortController().signal, csrf)("settings/activate", {
        revision,
        channel,
        plugin: {
          id: item.plugin,
          revision: item.revision,
          connection: item.connection,
          access,
        },
      });
      setChanges((value) => {
        const next = { ...value };
        delete next[item.plugin];
        return next;
      });
      setPreview(undefined);
      onChanged("Channel access updated.");
    } catch (e) {
      if (denied(e)) setError("Channel access has ended.");
      else if (e instanceof ApiError && e.status === 409)
        setError("Channel access changed elsewhere. Reload the latest access before trying again.");
      else setError(message(e, "Could not change channel access."));
    } finally {
      setBusy(false);
    }
  }
  const confirmation = (
    <>
      {preview && (
        <div className="preview-scope stack" role="status">
          <strong>
            Preview · {preview.item.name || "Selected app"} · {grantLabels[preview.access]}
          </strong>
          <p>
            This changes only this connection in this channel. Other connections keep their access.
          </p>
          <p>
            Changing access starts fresh thread context and expires pending replies and proposals.
          </p>
          {preview.access === "write" && preview.item.oauth && (
            <p className="locked-reason">
              This connection must be authorized for writes first.{" "}
              <button
                type="button"
                className="link"
                onClick={() => onGlobal("/?app=" + preview.item.plugin)}
              >
                Authorize writes in Apps
              </button>
            </p>
          )}
          {revision == null && (
            <p className="locked-reason">Workspace settings are still loading.</p>
          )}
          <div className="actions">
            <button
              type="button"
              className="button"
              disabled={busy}
              onClick={() => (review ? onClose?.() : setPreview(undefined))}
            >
              Cancel
            </button>
            <button
              type="button"
              className="button primary"
              disabled={
                busy || revision == null || (preview.access === "write" && preview.item.oauth)
              }
              onClick={() => void confirm()}
            >
              {busy ? "Saving…" : "Confirm access change"}
            </button>
          </div>
        </div>
      )}
      {error && <p role="alert">{error}</p>}
    </>
  );
  if (review && onClose)
    return (
      <Dialog
        title="Review channel access"
        onClose={() => {
          if (!busy) onClose();
        }}
      >
        {confirmation}
      </Dialog>
    );
  return (
    <section
      className={compact ? "stack channel-access-card" : "panel pad stack channel-access-card"}
      aria-label="Channel grants"
    >
      {!compact && <h2>Channel access</h2>}
      <p className="muted">
        Change one connection at a time. Write access does not approve individual writes.
      </p>
      {rows.map(({ entry, item }) => {
        const value = changes[item.plugin] ?? current(item);
        const changed =
          changes[item.plugin] !== undefined && changes[item.plugin] !== current(item);
        return (
          <div key={item.plugin} className="grant-row channel-access-row">
            <div className="row wrap">
              <span className="channel-access-mark">
                <PluginMark
                  icon={entry?.icon ?? item.icon}
                  name={entry?.name ?? item.name}
                  size={22}
                />
              </span>
              <strong>{entry?.name ?? item.name}</strong>
            </div>
            {compact ? (
              <fieldset className="channel-grant-options">
                <legend>{(entry?.name ?? item.name) + " channel access"}</legend>
                {(["disabled", "read", ...(item.writes ? ["write"] : [])] as GrantAccess[]).map(
                  (access) => (
                    <label key={access}>
                      <input
                        type="radio"
                        name={`channel-access-${item.plugin}`}
                        checked={value === access}
                        disabled={busy}
                        onChange={() => {
                          setChanges({ ...changes, [item.plugin]: access });
                          setPreview(undefined);
                        }}
                      />
                      {grantLabels[access]}
                    </label>
                  ),
                )}
              </fieldset>
            ) : (
              <div className="channel-access-select">
                <select
                  aria-label={(entry?.name ?? item.name) + " channel access"}
                  value={value}
                  onChange={(event) =>
                    setChanges({ ...changes, [item.plugin]: event.target.value as GrantAccess })
                  }
                >
                  <option value="disabled">Off</option>
                  <option value="read">Read only</option>
                  {item.writes && <option value="write">Read &amp; write</option>}
                </select>
              </div>
            )}
            {changed && (
              <button
                type="button"
                className="button"
                onClick={() => setPreview({ item, access: value })}
              >
                Preview access change
              </button>
            )}
          </div>
        );
      })}
      {!compact && (
        <button
          type="button"
          className="link channel-access-manage"
          onClick={() => onGlobal("/?connections")}
        >
          Manage workspace connections <span aria-hidden="true">→</span>
        </button>
      )}
      {confirmation}
    </section>
  );
}

type ListResponse<T> = { items?: T[]; next_cursor?: string | null };
/**
 * One Automations destination: schedules and event watches keep their own
 * cursors because both bodies stay mounted while the filter changes.
 */
function AutomationsTab({
  csrf,
  channel,
  onDenied,
  initial,
}: {
  csrf: string;
  channel: string;
  onDenied: () => void;
  /** Legacy links choose a view without changing the body. */
  initial?: "schedules" | "watches";
}) {
  const [view, setView] = useState<"schedules" | "watches">(initial ?? "schedules");
  return (
    <section className="panel pad stack channel-stream-card" aria-label="Automations">
      <div className="between wrap stream-heading">
        <h2>{view === "schedules" ? "Schedules" : "Event watches"}</h2>
        <div className="actions" role="group" aria-label="Automation type">
          <button
            type="button"
            className={view === "schedules" ? "button primary" : "button"}
            aria-pressed={view === "schedules"}
            onClick={() => setView("schedules")}
          >
            Schedules
          </button>
          <button
            type="button"
            className={view === "watches" ? "button primary" : "button"}
            aria-pressed={view === "watches"}
            onClick={() => setView("watches")}
          >
            Event watches
          </button>
        </div>
      </div>
      <div hidden={view !== "schedules"}>
        <ScheduledTab csrf={csrf} channel={channel} onDenied={onDenied} />
      </div>
      <div hidden={view !== "watches"}>
        <TriggersTab csrf={csrf} channel={channel} onDenied={onDenied} />
      </div>
    </section>
  );
}

/**
 * One Activity destination: delivered artifacts and retained run history.
 * Both bodies stay mounted so each keeps its cursor.
 */
function ActivityHub({
  channelName,
  plugins,
  csrf,
  channel,
  onDenied,
  initial,
}: {
  channelName: string;
  csrf: string;
  channel: string;
  onDenied: () => void;
  plugins?: ChannelPlugin[];
  initial?: "artifacts" | "runs";
}) {
  const [view, setView] = useState<"artifacts" | "runs">(initial ?? "runs");
  return (
    <section className="panel pad stack channel-stream-card" aria-label="Activity">
      <div className="between wrap stream-heading">
        <h2>{view === "runs" ? "Recent activity" : "Artifacts"}</h2>
        <div className="actions" role="group" aria-label="Activity type">
          <button
            type="button"
            className={view === "runs" ? "button primary" : "button"}
            aria-pressed={view === "runs"}
            onClick={() => setView("runs")}
          >
            Runs
          </button>
          <button
            type="button"
            className={view === "artifacts" ? "button primary" : "button"}
            aria-pressed={view === "artifacts"}
            onClick={() => setView("artifacts")}
          >
            Artifacts
          </button>
        </div>
      </div>
      <div hidden={view !== "runs"}>
        <ActivityTab
          channelName={channelName}
          plugins={plugins}
          csrf={csrf}
          channel={channel}
          onDenied={onDenied}
        />
      </div>
      <div hidden={view !== "artifacts"}>
        <ArtifactsTab csrf={csrf} channel={channel} onDenied={onDenied} />
      </div>
    </section>
  );
}

function AutomationRow({
  watch,
  title,
  time,
  thread,
}: {
  watch?: boolean;
  title: string;
  time?: string;
  thread?: string;
}) {
  const Icon = watch ? Eye : Clock;
  return (
    <li className="automation-row row">
      <Icon size={21} aria-hidden="true" />
      <div className="tight grow">
        <strong>{title}</strong>
        {time && (
          <time dateTime={time}>
            {watch ? "Next check" : "Due"} ·{" "}
            {new Date(time).toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" })}
          </time>
        )}
      </div>
      {thread && (
        <a href={thread} className="thread-link" target="_blank" rel="noopener noreferrer">
          Open thread <ArrowRight size={14} />
        </a>
      )}
    </li>
  );
}

function ScheduledTab({
  csrf,
  channel,
  onDenied,
}: {
  csrf: string;
  channel: string;
  onDenied: () => void;
}) {
  const { data, error, loading, retry, next, previous, hasPrevious } = usePagedResource<
    ListResponse<{ id: string; due_at?: string; status?: string; thread_link?: string }>
  >(csrf, "channels/" + encodeURIComponent(channel) + "/scheduled", onDenied);
  if (loading) return <p role="status">Loading scheduled tasks…</p>;
  if (error)
    return (
      <div className="stack">
        <p role="alert">{error}</p>
        <button className="button" onClick={retry}>
          Retry
        </button>
      </div>
    );
  const items = data?.items ?? [];
  return (
    <section className="stack channel-stream-feed" aria-label="Scheduled tasks">
      {items.length === 0 ? (
        <p>No scheduled tasks are set for this channel.</p>
      ) : (
        <ul className="plain stack">
          {items.map((item) => (
            <AutomationRow
              key={item.id}
              title={
                !item.status || item.status === "scheduled"
                  ? "Scheduled reply"
                  : item.status === "due"
                    ? "Reply due"
                    : item.status
              }
              time={item.due_at}
              thread={item.thread_link}
            />
          ))}
        </ul>
      )}
      {(hasPrevious || data?.next_cursor) && (
        <div className="actions">
          {hasPrevious && (
            <button className="button" onClick={previous}>
              Previous
            </button>
          )}
          {data?.next_cursor && (
            <button className="button" onClick={next}>
              Next page
            </button>
          )}
        </div>
      )}
    </section>
  );
}

function TriggersTab({
  csrf,
  channel,
  onDenied,
}: {
  csrf: string;
  channel: string;
  onDenied: () => void;
}) {
  const { data, error, loading, retry, next, previous, hasPrevious } = usePagedResource<
    ListResponse<{
      id: string;
      kind?: string;
      status?: string;
      started_at?: string;
      next_check?: string;
      thread_link?: string;
    }>
  >(csrf, "channels/" + encodeURIComponent(channel) + "/triggers", onDenied);
  if (loading) return <p role="status">Loading triggers…</p>;
  if (error)
    return (
      <div className="stack">
        <p role="alert">{error}</p>
        <button className="button" onClick={retry}>
          Retry
        </button>
      </div>
    );
  const items = data?.items ?? [];
  return (
    <section className="stack channel-stream-feed" aria-label="Triggers">
      {items.length === 0 ? (
        <p>No active triggers are watching this channel.</p>
      ) : (
        <ul className="plain stack">
          {items.map((item) => (
            <AutomationRow
              key={item.id}
              watch
              title={!item.kind || item.kind === "watch" ? "Event watch" : item.kind}
              time={item.next_check}
              thread={item.thread_link}
            />
          ))}
        </ul>
      )}
      {(hasPrevious || data?.next_cursor) && (
        <div className="actions">
          {hasPrevious && (
            <button className="button" onClick={previous}>
              Previous
            </button>
          )}
          {data?.next_cursor && (
            <button className="button" onClick={next}>
              Next page
            </button>
          )}
        </div>
      )}
    </section>
  );
}

type Artifact = {
  id: string;
  version?: number;
  version_id?: string;
  current?: boolean;
  title?: string;
  alt_text?: string;
  image_url?: string;
  thumbnail_url?: string;
  created_at?: string;
  creator?: string;
  thread_link?: string;
  type?: string;
};

function ArtifactsTab({
  csrf,
  channel,
  onDenied,
}: {
  csrf: string;
  channel: string;
  onDenied: () => void;
}) {
  const resource = usePagedResource<ListResponse<Artifact>>(
    csrf,
    "channels/" + encodeURIComponent(channel) + "/artifacts",
    onDenied,
  );
  if (resource.loading && !resource.data) return <p role="status">Loading artifacts…</p>;
  if (resource.error)
    return (
      <div className="stack">
        <p role="alert">{resource.error}</p>
        {resource.status === 404 && (
          <p>
            History is not available for this channel. It may not be enabled on this Hoot server, or
            your access may have ended.
          </p>
        )}
        <button className="button" onClick={resource.retry}>
          Retry
        </button>
      </div>
    );
  const items = resource.data?.items ?? [];
  return (
    <section className="stack channel-stream-feed" aria-label="Artifacts">
      {items.length === 0 ? (
        <p>No delivered artifacts are retained for this channel.</p>
      ) : (
        <ul className="plain stack artifact-grid">
          {items.map((item) => (
            <li key={item.version_id ?? item.id} className="panel pad stack">
              <img
                src={
                  item.thumbnail_url ??
                  item.image_url ??
                  `/api/channels/${channel}/artifacts/${item.id}/image`
                }
                alt={item.alt_text ?? item.title ?? "Delivered artifact"}
                loading="lazy"
              />
              <strong>{item.title ?? "Artifact"}</strong>
              <small>
                {item.type ?? "image/png"} · v{item.version ?? 1}
                {item.current ? " · current" : ""}
                {item.created_at ? " · " + new Date(item.created_at).toLocaleString() : ""}
                {item.creator ? " · " + item.creator : ""}
              </small>
              {item.thread_link ? <a href={item.thread_link}>Open originating thread</a> : null}
            </li>
          ))}
        </ul>
      )}
      {(resource.hasPrevious || resource.data?.next_cursor) && (
        <div className="actions">
          {resource.hasPrevious && (
            <button className="button" onClick={resource.previous}>
              Previous
            </button>
          )}
          {resource.data?.next_cursor && (
            <button className="button" onClick={resource.next}>
              Next page
            </button>
          )}
        </div>
      )}
    </section>
  );
}

type ActivityRequest = {
  action?: AppAction | null;
  transcript?: boolean;
  id: string;
  reference?: string;
  status?: string;
  category?: string;
  initiation?: string;
  actor?: string;
  started_at?: string;
  duration_ms?: number | null;
  slack_link?: string;
};

type DebugTranscript = {
  question: string;
  answer: string;
  tools: { tool: string; outcome: string; error?: string }[];
  error?: string;
};

function Transcript({
  csrf,
  path,
  onDenied,
}: {
  csrf: string;
  path: string;
  onDenied: () => void;
}) {
  const { data, loading, error } = useChannelResource<DebugTranscript>(csrf, path, null, onDenied);
  if (loading) return <p role="status">Loading transcript…</p>;
  if (!data || error) return <p role="alert">This transcript is unavailable.</p>;
  return (
    <section className="preview-scope stack debug-transcript" aria-label="Debug transcript">
      <div className="tight">
        <strong>Slack question</strong>
        <p>{data.question}</p>
      </div>
      {data.tools.length > 0 && (
        <div className="tight">
          <strong>Tool calls</strong>
          <ol>
            {data.tools.map((call, index) => (
              <li key={index}>
                <code>{call.tool}</code> <span className="badge">{call.outcome}</span>
                {call.error && <code> {call.error}</code>}
              </li>
            ))}
          </ol>
        </div>
      )}
      {data.error && (
        <p>
          Run error · <code>{data.error}</code>
        </p>
      )}
      <div className="tight">
        <strong>Hoot reply</strong>
        <p>{data.answer}</p>
      </div>
    </section>
  );
}

function ActivityTab({
  channelName,
  plugins,
  csrf,
  channel,
  onDenied,
}: {
  channelName: string;
  csrf: string;
  channel: string;
  onDenied: () => void;
  plugins?: ChannelPlugin[];
}) {
  const [opened, setOpened] = useState<string>();
  const resource = usePagedResource<{
    admin?: boolean;
    groups?: Array<{ root: string; thread_link?: string; requests?: ActivityRequest[] }>;
    next_cursor?: string | null;
  }>(csrf, "channels/" + encodeURIComponent(channel) + "/activity", onDenied);
  if (resource.loading && !resource.data) return <p role="status">Loading activity…</p>;
  if (resource.error)
    return (
      <div className="stack">
        <p role="alert">{resource.error}</p>
        {resource.status === 404 && (
          <p>
            History is not available for this channel. It may not be enabled on this Hoot server, or
            your access may have ended.
          </p>
        )}
        <button className="button" onClick={resource.retry}>
          Retry
        </button>
      </div>
    );
  const groups = resource.data?.groups ?? [];
  return (
    <section className="stack channel-stream-feed" aria-label="Activity">
      {resource.data?.admin &&
        groups.some((group) => group.requests?.some((r) => r.transcript)) && (
          <p className="muted">Debug transcripts include Slack messages and tool outcomes.</p>
        )}
      {groups.length === 0 ? (
        <p>No retained activity for this channel.</p>
      ) : (
        <ul className="plain stack">
          {groups.map((group) => (
            <li key={group.root} className="activity-group">
              {group.thread_link && (
                <a
                  className="thread-link"
                  href={group.thread_link}
                  aria-label="Open thread in Slack"
                  title="Open thread in Slack"
                  target="_blank"
                  rel="noopener noreferrer"
                >
                  <ChevronRight size={17} />
                </a>
              )}
              <ul className="plain stack">
                {(group.requests ?? []).map((request) => (
                  <li key={request.id}>
                    <div className="usage-event">
                      <EventSummary channel={channelName} event={request} plugins={plugins} />
                      <small>
                        {request.started_at && (
                          <time
                            dateTime={request.started_at}
                            title={new Date(request.started_at).toLocaleString()}
                          >
                            {elapsed(new Date().toISOString(), request.started_at)}
                          </time>
                        )}
                        <span>
                          {request.actor} {request.reference && <code>{request.reference}</code>}
                        </span>
                      </small>
                    </div>
                    {resource.data?.admin && request.transcript && (
                      <div className="stack">
                        <button
                          className="button"
                          type="button"
                          aria-expanded={opened === request.id}
                          onClick={() => setOpened(opened === request.id ? undefined : request.id)}
                        >
                          {opened === request.id ? "Hide transcript" : "View transcript"}
                        </button>
                        {opened === request.id && (
                          <Transcript
                            csrf={csrf}
                            path={
                              "channels/" +
                              encodeURIComponent(channel) +
                              "/activity/" +
                              encodeURIComponent(request.id) +
                              "/transcript"
                            }
                            onDenied={onDenied}
                          />
                        )}
                      </div>
                    )}
                  </li>
                ))}
              </ul>
            </li>
          ))}
        </ul>
      )}
      {(resource.hasPrevious || resource.data?.next_cursor) && (
        <div className="actions">
          {resource.hasPrevious && (
            <button className="button" onClick={resource.previous}>
              Previous
            </button>
          )}
          {resource.data?.next_cursor && (
            <button className="button" onClick={resource.next}>
              Next page
            </button>
          )}
        </div>
      )}
    </section>
  );
}

// Admin workspace settings card. Initial values arrive in the admin settings
// response; edits use the versioned command endpoint.
export function WorkspaceGuidance({
  csrf,
  initial,
}: {
  csrf: string;
  initial?: { revision?: number; instructions?: string | null };
}) {
  const [revision, setRevision] = useState(initial?.revision ?? 1);
  const edits = useDraft(initial?.instructions ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  async function save(clear = false) {
    if (busy) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      const row = await client(new AbortController().signal, csrf)<{
        revision?: number;
        instructions?: string | null;
      }>(
        "settings/workspace-guidance",
        clear ? { revision, clear: true } : { revision, instructions: edits.draft },
      );
      setRevision(row.revision ?? revision + 1);
      edits.commit(row.instructions ?? "");
      setNotice(clear ? "Workspace guidance cleared." : "Workspace guidance saved.");
    } catch (e) {
      setError(message(e, "Could not save workspace guidance."));
    } finally {
      setBusy(false);
    }
  }
  const editor = useRef<HTMLTextAreaElement>(null);
  const count = [...edits.draft].length;
  return (
    <section className="panel pad stack" aria-label="Workspace guidance">
      <div className="between">
        <h2>Workspace guidance</h2>
        <button type="button" className="button" onClick={() => editor.current?.focus()}>
          <Pencil size={14} /> Edit
        </button>
      </div>
      <textarea
        ref={editor}
        placeholder="No guidance set."
        rows={1}
        value={edits.draft}
        aria-label="Workspace guidance"
        onChange={(event) => edits.setDraft(event.target.value)}
      />
      <small className="instruction-count">{count.toLocaleString()} / 8,192 characters</small>
      <small>Guidance cannot change tools, recipients, approvals or permissions.</small>
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      <SaveBar
        dirty={edits.dirty}
        pending={busy}
        blocked={count > 8192 ? "Workspace guidance must be at most 8,192 characters." : undefined}
        onSave={() => void save(false)}
        onDiscard={edits.reset}
        saveLabel="Save workspace guidance"
      />
      <button className="button" disabled={busy || !edits.saved} onClick={() => void save(true)}>
        Clear workspace guidance
      </button>
    </section>
  );
}
