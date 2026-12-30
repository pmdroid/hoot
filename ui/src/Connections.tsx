import { useWorkspaceUsage, rate, elapsed, PeriodPicker } from "./WorkspaceUsage";
import { AppDetailsDialog } from "./AppDetailsDialog";
import {
  McpDirectory,
  McpServerPage,
  mcpConnectionHealth,
  useMcpConnections,
} from "./McpConnections";
import { McpOAuthApps, useNativeMcpOAuth } from "./McpOAuthApps";
import { RetiredPlugins, type RetiredPlugin } from "./RetiredPlugins";
import { useBrowserTraversal } from "./navigation";
import { useNavigate } from "react-router";
import { useEffect, useRef, useState } from "react";
import { AppSetup, useApps } from "./AppSetup";
import { GrantEditor, type GrantEditorProps } from "./Channels";
import { ChevronRight, Plus, Search } from "lucide-react";
import { StatusPill } from "./controls";
import {
  GITHUB_CODE,
  GITHUB_ICON,
  defaultGitHubCodeMethod,
  githubCodeMethods,
  isGitHubCodeMethod,
  isGitHubMcpEndpoint,
} from "./githubCode";
import { appName } from "./appPresentation";
import { Guide, Heading, Mark, Notice, PluginMark, useDashboard } from "./shared";
import {
  CATEGORY_LABELS,
  action,
  connectionOf,
  notificationOnly,
  unsupported,
  type AppState,
  type PluginEntry,
} from "./setup";
import type { Page } from "./types";

type Installed = {
  update?: { failed: boolean; version?: string };
  plugin: string;
  name?: string | null;
  icon?: import("./setup").PluginIcon | null;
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
  discovery?: { plugin: string; name: string; icon?: PluginEntry["icon"]; state: string }[];
  retired?: RetiredPlugin[];
};

export type Health = { label: string; tone: "neutral" | "good" | "warn" | "accent" };

export type ConnectionRow = {
  /** Stable across refresh: the saved connection number, or the plugin id. */
  key: string;
  plugin: string;
  name: string;
  summary: string;
  account?: string;
  icon?: PluginEntry["icon"];
  auth: string;
  health: Health;
  channels: number | null;
  hostedConnection?: string;
  writes: boolean;
  connection: number | null;
  hasSetup: boolean;
  notificationsOnly?: boolean;
  available: boolean;
  connected: boolean;
  connectLabel?: string;
  /** Core destinations that are not plugin setup pages. */
  page?: Page;
  category?: string;
  version?: string;
  pendingAccess: boolean;
  capability?: string;
  access?: string;
};

export function healthOf(state?: AppState, installed?: Installed): Health {
  if (installed?.state === "disabled" || installed?.state === "removed")
    return { label: "Disabled", tone: "neutral" };
  if (state?.problem || state?.needs_review) return { label: "Reconnect", tone: "warn" };
  if (installed?.connection != null || (state && connectionOf(state)))
    return { label: "Connected", tone: "good" };
  if (installed) return { label: "Installed", tone: "accent" };
  if (state && !state.active) return { label: "Unavailable", tone: "neutral" };
  return { label: "Available", tone: "accent" };
}

function authOf(entry?: PluginEntry, state?: AppState, installed?: Installed) {
  if (installed?.oauth) return "Account sign-in";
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
        ? "Update Hoot to configure this app."
        : entry.summary,
    account: state.account,
    icon: entry.icon,
    auth: authOf(entry, state),
    health: problem ? { label: "Unavailable", tone: "neutral" } : healthOf(state),
    channels: state.channels?.length ?? 0,
    writes: false,
    connection: null,
    hasSetup: true,
    notificationsOnly: notificationOnly(entry),
    available: !problem,
    connected: !!connectionOf(state),
    connectLabel: action(entry, "connect")?.label ?? "Set up",
    category: entry.category,
    pendingAccess: !!state.channels?.some((channel) => !channel.approved),
  };
}

