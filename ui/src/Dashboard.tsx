import { WorkspaceAction, ConfirmPause, Pause, workspaceNotifications } from "./WorkspaceControls";
import { useBrowserTraversal } from "./navigation";
import { useNavigate } from "react-router";
import { useEffect, useMemo, useRef, useState } from "react";
import { Memory, description } from "./Memory";
import { Activation } from "./Activation";
import { Admins } from "./Admins";
import { OpenRouter } from "./OpenRouter";
import { InstallApps } from "./InstallApps";
import { UsagePage, RecentActivity } from "./WorkspaceReports";
import { WorkspaceOverview } from "./WorkspaceOverview";
import { Apps, Overview } from "./Overview";
import { AppSetup } from "./AppSetup";
import { SettingsPage, sections } from "./Settings";
import { client } from "./api";
import { ChannelContent, destinationFromSearch } from "./Channels";
import type { ChannelDestination } from "./Channels";
import { workspacePageFromSearch, workspaceUrl } from "./routes";
import {
  Shell,
  forgetChannels,
  rememberChannel,
  rememberedChannels,
  type ShellChannel,
} from "./Shell";
import { DashboardContext, Heading, Mark, Notice } from "./shared";
import type { AppPage, Dashboard as Actions, Page, Session, Settings } from "./types";

const appId = (page: Page) => (page.startsWith("app:") ? page.slice(4) : undefined);

// Every workspace destination keeps a shareable address. Memory maintains its
// own deeper query routes, so the shell leaves it alone.
function address(route: ReturnType<typeof useNavigate>, page: Page) {
  if (
    destinationFromSearch() ||
    page === "usage" ||
    page === "activity" ||
    page === "memory" ||
    (page === "apps" && new URLSearchParams(location.search).has("connection"))
  )
    return;
  const next = workspaceUrl(page);
  if (next && location.pathname + location.search !== next) void route(next, { replace: true });
}

function content(page: Page, key: number) {
  const id = appId(page);
  if (id) return <AppSetup key={id} id={id} />;
  switch (page) {
    case "openrouter":
      return <OpenRouter />;
    case "activity":
      return <RecentActivity />;
    case "usage":
      return <UsagePage />;
    case "home":
      return <Overview />;
    case "plugins":
      return <InstallApps />;
    case "apps":
      return <Apps />;
    case "activation":
      return <Activation />;
    case "admins":
      return <Admins />;
    case "settings":
    case "intelligence":
    case "costs":
    case "administrators":
    case "security":
    case "sandboxes":
    case "advanced":
      return <SettingsPage section={page} panelKey={key} />;
    default:
      return <AppSetup id={page} />;
  }
}

