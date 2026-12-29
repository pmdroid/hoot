import { useBrowserTraversal } from "./navigation";
import { useNavigate } from "react-router";
import { useEffect, useMemo, useRef, useState } from "react";
import { Memory, description } from "./Memory";
import { Activation } from "./Activation";
import { Admins } from "./Admins";
import { OpenRouter } from "./OpenRouter";
import { InstallApps } from "./InstallApps";
import { WorkspaceOverview } from "./WorkspaceOverview";
import { Apps, Overview } from "./Overview";
import { AppSetup } from "./AppSetup";
import { SettingsPage } from "./Settings";
import { Dialog } from "./controls";
import { client } from "./api";
import { destinationFromSearch, rememberDestination } from "./Channels";
import type { ChannelDestination } from "./Channels";
import { workspacePageFromSearch, workspaceUrl } from "./routes";
import { Shell, forgetChannels, rememberedChannels } from "./Shell";
import { DashboardContext, Heading, Mark, Notice } from "./shared";
import type { AppPage, Dashboard as Actions, Page, Session, Settings } from "./types";

const appId = (page: Page) => (page.startsWith("app:") ? page.slice(4) : undefined);

// Every workspace destination keeps a shareable address. Memory maintains its
// own deeper query routes, so the shell leaves it alone.
function address(route: ReturnType<typeof useNavigate>, page: Page) {
  if (
    page === "memory" ||
    (page === "apps" && new URLSearchParams(location.search).has("connection"))
  )
    return;
  const next = workspaceUrl(page);
  if (next && location.pathname + location.search !== next) void route(next, { replace: true });
}

function content(page: Page) {
  const id = appId(page);
  if (id) return <AppSetup key={id} id={id} />;
  switch (page) {
    case "openrouter":
      return <OpenRouter />;
    case "activity":
      return <WorkspaceOverview activityOnly />;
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
      return <SettingsPage section={page} />;
    default:
      return <AppSetup id={page} />;
  }
}