function installedRow(
  item: Installed,
  state?: AppState,
  branding?: NonNullable<Installs["discovery"]>[number],
): ConnectionRow {
  const entry = state?.setup;
  return {
    key: item.connection != null ? "connection:" + item.connection : "plugin:" + item.plugin,
    plugin: item.plugin,
    name: entry?.display_name || item.name || branding?.name || appName(item.plugin),
    summary: entry?.summary ?? "Manage this connection and its channel access.",
    account: state?.account,
    icon: entry?.icon ?? item.icon ?? branding?.icon,
    auth: authOf(entry, state, item),
    health: healthOf(state, item),
    channels: item.channels.length,
    writes: item.writes,
    connection: item.connection,
    hasSetup: !!entry,
    notificationsOnly: notificationOnly(entry),
    available: true,
    connected: item.connection != null || !!(state && connectionOf(state)),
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
  const states = apps?.plugins ?? [];
  const github = defaultGitHubCodeMethod(githubCodeMethods(states));
  if (github) {
    const row = manifestRow(github.state);
    rows.push({
      ...row,
      key: "plugin:" + GITHUB_CODE,
      plugin: GITHUB_CODE,
      name: "GitHub Code",
      page: "app:github_code",
      summary: states.find(({ setup }) => setup.id === GITHUB_CODE)?.setup.summary ?? row.summary,
      channels: null,
      connectLabel: "Connect",
    });
  }
  for (const state of states) {
    if (isGitHubCodeMethod(state.setup.id)) continue;
    const row = manifestRow(state);
    rows.push(row);
    byPlugin.set(row.plugin, row);
  }
  for (const item of installs?.installed ?? []) {
    if (isGitHubCodeMethod(item.plugin)) continue;
    const existing = byPlugin.get(item.plugin);
    const key = item.connection != null ? "connection:" + item.connection : "plugin:" + item.plugin;
    if (existing && existing.connection == null) {
      existing.key = key;
      existing.connection = item.connection;
      existing.channels = Math.max(existing.channels ?? 0, item.channels.length);
      existing.version = item.version;
      existing.writes = item.writes;
      existing.connected = existing.connected || item.connection != null;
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
        installs?.discovery?.find(
          (entry) => entry.plugin === item.plugin && entry.state !== "removed",
        ),
      ),
    );
  }
  return rows.sort((left, right) => left.name.localeCompare(right.name));
}

