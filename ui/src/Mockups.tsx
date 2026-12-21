import { useState } from "react";
import { client } from "./api";
import { SaveBar, Section, StatusPill } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice } from "./shared";

export type MockupsState = { enabled: boolean; revision: number; available: boolean };

/**
 * The channel's Mockups permission. Members see its state. Only a Hoot admin
 * can change it. A mockup is still drawn only when a person asks for one.
 */
export function Mockups({
  csrf,
  channel,
  state,
  admin,
  onChanged,
  onEditing,
}: {
  csrf: string;
  channel: string;
  state: MockupsState;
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
      await client(new AbortController().signal, csrf)<MockupsState>(
        "channels/" + encodeURIComponent(channel) + "/mockups",
        { revision: state.revision, enabled },
      );
      onChanged(enabled ? "Mockups are on for this channel." : "Mockups are off for this channel.");
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  return (
    <Section
      title="Mockups"
      actions={
        <StatusPill tone={state.enabled && state.available ? "good" : "neutral"}>
          {!state.available ? "Unavailable" : state.enabled ? "On" : "Off"}
        </StatusPill>
      }
    >
      <p>
        A mockup is a picture Hoot draws when someone in this channel asks for a mockup or a
        diagram. Hoot renders it in a sandboxed browser with scripts and the network switched off.
        While this is off, the person gets the explanation with a text diagram instead.
      </p>
      {!state.available && (
        <p className="muted">
          The browser on this Hoot server has not passed the sandbox test, so requests get a text
          diagram whatever is saved here.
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
            <span>Allow mockups in this channel</span>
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
            saveLabel="Save mockups"
          />
        </>
      ) : (
        <p className="muted">Only a Hoot admin can change this.</p>
      )}
    </Section>
  );
}
