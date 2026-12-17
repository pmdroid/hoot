import { AppCards, useApps } from "./AppSetup";
import { NetworkPolicyEditor, WorkspaceGuidance } from "./Channels";
import { Badge, Guide, Mark, Preview, names, useDashboard } from "./shared";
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
    settings: { openrouter },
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
  ];
}
export function Overview() {
  const {
    settings: {
      channels,
      channel,
      active,
      github,
      linear,
      datadog,
      sentry,
      plugins,
      workspace_guidance,
      workspace_network,
      network_policy,
    },
    navigate,
    busy,
    session,
  } = useDashboard();
  const networkSettings = workspace_network ?? network_policy;
  const connected = plugins?.filter((p) => p.connection).map((p) => p.name || p.plugin) ?? [];
  const steps = [
    ...useConnections(),
    {
      id: "apps",
      label: "Data sources",
      detail:
        [
          github && "GitHub",
          sentry && "Sentry",
          linear && "Linear",
          datadog && "Datadog",
          ...connected,
        ]
          .filter(Boolean)
          .join(" · ") || "Connect GitHub, Sentry, Linear or Datadog.",
      page: "apps" as const,
      done: !!(github || linear || sentry || datadog || connected.length),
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
      {(session.role === "owner" || session.role === "admin") && (
        <>
          <WorkspaceGuidance csrf={session.csrf} initial={workspace_guidance} />
          {networkSettings?.available_origins && (
            <section className="panel pad stack" aria-label="Network restrictions">
              <h2>Network restrictions</h2>
              <p className="muted">
                Restrict approved plugin destinations for every channel. Empty means approved plugin
                operations remain allowed.
              </p>
              <NetworkPolicyEditor
                key={"workspace-" + (networkSettings.revision ?? 0)}
                csrf={session.csrf}
                scope="workspace"
                label="Workspace network restriction"
                revision={networkSettings.revision ?? 1}
                origins={networkSettings.origins ?? []}
                available={networkSettings.available_origins}
              />
            </section>
          )}
        </>
      )}
    </div>
  );
}
export function Apps() {
  const { settings, navigate, busy } = useDashboard();
  const apps = useApps();
  const providers = useConnections();
  return (
    <div className="stack">
      <div className="between actions">
        <h2>Connections</h2>
        <button className="button" disabled={busy} onClick={() => navigate("plugins")}>
          Manage plugins
        </button>
      </div>
      <div className="cards">
        {providers.map((item) => (
          <section key={item.id} className="panel pad">
            <div className="between">
              <Mark name={item.id} />
              <Badge on={item.done}>{item.done ? "Connected" : "Set up"}</Badge>
            </div>
            <h2>{names[item.id]}</h2>
            <p>{item.detail}</p>
            <Guide provider={item.id} />
            <button className="button" disabled={busy} onClick={() => navigate(item.page)}>
              {item.id === "slack" ? "Choose channel" : item.done ? "Manage" : "Connect"}
            </button>
          </section>
        ))}
        <AppCards apps={apps} />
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