function sourceAccess(row: ConnectionRow): ConnectionRow {
  return {
    ...row,
    capability: "Source access",
    access: "Repository scope per channel",
    auth: row.connected ? row.auth : "Not set up",
  };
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

const guides = new Set(["slack", "openrouter", "linear", "sentry", "github", "datadog"]);

/**
 * The Connections destination. PAS-4151 replaces the Manage navigation with a
 * drawer; until then it opens the existing generated setup page.
 */
function ConnectionChannelAccess({ channel, row }: { channel: string; row: ConnectionRow }) {
  const { request, session, settings, reload, navigateHref } = useDashboard();
  const [result, setResult] = useState<{
    entries?: GrantEditorProps["entries"];
    admin?: boolean;
    unknown?: boolean;
  }>();
  const [failed, setFailed] = useState(false);
  useEffect(() => {
    const abort = new AbortController();
    request<NonNullable<typeof result>>(
      "channels/" + encodeURIComponent(channel) + "/access",
      undefined,
      abort.signal,
    )
      .then((data) => {
        if (!abort.signal.aborted) setResult(data);
      })
      .catch(() => {
        if (!abort.signal.aborted) setFailed(true);
      });
    return () => abort.abort();
  }, [request, channel]);
  const plugins = (settings.plugins ?? []).filter(
    (entry) =>
      entry.plugin === row.plugin &&
      (row.connection == null || entry.connection === row.connection),
  );
  const entries =
    result?.entries?.filter((entry) => entry.plugin === row.plugin && !entry.unknown) ?? [];
  const href = "/?" + new URLSearchParams({ channel, tab: "access" });
  if (
    failed ||
    (result && (!result.admin || result.unknown || !entries.length || plugins.length !== 1))
  )
    return (
      <a
        href={href}
        onClick={(event) => {
          if (
            event.defaultPrevented ||
            event.button !== 0 ||
            event.metaKey ||
            event.ctrlKey ||
            event.shiftKey ||
            event.altKey
          )
            return;
          event.preventDefault();
          navigateHref(href);
        }}
      >
        Review effective access in Channels
      </a>
    );
  if (!result) return <p role="status">Checking effective access…</p>;
  return (
    <GrantEditor
      csrf={session.csrf}
      channel={channel}
      entries={entries.slice(0, 1)}
      plugins={plugins}
      revision={settings.revision}
      onChanged={(message) => reload(message)}
      onGlobal={navigateHref}
    />
  );
}

export function Connections() {
  const route = useNavigate();
  const apps = useApps();
  const installs = useInstalls();
  const { navigate, busy, settings, session, request } = useDashboard();
  const usage = useWorkspaceUsage(request);
  const [query, setQuery] = useState("");
  const [drawer, setDrawer] = useState<string | undefined>(
    () => new URLSearchParams(location.search).get("connection") ?? undefined,
  );
  const [adding, setAdding] = useState(false);
  const [addingMcp, setAddingMcp] = useState(false);
  const [mcpStarter, setMcpStarter] = useState<string>();
  const [managingMcpOAuth, setManagingMcpOAuth] = useState(false);
  const [mcpMessage, setMcpMessage] = useState("");
  const canManageMcp = session.role === "owner" || session.role === "admin";
  const mcp = useMcpConnections(canManageMcp);
  const mcpOAuth = useNativeMcpOAuth(canManageMcp && mcp.state === "ready");
  const addDrawer = useRef<HTMLElement>(null);
  const addButton = useRef<HTMLButtonElement>(null);
  const restore = useRef<HTMLElement | null>(null);
  const core: ConnectionRow[] = [
    {
      key: "core:slack",
      plugin: "slack",
      name: "Slack",
      summary: settings.slack_working_scope_missing
        ? "Slack denied the native working indicator. Check the app’s bot scopes and reinstall it to restore the indicator."
        : "Discuss requests and get answers in Slack.",
      account: session.team,
      auth: "Slack sign-in",
      health: settings.slack_working_scope_missing
        ? { label: "Status limited", tone: "warn" }
        : { label: "Connected", tone: "good" },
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
      summary: "Workspace model provider",
      account: settings.openrouter?.model,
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
  const hosted: ConnectionRow[] = mcp.connections.map((row) => ({
    key: "mcp:" + row.id,
    plugin: "",
    name: row.display_name,
    summary: new URL(row.endpoint).hostname,
    capability: isGitHubMcpEndpoint(row.endpoint) ? "MCP operations" : undefined,
    access: row.shareable ? undefined : "One person’s sign-in",
    auth:
      row.auth === "headers"
        ? "Access token"
        : row.auth === "none"
          ? "No sign-in"
          : "OAuth sign-in",
    icon: row.icon,
    health: mcpConnectionHealth(row),
    channels: null,
    hostedConnection: row.id,
    writes: false,
    connection: null,
    hasSetup: false,
    available: true,
    connected: true,
    pendingAccess: false,
  }));
  const rows = [...core, ...connectionRows(apps.data, installs.data), ...hosted];
  const githubRows = rows.filter((row) => isGitHubCodeMethod(row.plugin) || row.capability);
  const github = githubRows.map((row) => (row.capability ? row : sourceAccess(row)));
  const needle = query.trim().toLowerCase();
  const found = (row: ConnectionRow, extra = "") =>
    [row.name, row.plugin, row.summary, row.category, row.capability, row.account, extra]
      .join(" ")
      .toLowerCase()
      .includes(needle);
  const matches: (ConnectionRow | ConnectionRow[])[] = [];
  for (const row of rows) {
    if (github.some((part) => part.key === row.key)) {
      if (!matches.includes(github) && github.some((part) => found(part, "github")))
        matches.push(github);
    } else if (found(row)) matches.push(row);
  }
  const pendingAccess = rows.some((row) => row.pendingAccess);

  function select(key: string, opener?: HTMLElement | null) {
    restore.current = opener ?? (document.activeElement as HTMLElement | null);
    const params = new URLSearchParams(location.search);
    params.set("connection", key);
    void route("/?" + params);
    setDrawer(key);
    setAdding(false);
    setAddingMcp(false);
    setManagingMcpOAuth(false);
  }
  function close() {
    const params = new URLSearchParams(location.search);
    params.delete("connection");
    const search = params.toString();
    void route(search ? "/?" + search : "/?connections");
    setDrawer(undefined);
    const opener = restore.current;
    // A server page replaces the list, so its button is a new element.
    if (opener?.isConnected) opener.focus();
    else if (drawer)
      requestAnimationFrame(() =>
        document.querySelector<HTMLElement>(`[data-connection="${CSS.escape(drawer)}"]`)?.focus(),
      );
  }
  function closeAdd() {
    setAdding(false);
    setAddingMcp(false);
    setMcpStarter(undefined);
    setManagingMcpOAuth(false);
    addButton.current?.focus();
    requestAnimationFrame(() => addButton.current?.focus());
  }
  useEffect(() => {
    if (adding && !addingMcp) addDrawer.current?.querySelector<HTMLElement>("button")?.focus();
  }, [adding, addingMcp]);
  useBrowserTraversal(() => {
    setDrawer(new URLSearchParams(location.search).get("connection") ?? undefined);
  });
  useEffect(() => {
    if (drawer === "plugin:" + GITHUB_CODE) navigate("app:github_code");
  }, [drawer, navigate]);
  useEffect(() => {
    if ((!drawer || drawer.startsWith("mcp:")) && !adding) return;
    function handleKey(event: KeyboardEvent) {
      if (event.key === "Escape" && !busy) {
        event.preventDefault();
        if (drawer) close();
        else closeAdd();
      }
      if (event.key !== "Tab" || !adding || !addDrawer.current) return;
      const items = [
        ...addDrawer.current.querySelectorAll<HTMLElement>(
          "a[href],button:not(:disabled),input:not(:disabled),select:not(:disabled)",
        ),
      ].filter((item) => item.offsetParent !== null);
      const first = items[0];
      const last = items.at(-1);
      if (!first) event.preventDefault();
      else if (!addDrawer.current.contains(document.activeElement)) {
        event.preventDefault();
        (event.shiftKey ? last : first)?.focus();
      } else if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last?.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    }
    document.addEventListener("keydown", handleKey);
    return () => document.removeEventListener("keydown", handleKey);
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Close the current drawer; URL state is the source.
  }, [drawer, adding, busy]);
  const drawerRow = rows.find((row) => row.key === drawer && !row.page);
  const savedGrants = drawerRow
    ? settings.plugins?.find(
        (plugin) =>
          plugin.plugin === drawerRow.plugin &&
          (drawerRow.connection == null || plugin.connection === drawerRow.connection),
      )
    : undefined;

  function line(row: ConnectionRow, nested = false) {
    const Row = nested ? "div" : "section";
    const Title = nested ? "h3" : "h2";
    const activity =
      usage.windowStats?.apps[row.hostedConnection ? "mcp:" + row.hostedConnection : row.plugin];
    return (
      <Row
        key={row.key}
        className="connection-row"
        role={nested ? "group" : undefined}
        aria-label={row.name}
      >
        {nested ? (
          <span />
        ) : row.key.startsWith("core:") ? (
          <Mark name={row.plugin} size={23} />
        ) : (
          <PluginMark name={row.name} icon={row.icon} size={23} />
        )}
        <div className="connection-name">
          <Title>{row.name}</Title>
          <small>{row.capability ? row.capability + " · " + row.summary : row.summary}</small>
          {nested && (
            <small className="connection-category">
              {"Sign-in · " + row.auth + (row.account ? " · " + row.account : "")}
            </small>
          )}
          {!nested && (row.account || row.category) && (
            <small className="connection-category">
              {row.account ?? CATEGORY_LABELS[row.category ?? "other"] ?? CATEGORY_LABELS.other}
            </small>
          )}
          {!activity && usage.since && row.connected && !row.key.startsWith("core:") && (
            <small className="app-activity">No calls recorded in this period</small>
          )}
          {activity && usage.report?.activity && (
            <small className="app-activity">
              {activity.calls.toLocaleString()} {activity.calls === 1 ? "call" : "calls"} ·{" "}
              {rate(activity.errors, activity.calls)} errors · Last used{" "}
              <time dateTime={activity.last} title={new Date(activity.last).toLocaleString()}>
                {elapsed(usage.report.activity.as_of, activity.last)}
              </time>
            </small>
          )}
        </div>
        <small
          className={
            !row.connected && row.channels === 0 && !row.notificationsOnly
              ? "mock-visually-hidden"
              : "connection-access"
          }
        >
          {row.plugin === "openrouter"
            ? "Workspace"
            : row.access
              ? row.access
              : row.notificationsOnly
                ? "Workspace notifications"
                : row.channels === null
                  ? "Access set per channel"
                  : `${row.channels} ${row.channels === 1 ? "channel" : "channels"}`}
        </small>
        {row.health.label === "Connected" || row.health.label === "Available" ? (
          <span className="mock-visually-hidden">{row.health.label}</span>
        ) : (
          <StatusPill tone={row.health.tone}>{row.health.label}</StatusPill>
        )}
        <div className="actions">
          {row.available && (
            <button
              className="connection-open"
              aria-label={
                row.hasSetup && !row.connected ? (row.connectLabel ?? "Set up") : "Manage"
              }
              data-connection={row.key}
              disabled={busy}
              onClick={(event) =>
                row.page ? navigate(row.page) : select(row.key, event.currentTarget)
              }
            >
              {row.connected ? <ChevronRight size={16} /> : <Plus size={16} />}
            </button>
          )}
          {guides.has(row.plugin) && (
            <Guide provider={row.plugin as "slack" | "sentry" | "github" | "datadog"} />
          )}
        </div>
      </Row>
    );
  }

  function group(parts: ConnectionRow[]) {
    return (
      <section key="group:github" className="connection-group" aria-label="GitHub Code and MCP">
        <div className="row">
          <PluginMark name="GitHub" size={23} icon={GITHUB_ICON} />
          <div className="connection-name">
            <h2>GitHub</h2>
            <small>Each capability keeps its own sign-in and channel access.</small>
          </div>
        </div>
        {parts.map((row) => line(row, true))}
      </section>
    );
  }

  const connected = (item: ConnectionRow | ConnectionRow[]) =>
    Array.isArray(item) ? item.some((part) => part.connected) : item.connected;
  if (drawerRow?.hostedConnection)
    return (
      <McpServerPage
        key={drawerRow.key}
        model={mcp}
        connectionId={drawerRow.hostedConnection}
        hasOAuth={!!mcpOAuth.data}
        onBack={close}
        onDisconnect={() => {
          close();
          setMcpMessage("Connection disconnected.");
        }}
      />
    );
  return (
    <div className="connections-page">
      <div className="between report-heading directory-heading">
        <div>
          <Heading>Connections</Heading>
          <p>Manage workspace apps and which channels can use them.</p>
        </div>
        <div className="row connection-tools">
          {usage.since && <PeriodPicker period={usage.period} onChange={usage.changePeriod} />}
          <label className="report-search row">
            <Search size={16} />
            <input
              type="search"
              aria-label="Search connections"
              placeholder="Find a connection"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
            />
          </label>
          <button
            ref={addButton}
            className="button primary"
            disabled={busy}
            onClick={() => setAdding(true)}
          >
            <span aria-hidden="true">＋</span> Add connection
          </button>
        </div>
      </div>
      {usage.since && usage.coverage < usage.period && (
        <small>App calls recorded since {usage.since}.</small>
      )}
      {usage.failed && (
        <div role="status">
          App usage unavailable.{" "}
          <button className="link" onClick={usage.retry}>
            Retry usage
          </button>
        </div>
      )}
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
      {!apps.data && !installs.data && apps.loading && !hosted.length ? (
        <p role="status">Loading connections…</p>
      ) : matches.length === 0 ? (
        <div className="panel pad stack">
          <p>No connections match.</p>
          <button className="button" disabled={busy} onClick={() => setAdding(true)}>
            Add connection
          </button>
        </div>
      ) : (
        [true, false].map((isConnected) => {
          const items = matches.filter((item) => connected(item) === isConnected);
          if (!items.length) return null;
          return (
            <section className="panel connections-list" key={String(isConnected)}>
              <div className="between overview-title">
                <h2>
                  {isConnected ? "Connected" : "Available apps"} · {items.length}
                </h2>
              </div>
              {items.map((item) => (Array.isArray(item) ? group(item) : line(item)))}
            </section>
          );
        })
      )}
      <RetiredPlugins
        items={installs.data?.retired}
        canManage={canManageMcp}
        onAdd={(starter) => {
          setMcpMessage("");
          setMcpStarter(starter);
          setAdding(true);
          setAddingMcp(true);
        }}
        onChanged={installs.retry}
      />
      {mcpMessage && <p role="status">{mcpMessage}</p>}
      {mcp.state === "error" && (
        <div className="between panel pad">
          <span>Some connections could not be loaded.</span>
          <button className="button" onClick={mcp.refresh}>
            Retry loading connections
          </button>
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
            <div className="between connections-drawer-title">
              <div className="row">
                <PluginMark name={drawerRow.name} icon={drawerRow.icon} />
                <h2>{drawerRow.name}</h2>
              </div>
              <button type="button" className="link" aria-label="Close" onClick={close}>
                ×
              </button>
            </div>
            <div className="connections-drawer-section">
              <div className="between">
                <h3>Connection</h3>
                <StatusPill tone={drawerRow.health.tone}>{drawerRow.health.label}</StatusPill>
              </div>
              <p>{drawerRow.summary}</p>
              {drawerRow.account && !drawerRow.hasSetup && <p>Account · {drawerRow.account}</p>}
              <div className="drawer-body">
                {drawerRow.hasSetup ? (
                  <AppSetup key={drawerRow.key} id={drawerRow.plugin} compact />
                ) : (
                  <p>Manage this app’s settings from Installed apps.</p>
                )}
              </div>
            </div>
            {!drawerRow.notificationsOnly && drawerRow.plugin !== GITHUB_CODE && (
              <div className="connections-drawer-section">
                <h3>Channel access</h3>
                <p>Changes apply to everyone in the selected channel.</p>
                {(settings.channels ?? []).map((channel) => (
                  <div className="connections-drawer-row" key={channel.id}>
                    <div className="between">
                      <strong>#{channel.name}</strong>
                      <div className="actions">
                        <span className="muted">
                          {savedGrants?.write_channels.includes(channel.id)
                            ? "Read & write"
                            : savedGrants?.channels.includes(channel.id)
                              ? "Read only"
                              : "Off"}
                        </span>
                        <AppDetailsDialog
                          title={"Edit access for #" + channel.name}
                          triggerLabel="Edit access"
                          closeLabel="Close access editor"
                        >
                          <ConnectionChannelAccess channel={channel.id} row={drawerRow} />
                        </AppDetailsDialog>
                      </div>
                    </div>
                  </div>
                ))}
                {!settings.channels?.length && <p>No channels are available.</p>}
              </div>
            )}
            <div className="connections-drawer-section">
              <button
                type="button"
                className="button"
                onClick={() => {
                  close();
                  navigate("plugins");
                }}
              >
                Manage installation
              </button>
              <AppDetailsDialog title="Technical details">
                <p>App ID · {drawerRow.plugin}</p>
                <p>{drawerRow.version ? "Version " + drawerRow.version : "Bundled with Hoot"}</p>
                <p>Sign-in · {drawerRow.auth}</p>
              </AppDetailsDialog>
            </div>
          </aside>
        </div>
      )}
      {adding && (
        <div
          className="drawer-backdrop"
          onMouseDown={(event) => {
            if (event.target === event.currentTarget && !busy) closeAdd();
          }}
        >
          <aside
            ref={addDrawer}
            className="drawer"
            role="dialog"
            aria-modal="true"
            aria-label={
              managingMcpOAuth ? "MCP OAuth apps" : addingMcp ? "Add MCP server" : "Add connection"
            }
          >
            <div className="between connections-drawer-title">
              <h2>
                {managingMcpOAuth
                  ? "MCP OAuth apps"
                  : addingMcp
                    ? "Add MCP server"
                    : "Add connection"}
              </h2>
              <button
                type="button"
                className="link"
                aria-label="Close"
                onClick={closeAdd}
                disabled={busy}
              >
                ×
              </button>
            </div>
            {managingMcpOAuth ? (
              <McpOAuthApps model={mcpOAuth} onBack={() => setManagingMcpOAuth(false)} />
            ) : addingMcp ? (
              <McpDirectory
                initialStarter={mcpStarter}
                available={mcp.state === "ready"}
                oauth={mcpOAuth}
                onManageOAuth={() => setManagingMcpOAuth(true)}
                onBack={() => setAddingMcp(false)}
                onSave={(row) => {
                  mcp.add(row);
                  setMcpMessage(
                    row.status === "needs_authorization"
                      ? "Connection saved. Sign in to discover its tools."
                      : "Connection saved. No channel access was granted.",
                  );
                  select("mcp:" + row.id, addButton.current);
                }}
              />
            ) : (
              <>
                <p>Choose a service to set up.</p>
                <div className="stack">
                  {canManageMcp && (
                    <button
                      type="button"
                      className="button connections-service"
                      onClick={() => {
                        setMcpMessage("");
                        setAddingMcp(true);
                      }}
                    >
                      <Mark name="apps" />
                      <span>MCP server</span>
                      <span aria-hidden="true">›</span>
                    </button>
                  )}
                  {rows
                    .filter((row) => row.hasSetup)
                    .map((row) => (
                      <button
                        key={row.key}
                        type="button"
                        className="button connections-service"
                        onClick={() =>
                          row.page ? navigate(row.page) : select(row.key, addButton.current)
                        }
                      >
                        <PluginMark name={row.name} icon={row.icon} size={23} />
                        <span>{row.name}</span>
                        <span aria-hidden="true">›</span>
                      </button>
                    ))}
                  <button
                    type="button"
                    className="button primary"
                    onClick={() => {
                      closeAdd();
                      navigate("plugins");
                    }}
                  >
                    Manage plugins
                  </button>
                </div>
              </>
            )}
          </aside>
        </div>
      )}
    </div>
  );
}
