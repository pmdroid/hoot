import { Projects, projectDescription } from "./Projects";
import { useEffect, useMemo, useRef, useState } from "react";
import { Memory, description } from "./Memory";
import { Activation } from "./Activation";
import { Admins } from "./Admins";
import { OpenRouter } from "./OpenRouter";
import { InstallApps } from "./InstallApps";
import { Apps, Overview } from "./Overview";
import { AppSetup } from "./AppSetup";
import { client } from "./api";
import { Brand, DashboardContext, Guide, Heading, Mark, Notice, Person } from "./shared";
import type { AppPage, Dashboard as Actions, Page, Session, Settings } from "./types";

const appId = (page: Page) => (page.startsWith("app:") ? page.slice(4) : undefined);

// Generated app screens keep a shareable address. Memory maintains its own address.
function address(page: Page) {
  if (page === "memory") return;
  const id = appId(page);
  const next = page === "projects" ? "/?projects" : id ? "/?app=" + encodeURIComponent(id) : "/";
  if (location.pathname + location.search !== next) history.replaceState(null, "", next);
}

function content(page: Page) {
  const id = appId(page);
  if (id) return <AppSetup key={id} id={id} />;
  switch (page) {
    case "openrouter":
      return <OpenRouter />;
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
};
export function Dashboard({ session, initial, initialPage, initialMessage, reload }: Props) {
  const [view, setView] = useState({
    page: initialPage,
    settings: initial,
    message: initialMessage,
    key: 0,
  });
  const [busy, setBusy] = useState(false);
  const [pausing, setPausing] = useState(false);
  const [error, setError] = useState<unknown>();
  const writing = useRef(false);
  const { settings, page, message } = view;
  const { active } = settings;
  // oxlint-disable-next-line react-hooks/exhaustive-deps -- Each new view aborts requests from the previous one.
  const controller = useMemo(() => new AbortController(), [view]);
  useEffect(() => () => controller.abort(), [controller]);
  const signal = controller.signal;
  const request = useMemo(() => client(signal, session.csrf), [signal, session.csrf]);
  const selected =
    page === "plugins" ||
    page === "github" ||
    page === "openrouter" ||
    page === "sentry" ||
    page === "linear" ||
    page === "datadog" ||
    appId(page)
      ? "apps"
      : page;
  const pages: [Page, string][] = [
    ["home", active ? "Overview" : "Setup"],
    ["apps", "Apps"],
    ["activation", "Activation"],
    ["memory", "Memory"],
    ["projects", "Projects"],
  ];
  if (session.role === "owner") pages.push(["admins", "Admins"]);
  const headings: Record<Exclude<Page, AppPage>, [string, string]> = {
    home: active
      ? ["Hoot is live", "Your team can ask @Hoot in Slack."]
      : ["Welcome, " + session.name.split(" ")[0], "Set up Hoot for " + session.team + "."],
    memory: ["Memory", description],
    projects: ["Projects", projectDescription],
    plugins: ["Plugins", session.team + " · Installation and channel access"],
    apps: ["Apps", session.team + " · Shared workspace connections"],
    activation: [active ? "Team replies" : "Activate Hoot", session.team + " · Slack channels"],
    admins: ["Hoot admins", session.team + " · Dashboard roles"],
    openrouter: ["OpenRouter", session.team + " · Chat model"],
    github: ["GitHub", session.team + " · Repository access"],
    linear: ["Linear", session.team + " · Issue status"],
    datadog: ["Datadog", session.team + " · Service telemetry"],
    sentry: ["Sentry", session.team + " · Issue summaries"],
  };
  const [heading, subtitle] = appId(page)
    ? ["App setup", session.team + " · Shared workspace connection"]
    : headings[page as Exclude<Page, AppPage>];
  useEffect(() => address(page), [page]);

  // Retire the previous page's requests and secrets together. A pause can
  // preempt any write, including an activation waiting on provider checks.
  const navigate: Actions["navigate"] = (next, notice, updated = settings) => {
    if (signal.aborted || writing.current) return;
    if (next === "memory") history.replaceState(null, "", "/?memory");
    controller.abort();
    setError(undefined);
    setView({ page: next, settings: updated, message: notice, key: view.key + 1 });
  };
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
      value={{ session, settings, navigate, reload, request, signal, write, busy, pause }}
    >
      <header>
        <Brand />
        <nav aria-label="Dashboard">
          {pages.map(([id, label]) => (
            <button
              key={id}
              disabled={busy}
              aria-current={id === selected ? "page" : undefined}
              onClick={() => navigate(id)}
            >
              {label}
            </button>
          ))}
          <a href="/?channels">Channels</a>
          <Guide />
        </nav>
        <div className="row account">
          <Person user={session} caption={session.team + " · Hoot " + session.role} />
          <button disabled={busy} className="link" onClick={logout}>
            Sign out
          </button>
        </div>
      </header>
      <main key={view.key}>
        <div className="banner">
          <div className="row">
            {selected !== page && page !== "plugins" && !appId(page) && (
              <Mark name={page} size={42} />
            )}
            <Heading>{heading}</Heading>
          </div>
          <p>{subtitle}</p>
          {active && page !== "projects" && page !== "memory" && (
            <button className="button pause" onClick={pause}>
              Pause Hoot
            </button>
          )}
        </div>
        <div className="content stack">
          <Notice message={message} error={error} good />
          {page === "memory" ? (
            <Memory request={request} />
          ) : page === "projects" ? (
            <Projects request={request} />
          ) : (
            content(page)
          )}
        </div>
      </main>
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