type Props = {
  session: Session;
  initial: Settings;
  initialPage: Page;
  initialMessage?: string;
  reload: Actions["reload"];
  onChannel: (destination: ChannelDestination) => void;
};
export function Dashboard({
  session,
  initial,
  initialPage,
  initialMessage,
  reload,
  onChannel,
}: Props) {
  const [view, setView] = useState({
    page: initialPage,
    settings: initial,
    message: initialMessage,
    key: 0,
  });
  const [busy, setBusy] = useState(false);
  const [pausing, setPausing] = useState(false);
  const [confirmPause, setConfirmPause] = useState(false);
  const [error, setError] = useState<unknown>();
  const writing = useRef(false);
  const { settings, page, message } = view;
  const workspaceSettings = [
    "settings",
    "intelligence",
    "costs",
    "administrators",
    "security",
    "sandboxes",
    "advanced",
  ].includes(page);
  const { active } = settings;
  // oxlint-disable-next-line react-hooks/exhaustive-deps -- Each new view aborts requests from the previous one.
  const controller = useMemo(() => new AbortController(), [view]);
  useEffect(() => () => controller.abort(), [controller]);
  const signal = controller.signal;
  const request = useMemo(() => client(signal, session.csrf), [signal, session.csrf]);
  const selected = page === "plugins" || page === "openrouter" || appId(page) ? "apps" : page;
  const headings: Record<Exclude<Page, AppPage>, [string, string]> = {
    home: active
      ? ["Hoot is live", "Your team can ask @Hoot in Slack."]
      : ["Welcome, " + session.name.split(" ")[0], "Set up Hoot for " + session.team + "."],
    activity: ["Recent activity", "Daily channel usage"],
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

  const overview = page === "home" && (active || !!settings.channels?.length);
  const current =
    selected === "apps"
      ? "connections"
      : (workspaceSettings && page !== "costs") || page === "admins"
        ? "settings"
        : selected;
  const configured = settings.channels ?? [];
  const channelIds = new Set(configured.map((channel) => channel.id));
  const channels = [
    ...configured.map(({ id, name }) => ({ id, name })),
    ...rememberedChannels(session).filter((channel) => !channelIds.has(channel.id)),
  ];

  // Retire the previous page's requests and secrets together. A pause can
  // preempt any write, including an activation waiting on provider checks.
  const navigate = (next: Page, notice?: string, updated = settings, url = workspaceUrl(next)) => {
    if (signal.aborted || writing.current) return;

    if (url && location.pathname + location.search !== url) void route(url);
    else if (next === "memory") void route("/?memory");
    controller.abort();
    setError(undefined);
    setView({ page: next, settings: updated, message: notice, key: view.key + 1 });
  };
  function shellNavigate(href: string) {
    const channel = destinationFromSearch(new URL(href, location.origin).search);
    if (channel) {
      void route(href);
      rememberDestination(channel);
      onChannel(channel);
      return;
    }
    const query = new URL(href, location.origin).searchParams;
    if (query.has("connections") && query.has("connection")) {
      navigate("apps", undefined, settings, "/?" + query);
      return;
    }
    navigate(workspacePageFromSearch(query.toString()));
  }
  useBrowserTraversal(() => {
    const channel = destinationFromSearch();
    if (channel) {
      onChannel(channel);
      return;
    }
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
          setView({
            page: "home",
            settings: updated,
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
      value={{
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
      }}
    >
      <Shell
        session={session}
        channels={channels}
        current={current}
        workspace
        onNavigate={shellNavigate}
        onSignOut={logout}
        actions={
          overview && active ? (
            <button className="button workspace-pause" onClick={() => setConfirmPause(true)}>
              <svg aria-hidden="true" width="14" height="14" viewBox="0 0 14 14">
                <path d="M5 2v10m4-10v10" stroke="currentColor" strokeWidth="2" />
              </svg>
              Pause Hoot
            </button>
          ) : undefined
        }
      >
        <main key={view.key}>
          {!overview && page !== "activity" && page !== "apps" && !workspaceSettings && (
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
              overview || page === "activity"
                ? "workspace-overview stack"
                : page === "apps"
                  ? "content stack connections-content"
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
                request={request}
                admin={session.role === "owner" || session.role === "admin"}
              />
            ) : (
              content(page)
            )}
          </div>
        </main>
        {confirmPause && (
          <Dialog title="Pause Hoot everywhere?" onClose={() => setConfirmPause(false)}>
            <p>
              Pausing stops replies in every channel. Channels that are already paused stay paused,
              and resuming the workspace later does not resume them.
            </p>
            <div className="actions">
              <button type="button" className="button" onClick={() => setConfirmPause(false)}>
                Cancel
              </button>
              <button
                type="button"
                className="button danger"
                onClick={() => {
                  setConfirmPause(false);
                  pause();
                }}
              >
                Pause workspace
              </button>
            </div>
          </Dialog>
        )}
      </Shell>
    </DashboardContext.Provider>
  );
}

function Pause({
  session,
  onSuccess,
  reload,
}: {
  session: Session;
  onSuccess: (s: Settings) => void;
  reload: Actions["reload"];
}) {
  const [attempt, setAttempt] = useState(0);
  const [error, setError] = useState<unknown>();
  const success = useRef(onSuccess);
  useEffect(() => {
    const controller = new AbortController();
    const request = client(controller.signal, session.csrf);
    request<Settings>("settings/pause", {})
      .then(success.current)
      .catch((e) => {
        if (!controller.signal.aborted) setError(e);
      });
    return () => controller.abort();
  }, [attempt, session.csrf]);
  return (
    <main className="loading">
      <Mark name="owl" size={60} />
      <Notice message="Pausing replies…" error={error} />
      {!!error && (
        <div className="actions">
          <button
            className="button primary"
            onClick={() => {
              setError(undefined);
              setAttempt((n) => n + 1);
            }}
          >
            Retry pause
          </button>
          <button className="button" onClick={() => reload()}>
            Reload workspace
          </button>
        </div>
      )}
    </main>
  );
}
