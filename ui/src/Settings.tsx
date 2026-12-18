import { useState } from "react";
import { Admins } from "./Admins";
import { NetworkPolicyEditor, WorkspaceGuidance } from "./Channels";
import { OpenRouter } from "./OpenRouter";
import { Dialog, SaveBar, SelectRow, StatusPill, useDraft } from "./controls";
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
  const { settings, session, pause, request, write, reload, busy } = useDashboard();
  const [confirming, setConfirming] = useState(false);
  const [resuming, setResuming] = useState(false);
  const [error, setError] = useState<unknown>();
  const network = settings.workspace_network ?? settings.network_policy;
  async function resume() {
    if (!settings.channel || resuming) return;
    setResuming(true);
    setError(undefined);
    try {
      await write(() =>
        request("settings/activate", {
          channel: settings.channel,
          revision: settings.revision,
        }),
      );
      reload("Hoot resumed. Channels that were paused stay paused.", "security");
    } catch (failure) {
      setError(failure);
    } finally {
      setResuming(false);
    }
  }
  return (
    <div className="stack">
      <section className="panel pad stack" aria-label="Workspace security">
        <div className="between">
          <h2>Workspace security</h2>
          <StatusPill tone={settings.active ? "good" : "warn"}>
            {settings.active ? "Workspace active" : "Workspace paused"}
          </StatusPill>
        </div>
        <p>
          Write tools require the requester’s approval unless a channel grants an explicit
          exception. Write access never implies auto-approval.
        </p>
        <div className="actions">
          {settings.active ? (
            <button className="button pause" onClick={() => setConfirming(true)}>
              Pause Hoot
            </button>
          ) : (
            <button
              className="button primary"
              disabled={busy || resuming || !settings.channel}
              onClick={() => void resume()}
            >
              {resuming ? "Resuming…" : "Resume Hoot"}
            </button>
          )}
        </div>
        {!settings.active && !settings.channel && (
          <small>Open a channel and activate it to resume Hoot.</small>
        )}
        {!settings.active && (
          <small>
            Resuming the workspace does not resume channels that were paused individually.
          </small>
        )}
        <Notice error={error} />
        <SelectRow
          label="Write approval default"
          value=""
          options={[{ value: "", label: "Requester approves each write" }]}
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
        <SelectRow
          label="Activity retention"
          value=""
          options={[{ value: "", label: "Deployment value" }]}
          disabled
          reason="Retention is deployment-managed and not exposed to the dashboard. The server value applies."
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
      {confirming && (
        <Dialog title="Pause Hoot everywhere?" onClose={() => setConfirming(false)}>
          <p>
            Pausing stops replies in every channel. Channels that are already paused stay paused,
            and resuming the workspace later does not resume them.
          </p>
          <div className="actions">
            <button type="button" className="button" onClick={() => setConfirming(false)}>
              Cancel
            </button>
            <button
              type="button"
              className="button danger"
              onClick={() => {
                setConfirming(false);
                pause();
              }}
            >
              Pause workspace
            </button>
          </div>
        </Dialog>
      )}
    </div>
  );
}

function AdvancedSettings() {
  const { settings } = useDashboard();
  return (
    <section className="panel pad stack" aria-label="Advanced workspace settings">
      <div className="between">
        <h2>Advanced</h2>
        <StatusPill tone={settings.active ? "good" : "warn"}>
          {settings.active ? "Workspace active" : "Workspace paused"}
        </StatusPill>
      </div>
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
