import { useEffect, useRef, useState } from "react";
import { AppCards, AppSetup, useApps } from "./AppSetup";
import { SearchField, StatusPill } from "./controls";
import { Guide, Heading, Notice, PluginMark, useDashboard } from "./shared";
import {
  CATEGORY_LABELS,
  action,
  connectionOf,
  unsupported,
  type AppState,
  type PluginEntry,
} from "./setup";
import type { Page } from "./types";

type Installed = {
  update?: { failed: boolean; version?: string };
  plugin: string;
  version: string;
  state: string;
  source: string;
  connection: number | null;
  channels: string[];
  write_channels: string[];
  writes: boolean;
  oauth: boolean;
};
type Installs = {
  installed: Installed[];
  pending: { id: string; plugin: string; source: string }[];
};

export type Health = { label: string; tone: "neutral" | "good" | "warn" | "accent" };

export type ConnectionRow = {
  /** Stable across refresh: the saved connection number, or the plugin id. */
  key: string;
  plugin: string;
  name: string;
  summary: string;
  icon?: PluginEntry["icon"];
  auth: string;
  health: Health;
  channels: number;
  writes: boolean;
  connection: number | null;
  hasSetup: boolean;
  available: boolean;
  connected: boolean;
  connectLabel?: string;
  /** Core destinations that are not plugin setup pages. */
  page?: Page;
  category?: string;
  version?: string;
  pendingAccess: boolean;
};

export function healthOf(state?: AppState, installed?: Installed): Health {
  if (installed?.state === "disabled" || installed?.state === "removed")
    return { label: "Disabled", tone: "neutral" };
  if (state?.problem || state?.needs_review || installed?.update?.failed)
    return { label: "Reconnect", tone: "warn" };
  if (installed || state?.connected) return { label: "Connected", tone: "good" };
  if (state && !state.active) return { label: "Unavailable", tone: "neutral" };
  return { label: "Available", tone: "accent" };
}

function authOf(entry?: PluginEntry, state?: AppState, installed?: Installed) {
  if (installed?.oauth) return "OAuth";
  const saved = state && connectionOf(state)?.auth;
  const choice = entry?.auth?.find((item) => item.id === saved) ?? entry?.auth?.[0];
  return choice ? choice.label : "No sign-in";
}

function manifestRow(state: AppState): ConnectionRow {
  const entry = state.setup;
  const problem = state.active ? unsupported(entry) : "not available on this Hoot server yet";
  return {
    key: "plugin:" + entry.id,
    plugin: entry.id,
    name: entry.display_name,
    summary: !state.active
      ? entry.summary + " This Hoot server cannot connect it yet."
      : problem
        ? "This app needs a newer Hoot dashboard (" + problem + ")."
        : entry.summary,
    icon: entry.icon,
    auth: authOf(entry, state),
    health: problem ? { label: "Unavailable", tone: "neutral" } : healthOf(state),
    channels: state.channels?.length ?? 0,
    writes: false,
    connection: null,
    hasSetup: true,
    available: !problem,
    connected: !!connectionOf(state),
    connectLabel: action(entry, "connect")?.label ?? "Set up",
    category: entry.category,
    pendingAccess: !!state.channels?.some((channel) => !channel.approved),
  };
}

function installedRow(item: Installed, state?: AppState): ConnectionRow {
  const entry = state?.setup;
  return {
    key: item.connection != null ? "connection:" + item.connection : "plugin:" + item.plugin,
    plugin: item.plugin,
    name: entry?.display_name ?? item.plugin.replaceAll("_", " "),
    summary: entry?.summary ?? "Installed from " + item.source + ".",
    icon: entry?.icon,
    auth: authOf(entry, state, item),
    health: healthOf(state, item),
    channels: item.channels.length,
    writes: item.writes,
    connection: item.connection,
    hasSetup: !!entry,
    available: true,
    connected: true,
    category: entry?.category,
    version: item.version,
    pendingAccess: false,
  };
}

/**
 * Normalizes the bundled setup manifest and the installed plugin inventory into
 * one row per connection. A saved numeric connection identifies a record; a
 * plugin without one is keyed by its plugin id. The same plugin from both
 * sources merges, never duplicates.
 */
export function connectionRows(
  apps?: { plugins: AppState[] },
  installs?: Installs,
): ConnectionRow[] {
  const rows: ConnectionRow[] = [];
  const byPlugin = new Map<string, ConnectionRow>();
  for (const state of apps?.plugins ?? []) {
    const row = manifestRow(state);
    rows.push(row);
    byPlugin.set(row.plugin, row);
  }
  for (const item of installs?.installed ?? []) {
    const existing = byPlugin.get(item.plugin);
    const key = item.connection != null ? "connection:" + item.connection : "plugin:" + item.plugin;
    if (existing && existing.connection == null) {
      existing.key = key;
      existing.connection = item.connection;
      existing.channels = Math.max(existing.channels, item.channels.length);
      existing.version = item.version;
      existing.writes = item.writes;
      existing.connected = true;
      const state = apps?.plugins.find((candidate) => candidate.setup.id === item.plugin);
      existing.auth = authOf(state?.setup, state, item);
      existing.health = healthOf(state, item);
      continue;
    }
    if (rows.some((row) => row.key === key)) continue;
    rows.push(
      installedRow(
        item,
        apps?.plugins.find((state) => state.setup.id === item.plugin),
      ),
    );
  }
  return rows.sort((left, right) => left.name.localeCompare(right.name));
}

