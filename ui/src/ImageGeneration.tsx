import { useState } from "react";
import { client } from "./api";
import { SaveBar, Section, StatusPill } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice } from "./shared";

export type ImageGenerationState = { enabled: boolean; revision: number; available: boolean };

/**
 * The channel's Image generation permission. Members see its state. Only a
 * Hoot admin can change it. Each picture is a paid request to OpenRouter, and
 * one is made only when a person asks Hoot for a picture.
 */
export function ImageGeneration({
  csrf,
  channel,
  state,
  admin,
  onChanged,
  onEditing,
}: {
  csrf: string;
  channel: string;
  state: ImageGenerationState;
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
      await client(new AbortController().signal, csrf)<ImageGenerationState>(
        "channels/" + encodeURIComponent(channel) + "/image-generation",
        { revision: state.revision, enabled },
      );
      onChanged(
        enabled
          ? "Image generation is on for this channel."
          : "Image generation is off for this channel.",
      );
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  return (
    <Section
      title="Image generation"
      actions={
        <StatusPill tone={state.enabled && state.available ? "good" : "neutral"}>
          {!state.available ? "Unavailable" : state.enabled ? "On" : "Off"}
        </StatusPill>
      }
    >
      <p>
        Hoot makes a picture from a text prompt when someone in this channel asks for one, such as
        an illustration or an icon idea. Each picture is a paid request to the workspace's image
        model at OpenRouter, and so is each Regenerate. Only the prompt is sent. Nobody is asked to
        approve a picture first, so this permission and the spend limits decide what is made.
      </p>
      {!state.available && (
        <p className="muted">
          No image model is picked for this workspace, so no pictures are made whatever is saved
          here. A Hoot admin can pick one in the OpenRouter settings.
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
            <span>Allow image generation in this channel</span>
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
            saveLabel="Save image generation"
          />
        </>
      ) : (
        <p className="muted">Only a Hoot admin can change this.</p>
      )}
    </Section>
  );
}
