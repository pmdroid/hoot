import { AppCards, useApps } from "./AppSetup";
import { Badge, Guide, Mark, Preview, names, sourceName, useDashboard } from "./shared";
import type { Page, Provider } from "./types";

type ConnectionInfo = {
  id: Provider | "slack";
  label: string;
  page: Page;
  detail: string;
  done: boolean;
};
function useConnections(): ConnectionInfo[] {
  const {
    session,
    settings: { openrouter, sentry },
  } = useDashboard();
  return [
    {
      id: "slack",
      label: "Slack workspace",
      page: "activation",
      detail: session.team + " · " + session.team_id,
      done: true,
    },
    {
      id: "openrouter",
      label: "OpenRouter",
      page: "openrouter",
      detail: openrouter?.model || "Choose and test a chat model.",
      done: !!openrouter,
    },
    {
      id: "sentry",
      label: "Sentry",
      page: "sentry",
      detail: sentry ? sourceName(sentry) : "Discover projects from a Sentry token.",
      done: !!sentry,
    },
  ];
}
export function Overview() {
  const {
    settings: { channels, channel, active, github, linear, datadog, sentry },
    navigate,
    busy,
  } = useDashboard();
  const steps = [
    ...useConnections().slice(0, 2),
    {
      id: "apps",
      label: "Data sources",
      detail:
        [github && "GitHub", sentry && "Sentry", linear && "Linear", datadog && "Datadog"]
          .filter(Boolean)
          .join(" · ") || "Connect GitHub, Sentry, Linear or Datadog.",
      page: "apps" as const,
      done: !!(github || linear || sentry || datadog),
    },
    {
      id: "owl",
      label: active ? "Team replies" : "Review and activate",
      page: "activation" as const,
      detail: channels?.length
        ? channels.filter((c) => c.active).length + " active · " + channels.length + " configured"
        : channel || "Choose an internal public channel.",
      done: active,
    },
  ];
  const next = steps.findIndex((step) => !step.done);
  return (
    <div className="grid">
      <section className="stack">
        <div className="between">
          <h2>{active ? "Workspace settings" : "Setup checklist"}</h2>
          <Badge on={active}>{active ? "Active" : "Paused"}</Badge>
        </div>
        <div className="progress" aria-hidden="true">
          {steps.map((step) => (
            <span key={step.id} className={step.done ? "done" : ""} />
          ))}
        </div>
        <div className="steps">
          {steps.map((step, index) => (
            <button
              key={step.id}
              className="step"
              disabled={busy}
              onClick={() => navigate(step.id === "slack" ? "apps" : step.page)}
            >
              <Mark name={step.id} />
              <span className="grow tight">
                <strong>{step.label}</strong>
                <small>{step.detail}</small>
              </span>
              {index === next ? (
                <Badge on>Set up →</Badge>
              ) : (
                <span className="link">{step.done ? "✓" : "→"}</span>
              )}
            </button>
          ))}
        </div>
      </section>
      <Preview />
    </div>
  );
}
export function Apps() {
  const { settings, navigate, busy } = useDashboard();
  const apps = useApps();
  // An active Apps manifest entry replaces the built-in card of the same id.
  // An inactive one (the host cannot serve it yet) leaves the built-in card.
  const generated = new Set(apps.data?.plugins.filter((p) => p.active).map((p) => p.setup.id));
  const builtIn: ConnectionInfo[] = [
    ...useConnections(),
    {
      id: "github",
      page: "github",
      label: "GitHub",
      done: !!settings.github,
      detail: settings.github || "Optional · Explore repositories, code, pull requests and checks.",
    },
    {
      id: "linear",
      page: "linear",
      label: "Linear",
      done: !!settings.linear,
      detail: settings.linear || "Optional · Discover projects, teams and issues.",
    },
    {
      id: "datadog",
      page: "datadog",
      label: "Datadog",
      done: !!settings.datadog,
      detail: settings.datadog || "Optional · Investigate monitors, logs, metrics and traces.",
    },
  ];
  const providers = builtIn.filter((item) => !generated.has(item.id));
  const legacy = new Set<string>(providers.map((item) => item.id));
  return (
    <div className="stack">
      <div className="cards">
        {providers.map((item) => (
          <section key={item.id} className="panel pad">
            <div className="between">
              <Mark name={item.id} />
              <Badge on={item.done}>{item.done ? "Connected" : "Set up"}</Badge>
            </div>
            <h2>{names[item.id]}</h2>
            <p>{item.detail}</p>
            {settings.active &&
              item.id !== "slack" &&
              (settings.channels?.some(
                (c) => c.active && c.pending_sources.includes(item.id as Provider),
              ) ??
                settings.pending_sources?.includes(item.id)) && (
                <>
                  <small>Connected · Not shared with every channel</small>
                  <button
                    className="button primary"
                    disabled={busy}
                    onClick={() => navigate("activation")}
                  >
                    Review channel access
                  </button>
                </>
              )}
            <Guide provider={item.id} />
            <button className="button" disabled={busy} onClick={() => navigate(item.page)}>
              {item.id === "slack" ? "Choose channel" : item.done ? "Manage" : "Connect"}
            </button>
          </section>
        ))}
        <AppCards apps={apps} hide={legacy} />
      </div>
      <div className="between divider">
        <p>{settings.active ? "Hoot is active." : "Saving credentials leaves Hoot paused."}</p>
        <button className="button primary" disabled={busy} onClick={() => navigate("activation")}>
          Review activation →
        </button>
      </div>
    </div>
  );
}