function useInstalls() {
  const { request } = useDashboard();
  const [state, setState] = useState<{ data?: Installs; error?: unknown }>({});
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    request<Installs>("apps/installs", undefined, controller.signal)
      .then((data) => {
        if (!controller.signal.aborted) setState({ data });
      })
      .catch((error) => {
        if (!controller.signal.aborted) setState({ error });
      });
    return () => controller.abort();
  }, [request, attempt]);
  return { ...state, retry: () => setAttempt((value) => value + 1) };
}

const guides = new Set(["slack", "openrouter", "sentry", "linear", "github", "datadog"]);

/**
 * The Connections destination. PAS-4151 replaces the Manage navigation with a
 * drawer; until then it opens the existing generated setup page.
 */
export function Connections() {
  const apps = useApps();
  const installs = useInstalls();
  const { navigate, busy, settings, session } = useDashboard();
  const [query, setQuery] = useState("");
  const [drawer, setDrawer] = useState<string | undefined>(
    () => new URLSearchParams(location.search).get("connection") ?? undefined,
  );
  const [adding, setAdding] = useState(false);
  const restore = useRef<HTMLElement | null>(null);
  const core: ConnectionRow[] = [
    {
      key: "core:slack",
      plugin: "slack",
      name: "Slack",
      summary: session.team + " · " + session.team_id,
      auth: "Slack sign-in",
      health: { label: "Connected", tone: "good" },
      channels: settings.channels?.length ?? 0,
      writes: false,
      connection: null,
      hasSetup: false,
      available: true,
      connected: true,
      page: "activation",
      category: "platform",
      pendingAccess: false,
    },
    {
      key: "core:openrouter",
      plugin: "openrouter",
      name: "OpenRouter",
      summary: settings.openrouter?.model ?? "Choose and test a chat model.",
      auth: "API key",
      health: settings.openrouter
        ? { label: "Connected", tone: "good" }
        : { label: "Available", tone: "accent" },
      channels: 0,
      writes: false,
      connection: null,
      hasSetup: false,
      available: true,
      connected: !!settings.openrouter,
      page: "openrouter",
      category: "inference",
      pendingAccess: false,
    },
  ];
  const rows = [...core, ...connectionRows(apps.data, installs.data)];
  const needle = query.trim().toLowerCase();
  const matches = needle
    ? rows.filter((row) =>
        [row.name, row.plugin, row.summary, row.category ?? ""]
          .join(" ")
          .toLowerCase()
          .includes(needle),
      )
    : rows;
  const pendingAccess = rows.some((row) => row.pendingAccess);

  function select(key: string, opener?: HTMLElement | null) {
    restore.current = opener ?? (document.activeElement as HTMLElement | null);
    const params = new URLSearchParams(location.search);
    params.set("connection", key);
    history.pushState(null, "", "/?" + params);
    setDrawer(key);
    setAdding(false);
  }
  function close() {
    const params = new URLSearchParams(location.search);
    params.delete("connection");
    const search = params.toString();
    history.pushState(null, "", search ? "/?" + search : "/?connections");
    setDrawer(undefined);
    restore.current?.focus();
  }
  useEffect(() => {
    function onPop() {
      setDrawer(new URLSearchParams(location.search).get("connection") ?? undefined);
    }
    window.addEventListener("popstate", onPop);
    return () => window.removeEventListener("popstate", onPop);
  }, []);
  useEffect(() => {
    if (!drawer && !adding) return;
    function escape(event: KeyboardEvent) {
      if (event.key !== "Escape") return;
      event.preventDefault();
      if (drawer) close();
      else setAdding(false);
    }
    document.addEventListener("keydown", escape);
    return () => document.removeEventListener("keydown", escape);
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Close the current drawer; URL state is the source.
  }, [drawer, adding]);
  const drawerRow = rows.find((row) => row.key === drawer);
  const savedGrants = drawerRow
    ? settings.plugins?.find((plugin) => plugin.plugin === drawerRow.plugin)
    : undefined;

  return (
    <div className="connections-page">
      <div className="between connections-title">
        <Heading>Connections</Heading>
        <button className="button primary" disabled={busy} onClick={() => setAdding(true)}>
          <span aria-hidden="true">＋</span> Add connection
        </button>
      </div>
      <p>Connect services once, then choose which channels can use them.</p>
      {!!apps.error && (
        <div className="stack">
          <Notice error={apps.error} />
          <button className="button" onClick={apps.retry}>
            Retry loading connections
          </button>
        </div>
      )}
      {!!installs.error && <Notice error={installs.error} />}
      {!!installs.error && (
        <button className="button" onClick={installs.retry}>
          Retry installed plugins
        </button>
      )}
      <div className="panel connections-inventory">
        <SearchField
          label="Search connections"
          value={query}
          onChange={setQuery}
          placeholder="Find a connection"
        />
        {!apps.data && !installs.data && apps.loading ? (
          <p role="status">Loading connections…</p>
        ) : matches.length === 0 ? (
          <div className="panel pad stack">
            <p>No connections match.</p>
            <button className="button" disabled={busy} onClick={() => setAdding(true)}>
              Add connection
            </button>
          </div>
        ) : (
          <div className="connections-list">
            {matches.map((row) => (
              <section key={row.key} className="panel connection-row" aria-label={row.name}>
                <PluginMark name={row.name} icon={row.icon} />
                <div className="connection-name">
                  <h2>{row.name}</h2>
                  <small>{row.auth}</small>
                  {!row.available && <small>{row.summary}</small>}
                  {row.category && (
                    <small className="connection-category">
                      {CATEGORY_LABELS[row.category] ?? CATEGORY_LABELS.other}
                    </small>
                  )}
                </div>
                <small>
                  {row.channels} {row.channels === 1 ? "channel" : "channels"}
                </small>
                <StatusPill tone={row.health.tone}>{row.health.label}</StatusPill>
                <div className="actions">
                  {row.available && (
                    <button
                      className="button"
                      disabled={busy}
                      onClick={(event) =>
                        row.page ? navigate(row.page) : select(row.key, event.currentTarget)
                      }
                    >
                      {row.hasSetup
                        ? row.connected
                          ? "Manage"
                          : (row.connectLabel ?? "Set up")
                        : "Manage install"}
                    </button>
                  )}
                  {guides.has(row.plugin) && (
                    <Guide
                      provider={row.plugin as "slack" | "sentry" | "linear" | "github" | "datadog"}
                    />
                  )}
                </div>
              </section>
            ))}
          </div>
        )}
      </div>
      {pendingAccess && (
        <div className="between divider">
          <p>New channel access needs review before it is shared.</p>
          <button className="button primary" disabled={busy} onClick={() => navigate("activation")}>
            Review channel access
          </button>
        </div>
      )}
      {drawerRow && (
        <div
          className="drawer-backdrop"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) close();
          }}
        >
          <aside
            className="drawer"
            role="dialog"
            aria-modal="true"
            aria-label={"Manage " + drawerRow.name}
          >
            <div className="between">
              <h2>{drawerRow.name}</h2>
              <button type="button" className="link" onClick={close}>
                Close
              </button>
            </div>
            <StatusPill tone={drawerRow.health.tone}>{drawerRow.health.label}</StatusPill>
            <div className="tight">
              <strong>Channel grants</strong>
              {savedGrants?.channels.length ? (
                savedGrants.channels.map((id) => (
                  <small key={id}>
                    <code>{id}</code> ·{" "}
                    {savedGrants.write_channels.includes(id) ? "Read and write" : "Read only"} ·
                    open it in Channels to edit its grants
                  </small>
                ))
              ) : (
                <p>Not shared with any channel.</p>
              )}
            </div>
            <div className="tight">
              <strong>Plugin</strong>
              <p>
                {drawerRow.version ? "Version " + drawerRow.version : "Bundled with Hoot"} ·{" "}
                {drawerRow.health.label}
              </p>
              <button
                type="button"
                className="button"
                onClick={() => {
                  close();
                  navigate("plugins");
                }}
              >
                Upgrade, roll back, disable or uninstall…
              </button>
            </div>
            <div className="drawer-body">
              {drawerRow.hasSetup ? (
                <AppSetup key={drawerRow.key} id={drawerRow.plugin} />
              ) : (
                <p>This connection has no generated setup screen. Manage it in Plugins.</p>
              )}
            </div>
          </aside>
        </div>
      )}
      {adding && (
        <div
          className="drawer-backdrop"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget) setAdding(false);
          }}
        >
          <aside className="drawer" role="dialog" aria-modal="true" aria-label="Add connection">
            <div className="between">
              <h2>Add connection</h2>
              <button type="button" className="link" onClick={() => setAdding(false)}>
                Close
              </button>
            </div>
            <p>Choose a connection to set up, or install a new plugin.</p>
            <div className="stack">
              {rows
                .filter((row) => row.hasSetup)
                .map((row) => (
                  <button
                    key={row.key}
                    type="button"
                    className="button"
                    onClick={(event) => select(row.key, event.currentTarget)}
                  >
                    {row.name} · {row.auth}
                  </button>
                ))}
              <button
                type="button"
                className="button primary"
                onClick={() => {
                  setAdding(false);
                  navigate("plugins");
                }}
              >
                Manage plugins
              </button>
            </div>
          </aside>
        </div>
      )}
    </div>
  );
}

/** Kept for callers that only need the legacy manifest cards. */
export { AppCards };
