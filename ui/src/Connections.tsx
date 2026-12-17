import { useEffect, useState } from "react";
import { AppCards, useApps } from "./AppSetup";
import { SearchField, StatusPill } from "./controls";
import { Guide, Notice, PluginMark, useDashboard } from "./shared";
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
      existing.health = healthOf(
        apps?.plugins.find((state) => state.setup.id === item.plugin),
        item,
      );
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

  function manage(row: ConnectionRow) {
    navigate(row.page ?? (row.hasSetup ? (("app:" + row.plugin) as Page) : "plugins"));
  }

  return (
    <div className="stack">
      <div className="between actions">
        <h2>Connections</h2>
        <div className="actions">
          <button className="button" disabled={busy} onClick={() => navigate("plugins")}>
            Manage plugins
          </button>
          <button className="button primary" disabled={busy} onClick={() => navigate("plugins")}>
            Add connection
          </button>
        </div>
      </div>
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
      <SearchField
        label="Search connections"
        value={query}
        onChange={setQuery}
        placeholder="Search by name or service"
      />
      {!apps.data && !installs.data && apps.loading ? (
        <p role="status">Loading connections…</p>
      ) : matches.length === 0 ? (
        <div className="panel pad stack">
          <p>No connections match.</p>
          <button className="button" disabled={busy} onClick={() => navigate("plugins")}>
            Add connection
          </button>
        </div>
      ) : (
        <div className="cards">
          {matches.map((row) => (
            <section key={row.key} className="panel pad stack" aria-label={row.name}>
              <div className="between">
                <PluginMark name={row.name} icon={row.icon} />
                <StatusPill tone={row.health.tone}>{row.health.label}</StatusPill>
              </div>
              <h2>{row.name}</h2>
              <p>{row.summary}</p>
              <small>
                {row.auth} · {row.channels} shared {row.channels === 1 ? "channel" : "channels"}
                {row.writes ? " · can write" : ""}
                {row.version ? " · v" + row.version : ""}
              </small>
              {row.category && (
                <small>{CATEGORY_LABELS[row.category] ?? CATEGORY_LABELS.other}</small>
              )}
              <div className="actions">
                {row.available &&
                  (row.hasSetup ? (
                    <button className="button" disabled={busy} onClick={() => manage(row)}>
                      {row.connected ? "Manage" : (row.connectLabel ?? "Set up")}
                    </button>
                  ) : (
                    <button className="button" disabled={busy} onClick={() => manage(row)}>
                      Manage install
                    </button>
                  ))}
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
      {pendingAccess && (
        <div className="between divider">
          <p>New channel access needs review before it is shared.</p>
          <button className="button primary" disabled={busy} onClick={() => navigate("activation")}>
            Review channel access
          </button>
        </div>
      )}
    </div>
  );
}

/** Kept for callers that only need the legacy manifest cards. */
export { AppCards };
