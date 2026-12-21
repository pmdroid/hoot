import { useState } from "react";
import { client } from "./api";
import { SaveBar, Section, StatusPill } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice } from "./shared";

export type QuickChecksState = { enabled: boolean; revision: number; available: boolean };

/**
 * The channel's Quick checks permission. Members see its state. Only a Hoot
 * admin can change it, and nobody confirms a single check afterwards.
 */
export function QuickChecks({
  csrf,
  channel,
  state,
  admin,
  onChanged,
  onEditing,
}: {
  csrf: string;
  channel: string;
  state: QuickChecksState;
  admin: boolean;
  onChanged: (notice: string) => void;
  onEditing: () => void;
}) {
  const [enabled, setEnabled] = useState(state.enabled);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<unknown>();
  const dirty = enabled !== state.enabled;
  useUnsavedChanges(dirty);

  async function save() {
    if (pending || !dirty) return;
    setPending(true);
    setFailure(undefined);
    try {
      await client(new AbortController().signal, csrf)<QuickChecksState>(
        "channels/" + encodeURIComponent(channel) + "/quick-checks",
        { revision: state.revision, enabled },
      );
      onChanged(
        enabled
          ? "Quick checks are on for this channel."
          : "Quick checks are off for this channel.",
      );
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  return (
    <Section
      title="Quick checks"
      actions={
        <StatusPill tone={state.enabled && state.available ? "good" : "neutral"}>
          {!state.available ? "Unavailable" : state.enabled ? "On" : "Off"}
        </StatusPill>
      }
    >
      <p>
        A quick check lets Hoot run a small JavaScript calculation in an isolated sandbox during a
        conversation in this channel. The script reaches no network, files, apps or secrets, and
        each run can use at most three. Hoot does not ask before each check.
      </p>
      {!state.available && (
        <p className="muted">
          This Hoot server cannot run the sandbox, so quick checks stay off whatever is saved here.
        </p>
      )}
      {admin ? (
        <>
          <label className="row">
            <input
              type="checkbox"
              checked={enabled}
              disabled={pending}
              onChange={(event) => {
                setEnabled(event.target.checked);
                onEditing();
              }}
            />
            <span>Allow quick checks in this channel</span>
          </label>
          {!!failure && <Notice error={failure} />}
          <SaveBar
            dirty={dirty}
            pending={pending}
            onSave={() => void save()}
            onDiscard={() => {
              setEnabled(state.enabled);
              setFailure(undefined);
            }}
            saveLabel="Save quick checks"
          />
        </>
      ) : (
        <p className="muted">Only a Hoot admin can change this.</p>
      )}
    </Section>
  );
}