type Props = {
  session: Session;
  channel?: ChannelDestination;
  initialPage: Page;
  initialMessage?: string;
  reload: Actions["reload"];
};
export function Dashboard({ session, channel, initialPage, initialMessage, reload }: Props) {
  const [view, setView] = useState({
    page: initialPage,
    message: initialMessage,
    key: 0,
  });
  const [busy, setBusy] = useState(false);
  const [pausing, setPausing] = useState(false);
  const [confirmPause, setConfirmPause] = useState(false);
  const [error, setError] = useState<unknown>();
  const writing = useRef(false);
  const { page, message } = view;
  const admin = session.role === "owner" || session.role === "admin";
  const [known, setKnown] = useState<ShellChannel[]>([]);
  const [settings, setSettings] = useState<Settings>();
  const [settingsError, setSettingsError] = useState<unknown>();
  const [attempt, setAttempt] = useState(0);
  function refreshSettings() {
    setSettingsError(undefined);
    setAttempt((value) => value + 1);
  }
  // The shell owns the settings snapshot. Refresh it after a mutation,
  // independently of which page or channel tab is currently visible.
  useEffect(() => {
    if (!admin) return;
    const controller = new AbortController();
    const { signal } = controller;
    client(
      signal,
      session.csrf,
    )<Settings>("settings").then(
      (data) => {
        if (!signal.aborted) setSettings(data);
      },
      (error) => {
        if (!signal.aborted) {
          setSettings(undefined);
          setSettingsError(error);
        }
      },
    );
    return () => controller.abort();
  }, [admin, session.csrf, attempt]);
  const inChannel = !!channel;
  const workspaceSettings = [
    "settings",
    "intelligence",
    "costs",
    "administrators",
    "security",
    "sandboxes",
    "advanced",
  ].includes(page);
  const active = settings?.active;
  // oxlint-disable-next-line react-hooks/exhaustive-deps -- Each new view aborts requests from the previous one.
  const controller = useMemo(() => new AbortController(), [view, inChannel]);
  useEffect(() => () => controller.abort(), [controller]);
  const signal = controller.signal;
  const request = useMemo(() => client(signal, session.csrf), [signal, session.csrf]);
  const selected = page === "plugins" || page === "openrouter" || appId(page) ? "apps" : page;
  const headings: Record<Exclude<Page, AppPage>, [string, string]> = {
    home: active
      ? ["Hoot is live", "Your team can ask @Hoot in Slack."]
      : ["Welcome, " + session.name.split(" ")[0], "Set up Hoot for " + session.team + "."],
    usage: ["Usage & costs", "Compare channel usage"],
    activity: ["Recent activity", "Latest channel events"],
    memory: ["Memory", description],
    plugins: ["Plugins", session.team + " · Installation and channel access"],
    apps: ["Connections", session.team + " · Shared workspace connections"],
    activation: [active ? "Team replies" : "Activate Hoot", session.team + " · Slack channels"],
    admins: ["Hoot admins", session.team + " · Dashboard roles"],
    settings: ["Settings", session.team + " · Workspace defaults"],
    intelligence: ["Intelligence", session.team + " · Chat model and request controls"],
    costs: ["Costs", session.team + " · Spending and budgets"],
    administrators: ["Administrators", session.team + " · Dashboard roles"],
    security: ["Security", session.team + " · Approvals and retention"],
    sandboxes: ["Sandboxes", session.team + " · Running VMs"],
    advanced: ["Advanced", session.team + " · Operational controls"],
    openrouter: ["OpenRouter", session.team + " · Chat model"],
  };
  const [heading, subtitle] = appId(page)
    ? ["App setup", session.team + " · Shared workspace connection"]
    : headings[page as Exclude<Page, AppPage>];
  const route = useNavigate();
  useEffect(() => address(route, page), [page, route]);

  const overview = page === "home" && (active || !!settings?.channels?.length);
  const workspacePage = overview || ["apps", "memory", "activity", "usage"].includes(page);
  const current = channel
    ? channel.kind === "channels"
      ? "channels"
      : "channel:" + channel.channel
    : selected === "apps"
      ? "connections"
      : workspaceSettings || page === "admins"
        ? "settings"
        : selected;
  const channels = new Map<string, ShellChannel>();
  for (const row of [...known, ...(settings?.channels ?? []), ...rememberedChannels(session)]) {
    if (!channels.has(row.id)) channels.set(row.id, { id: row.id, name: row.name });
  }

  // Retire the previous page's requests and secrets together. A pause can
  // preempt any write, including an activation waiting on provider checks.
  const navigate = (next: Page, notice?: string, updated = settings, url = workspaceUrl(next)) => {
    if (signal.aborted || writing.current) return;

    if (url && location.pathname + location.search !== url) void route(url);
    else if (next === page && updated === settings && !notice && !inChannel) return;
    controller.abort();
    setError(undefined);
    if (updated !== settings) setSettings(updated);
    setView({ page: next, message: notice, key: view.key + 1 });
  };
  function shellNavigate(href: string) {
    const url = new URL(href, location.origin);
    if (destinationFromSearch(url.search)) {
      if (!writing.current) void route(href);
      return;
    }
    navigate(workspacePageFromSearch(url.search), undefined, settings, href);
  }
  useBrowserTraversal(() => {
    if (destinationFromSearch()) return;
    const next = workspacePageFromSearch(location.search);
    setView((value) =>
      value.page === next
        ? value
        : { ...value, page: next, message: undefined, key: value.key + 1 },
    );
  });
  async function write<T>(task: () => Promise<T>) {
    signal.throwIfAborted();
    if (writing.current) throw new Error("Another update is in progress");
    writing.current = true;
    setBusy(true);
    try {
      const value = await task();
      signal.throwIfAborted();
      return value;
    } finally {
      writing.current = false;
      setBusy(false);
    }
  }
  async function logout() {
    try {
      await write(() => request("logout", null));
      forgetChannels(session);
      reload("You’ve signed out.");
    } catch (e) {
      if (!signal.aborted) setError(e);
    }
  }

  if (pausing)
    return (
      <Pause
        session={session}
        reload={reload}
        onSuccess={(updated) => {
          if (channel) void route("/");
          setSettings(updated);
          setView({
            page: "home",
            message: "Hoot is paused. Pending replies have stopped.",
            key: view.key + 1,
          });
          setError(undefined);
          setPausing(false);
        }}
      />
    );
  function pause() {
    controller.abort();
    setPausing(true);
  }
  return (
    <DashboardContext.Provider
      value={
        settings
          ? {
              session,
              settings,
              navigate,
              navigateHref: shellNavigate,
              reload,
              request,
              signal,
              write,
              busy,
              pause,
            }
          : null
      }
    >
      <Shell
        session={session}
        channels={[...channels.values()]}
        current={current}
        section={current === "settings" ? sections.find(([id]) => id === page)?.[1] : undefined}
        workspace={admin}
        onNavigate={shellNavigate}
        onSignOut={logout}
        notifications={settings && workspaceNotifications(settings)}
        actions={
          settings &&
          (channel || workspacePage || workspaceSettings) && (
            <WorkspaceAction
              active={settings.active}
              onPause={() => setConfirmPause(true)}
              onResume={() => navigate("activation")}
            />
          )
        }
      >
        {channel ? (
          <ChannelContent
            session={session}
            destination={channel}
            workspace={settings}
            onGlobal={shellNavigate}
            onKnown={(row) => {
              rememberChannel(session, row);
              setKnown((rows) => [row, ...rows.filter((item) => item.id !== row.id)]);
            }}
            onRevision={(revision, id, active) =>
              setSettings(
                (previous) =>
                  previous && {
                    ...previous,
                    revision,
                    channels: previous.channels?.map((row) =>
                      row.id === id ? { ...row, active } : row,
                    ),
                  },
              )
            }
            refreshSettings={refreshSettings}
          />
        ) : !settings ? (
          <main>
            {settingsError ? (
              <>
                <Notice error={settingsError} />
                <button className="button" onClick={refreshSettings}>
                  Try again
                </button>
              </>
            ) : (
              <p role="status">Loading workspace settings…</p>
            )}
          </main>
        ) : (
          <main key={workspaceSettings ? "settings" : view.key}>
            {!workspacePage && !workspaceSettings && (
              <div className="dashboard-page-heading">
                <div className="row">
                  {selected !== page && page !== "plugins" && !appId(page) && (
                    <Mark name={page} size={28} />
                  )}
                  <Heading>{heading}</Heading>
                </div>
                <p>{subtitle}</p>
                {active && page !== "memory" && (
                  <button className="button pause" onClick={() => setConfirmPause(true)}>
                    Pause Hoot
                  </button>
                )}
              </div>
            )}
            <div
              className={
                overview || page === "activity" || page === "usage" || page === "memory"
                  ? "workspace-overview stack"
                  : page === "apps"
                    ? "connections-content stack"
                    : workspaceSettings
                      ? "workspace-settings-content stack"
                      : "content stack"
              }
            >
              <Notice message={message} error={error} good />
              {overview ? (
                <WorkspaceOverview />
              ) : page === "memory" ? (
                <Memory
                  onChannel={(id) =>
                    shellNavigate("/?channel=" + encodeURIComponent(id) + "&tab=memory")
                  }
                  request={request}
                  admin={admin}
                />
              ) : (
                content(page, view.key)
              )}
            </div>
          </main>
        )}
        {confirmPause && <ConfirmPause onClose={() => setConfirmPause(false)} onConfirm={pause} />}
      </Shell>
    </DashboardContext.Provider>
  );
}
