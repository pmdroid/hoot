import {
  ChevronRight,
  SlidersHorizontal,
  Sparkles,
  ChartNoAxesCombined,
  Users,
  ShieldCheck,
  Box,
  Wrench,
  type LucideIcon,
} from "lucide-react";
import { useState } from "react";
import { Admins } from "./Admins";
import { Costs } from "./Costs";
import { CustomSkills } from "./CustomSkills";
import { GitHubWebhookSettings } from "./GitHubCiAutofix";
import { WorkspaceGuidance } from "./Channels";
import { WorkspaceNetwork } from "./WorkspaceNetwork";
import { OpenRouter } from "./OpenRouter";
import { Queue } from "./Queue";
import { Sandboxes } from "./Sandboxes";
import { SaveBar, SelectRow, StatusPill, useDraft } from "./controls";
import { type Writes, writeHelp, writeOptions } from "./ChannelActions";
import { Heading, Notice, useDashboard } from "./shared";
import { workspaceUrl } from "./routes";

export type SettingsSection =
  | "settings"
  | "intelligence"
  | "costs"
  | "administrators"
  | "security"
  | "sandboxes"
  | "advanced";

export const sections: [SettingsSection, string, LucideIcon][] = [
  ["settings", "General", SlidersHorizontal],
  ["intelligence", "Intelligence", Sparkles],
  ["costs", "Costs", ChartNoAxesCombined],
  ["administrators", "Administrators", Users],
  ["security", "Security", ShieldCheck],
  ["sandboxes", "Sandboxes", Box],
  ["advanced", "Advanced", Wrench],
];

/**
 * The Settings host. Each section is an addressable deep link;
 * child issues fill the Intelligence, Administrators, Security and Advanced
 * slots without adding another top-level editor.
 */
export function SettingsPage({
  section,
  panelKey,
}: {
  section: SettingsSection;
  panelKey: number;
}) {
  const { session, navigate, busy } = useDashboard();
  return (
    <div className="stack settings-page">
      <div className="workspace-settings-heading">
        <Heading>Workspace settings</Heading>
        <p>Manage how Hoot works across {session.team}.</p>
      </div>
      <nav className="settings-tabs" aria-label="Settings sections">
        {sections.map(([id, label, Icon]) => (
          <a
            key={id}
            href={workspaceUrl(id)}
            aria-current={section === id ? "page" : undefined}
            onClick={(event) => {
              event.preventDefault();
              if (!busy) navigate(id);
            }}
          >
            <Icon size={17} />
            {label}
          </a>
        ))}
      </nav>
      <div className="settings-panels stack" key={panelKey}>
        {section === "settings" && <GeneralSettings />}
        {section === "intelligence" && <OpenRouter inSettings />}
        {section === "costs" && <Costs />}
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
        {section === "sandboxes" && <Sandboxes />}
        {section === "advanced" && <AdvancedSettings />}
      </div>
    </div>
  );
}

function GeneralSettings() {
  const { settings, session, request, write, navigate, busy } = useDashboard();
  const defaults = settings.channel_defaults;
  const draft = useDraft(
    defaults ?? { mode: "mentions", mode_locked: false, writes: "ask" as Writes },
  );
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
        <SelectRow
          label="Default participation"
          help="Only Hoot admins can change a channel’s participation. Defaults apply to new channels."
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
          label="Default writes"
          help={writeHelp[draft.draft.writes ?? "ask"]}
          value={draft.draft.writes ?? "ask"}
          options={writeOptions}
          disabled={busy || !defaults}
          onChange={(writes) => draft.setDraft({ ...draft.draft, writes: writes as Writes })}
        />
        <a
          className="between settings-budget"
          href={workspaceUrl("usage")}
          onClick={(event) => {
            event.preventDefault();
            if (!busy) navigate("usage");
          }}
        >
          Monthly budgets <ChevronRight size={16} />
        </a>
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
      <CustomSkills csrf={session.csrf} scope="workspace" />
    </div>
  );
}

function SecuritySettings() {
  const { settings, session } = useDashboard();
  const network = settings.workspace_network ?? settings.network_policy;
  return (
    <div className="stack">
      {network?.available_origins ? (
        <section className="panel pad stack" aria-label="Network restrictions">
          <h2>Network restrictions</h2>
          <WorkspaceNetwork
            key={"workspace-" + (network.revision ?? 0)}
            csrf={session.csrf}
            revision={network.revision ?? 1}
            origins={network.origins ?? []}
            available={network.available_origins}
          />
        </section>
      ) : (
        <section className="panel pad stack" aria-label="Network restrictions">
          <h2>Network restrictions</h2>
          <p>Network rules are unavailable right now. Reload to check the workspace policy.</p>
        </section>
      )}
      <section className="panel pad stack" aria-label="Workspace security">
        <div className="between">
          <h2>Tool permissions</h2>
        </div>
        <div className="tight">
          <strong>Each channel decides about writes</strong>
          <p>
            Writes are off, ask first or are allowed. New channels start with the default under
            General.
          </p>
        </div>
        <div className="tight">
          <strong>New connections aren’t shared by default</strong>
          <p>An admin shares each connection with the channels that may use it.</p>
        </div>
      </section>
      <GitHubWebhookSettings csrf={session.csrf} />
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
      <Queue />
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
