import { Admins } from "./Admins";
import { NetworkPolicyEditor, WorkspaceGuidance } from "./Channels";
import { OpenRouter } from "./OpenRouter";
import { useDashboard } from "./shared";
import { workspaceUrl } from "./routes";

export type SettingsSection =
  | "settings"
  | "intelligence"
  | "administrators"
  | "security"
  | "advanced";

const sections: [SettingsSection, string][] = [
  ["settings", "General"],
  ["intelligence", "Intelligence"],
  ["administrators", "Administrators"],
  ["security", "Security"],
  ["advanced", "Advanced"],
];

/**
 * The five-section Settings host. Each section is an addressable deep link;
 * child issues fill the Intelligence, Administrators, Security and Advanced
 * slots without adding another top-level editor.
 */
export function SettingsPage({ section }: { section: SettingsSection }) {
  const { session, navigate, busy } = useDashboard();
  return (
    <div className="stack settings-page">
      <nav className="settings-tabs" aria-label="Settings sections">
        {sections.map(([id, label]) => (
          <a
            key={id}
            href={workspaceUrl(id)}
            aria-current={section === id ? "page" : undefined}
            onClick={(event) => {
              event.preventDefault();
              if (!busy) navigate(id);
            }}
          >
            {label}
          </a>
        ))}
      </nav>
      {section === "settings" && <GeneralSettings />}
      {section === "intelligence" && <OpenRouter />}
      {section === "administrators" &&
        (session.role === "owner" ? (
          <Admins />
        ) : (
          <section className="panel pad stack" aria-label="Administrators">
            <h2>Administrators</h2>
            <p>Only the workspace owner can manage administrators.</p>
          </section>
        ))}
      {section === "security" && <SecuritySettings />}
      {section === "advanced" && <AdvancedSettings />}
    </div>
  );
}

function GeneralSettings() {
  const { settings, session } = useDashboard();
  return (
    <div className="stack">
      <section className="panel pad stack" aria-label="Workspace defaults">
        <h2>Workspace defaults</h2>
        <div className="tight">
          <strong>Default participation</strong>
          <p>{settings.reply_mode ?? "Each channel chooses its own participation."}</p>
          <small>
            This is the value the server reports. New channels start from it; existing channel
            choices are unchanged by saving anything on this page.
          </small>
        </div>
        <div className="tight">
          <strong>Who may change participation</strong>
          <p>Channel members, unless a Hoot admin locks participation for that channel.</p>
          <small>
            There is no workspace-wide override. Administrators lock a field per channel in
            Channels.
          </small>
        </div>
        <div className="tight">
          <strong>Limits</strong>
          <p>
            Channel instructions are limited to 8,192 characters. Workspace guidance bounds channel
            guidance and is context, never authorization.
          </p>
        </div>
      </section>
      <WorkspaceGuidance csrf={session.csrf} initial={settings.workspace_guidance} />
    </div>
  );
}

function SecuritySettings() {
  const { settings, session, pause } = useDashboard();
  const network = settings.workspace_network ?? settings.network_policy;
  return (
    <div className="stack">
      <section className="panel pad stack" aria-label="Workspace security">
        <h2>Workspace security</h2>
        <p>
          Workspace status: {settings.active ? "Active" : "Paused"} · revision {settings.revision}
        </p>
        <p>
          Write tools require the requester’s approval unless a channel grants an explicit
          exception. Write access never implies auto-approval.
        </p>
        {settings.active && (
          <button className="button pause" onClick={pause}>
            Pause Hoot
          </button>
        )}
      </section>
      {network?.available_origins ? (
        <section className="panel pad stack" aria-label="Network restrictions">
          <h2>Network restrictions</h2>
          <p className="muted">
            Restrict approved plugin destinations for every channel. Empty means approved plugin
            operations remain allowed.
          </p>
          <NetworkPolicyEditor
            key={"workspace-" + (network.revision ?? 0)}
            csrf={session.csrf}
            scope="workspace"
            label="Workspace network restriction"
            revision={network.revision ?? 1}
            origins={network.origins ?? []}
            available={network.available_origins}
          />
        </section>
      ) : (
        <section className="panel pad stack" aria-label="Network restrictions">
          <h2>Network restrictions</h2>
          <p>
            This Hoot server does not expose approved network origins to the dashboard, so there is
            nothing to edit here.
          </p>
        </section>
      )}
    </div>
  );
}

function AdvancedSettings() {
  const { settings } = useDashboard();
  return (
    <section className="panel pad stack" aria-label="Advanced workspace settings">
      <h2>Advanced</h2>
      <p>
        Workspace revision {settings.revision} · {settings.channels?.length ?? 0} configured{" "}
        {settings.channels?.length === 1 ? "channel" : "channels"} ·{" "}
        {settings.active ? "active" : "paused"}
      </p>
      <p>
        Deployment-managed values come from this Hoot server’s environment and are read-only here.
        The dashboard never simulates saving them.
      </p>
      <a className="guide-link" href="/docs/installation" target="_blank" rel="noopener noreferrer">
        Installation and diagnostics guide
      </a>
    </section>
  );
}
