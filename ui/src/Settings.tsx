import { useState } from "react";
import { Admins } from "./Admins";
import { NetworkPolicyEditor, WorkspaceGuidance } from "./Channels";
import { OpenRouter } from "./OpenRouter";
import { SaveBar, SelectRow, StatusPill, useDraft } from "./controls";
import { Heading, Notice, useDashboard } from "./shared";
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
      <div className="workspace-settings-heading">
        <Heading>Workspace settings</Heading>
        <p>Manage how Hoot works across {session.team}.</p>
      </div>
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
      {section === "intelligence" && <OpenRouter inSettings />}
      {section === "administrators" &&
        (session.role === "owner" ? (
          <Admins inSettings />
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
  const { settings, session, request, write, navigate, busy } = useDashboard();
  const defaults = settings.channel_defaults;
  const draft = useDraft(defaults ?? { mode: "mentions", mode_locked: false });
  const [error, setError] = useState<unknown>();
  async function save() {
    if (!defaults || busy || !draft.dirty) return;
    setError(undefined);
    try {
      const updated = await write(() =>
        request<typeof settings>("settings/channel-defaults", {
          revision: settings.revision,
          ...draft.draft,
        }),
      );
      draft.commit(updated.channel_defaults ?? draft.draft);
      navigate("settings", "Channel defaults saved.", updated);
    } catch (failure) {
      setError(failure);
    }
  }
  return (
    <div className="stack">
      <section className="panel pad stack" aria-label="Workspace defaults">
        <h2>Channel defaults</h2>
        <p>New channels start with these settings. Existing channels keep their current mode.</p>
        <SelectRow
          label="Default participation"
          value={draft.draft.mode}
          options={[
            { value: "mentions", label: "Mentions only" },
            { value: "smart_sleeping", label: "Smart" },
            { value: "smart", label: "Always awake" },
            { value: "every_conversation", label: "Every message" },
          ]}
          disabled={busy || !defaults}
          reason={!defaults ? "This server does not expose channel defaults." : undefined}
          onChange={(mode) => draft.setDraft({ ...draft.draft, mode })}
        />
        <SelectRow
          label="Who can change participation?"
          value={String(draft.draft.mode_locked)}
          options={[
            { value: "false", label: "Channel members" },
            { value: "true", label: "Workspace admins" },
          ]}
          disabled={busy || !defaults}
          onChange={(locked) => draft.setDraft({ ...draft.draft, mode_locked: locked === "true" })}
        />
        <Notice error={error} />
        {defaults && (
          <SaveBar
            dirty={draft.dirty}
            pending={busy}
            onSave={() => void save()}
            onDiscard={draft.reset}
            saveLabel="Save channel defaults"
          />
        )}
      </section>
      <WorkspaceGuidance csrf={session.csrf} initial={settings.workspace_guidance} />
    </div>
  );
}

function SecuritySettings() {
  const { settings, session } = useDashboard();
  const network = settings.workspace_network ?? settings.network_policy;
  return (
    <div className="stack">
      <section className="panel pad stack" aria-label="Workspace security">
        <div className="between">
          <h2>Tool permissions</h2>
        </div>
        <p>
          Write tools require the requester’s approval unless a channel grants an explicit
          exception. Write access never implies auto-approval.
        </p>
        <SelectRow
          label="Write approval default"
          value=""
          options={[{ value: "", label: "Requester approval required" }]}
          disabled
          reason="The server enforces this default. Channel exceptions stay scoped to their channel and are edited in Channels."
          onChange={() => {}}
        />
        <SelectRow
          label="New connections"
          value=""
          options={[{ value: "", label: "Unshared until reviewed" }]}
          disabled
          reason="A new connection is never shared automatically. An administrator reviews it for each channel."
          onChange={() => {}}
        />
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
  const runtime = settings.runtime_policy;
  const days = runtime?.thread_retention_days;
  const retention =
    days === undefined
      ? "Deployment value"
      : days === 0
        ? "No age limit"
        : days === 1
          ? "1 day"
          : days + " days";
  return (
    <div className="stack">
      <section className="panel pad stack" aria-label="Advanced workspace settings">
        <h2>Data and diagnostics</h2>
        <p>Manage conversation history and diagnostic detail.</p>
        <SelectRow
          label="Thread history"
          value=""
          options={[{ value: "", label: retention }]}
          disabled
          reason="Retention is deployment-managed. This is the current server’s policy."
          onChange={() => {}}
        />
        <SelectRow
          label="Diagnostic detail"
          value=""
          options={[{ value: "", label: runtime?.diagnostic_filter ?? "Deployment value" }]}
          disabled
          reason="The current server applies this log filter at startup."
          onChange={() => {}}
        />
        <p>
          Diagnostics:{" "}
          <a href="/docs/installation" target="_blank" rel="noopener noreferrer">
            installation and logs
          </a>
          . Secrets and raw environment values are never shown here.
        </p>
      </section>
      <section className="panel pad stack" aria-label="Workspace availability">
        <div className="between">
          <h2>Workspace availability</h2>
          <StatusPill tone={settings.active ? "good" : "warn"}>
            {settings.active ? "Workspace active" : "Workspace paused"}
          </StatusPill>
        </div>
        <SelectRow
          label="Global status"
          value={settings.active ? "active" : "paused"}
          options={[
            { value: "active", label: "Active" },
            { value: "paused", label: "Paused" },
          ]}
          disabled
          reason="Workspace pause currently deactivates its channels. Manage activation in Channels until a reversible workspace pause is available."
          onChange={() => {}}
        />
      </section>
    </div>
  );
}
