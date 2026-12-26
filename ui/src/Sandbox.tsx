import { useState } from "react";
import { client } from "./api";
import { SaveBar, Section, StatusPill } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice } from "./shared";

export type SandboxState = {
  enabled: boolean;
  revision: number;
  mode: "scratch";
  repository: boolean;
  host: "ready" | "missing" | "unusable";
  available: boolean;
  previews?: boolean;
  previewsAvailable?: boolean;
  outbound?: boolean;
  outboundOrigins?: string[] | null;
  network?: { workspace: number; channel: number };
};

/**
 * The channel's Sandbox permission. It is off until a Hoot admin turns it on
 * for this channel; no other setting turns it on. Members see its state.
 */
export function Sandbox({
  csrf,
  channel,
  state,
  admin,
  onChanged,
  onEditing,
}: {
  csrf: string;
  channel: string;
  state: SandboxState;
  admin: boolean;
  onChanged: (notice: string) => void;
  onEditing: () => void;
}) {
  const [enabled, setEnabled] = useState(state.enabled);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<unknown>();
  const [previews, setPreviews] = useState(!!state.previews);
  const [outbound, setOutbound] = useState(!!state.outbound);
  const origins = state.outboundOrigins;
  const blocked = origins?.length === 0;
  const dirty =
    enabled !== state.enabled || previews !== !!state.previews || outbound !== !!state.outbound;
  useUnsavedChanges(dirty);

  async function save() {
    if (pending || !dirty) return;
    setPending(true);
    setFailure(undefined);
    try {
      await client(new AbortController().signal, csrf)<SandboxState>(
        "channels/" + encodeURIComponent(channel) + "/sandbox",
        {
          revision: state.revision,
          enabled,
          previews: enabled && previews,
          ...(state.network && { outbound: enabled && outbound, network: state.network }),
        },
      );
      onChanged(
        enabled ? "The sandbox is on for this channel." : "The sandbox is off for this channel.",
      );
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  return (
    <Section
      title="Sandbox"
      actions={
        <StatusPill tone={state.enabled && state.available ? "good" : "neutral"}>
          {!state.available ? "Unavailable" : state.enabled ? "On" : "Off"}
        </StatusPill>
      }
    >
      <p>
        Hoot can run shell commands and edit files in a disposable virtual machine when someone in
        this channel asks for work that needs it. On hosts with saved storage, Hoot can reopen
        scratch files for the same requester in this thread for up to 24 hours. Processes normally
        stop when the request finishes. Commands run with general shell access inside that machine,
        so turn this on only for channels whose members you trust with it.
      </p>
      <p className="muted">
        This is separate from repository access, image generation and app permissions. None of them
        turns the sandbox on, and turning it off stops sandbox work that has not been delivered yet.
      </p>
      {state.host === "missing" && (
        <p className="muted">
          This Hoot server has no KVM, so no sandbox can start whatever is saved here. Ordinary
          replies and reads still work. Sandboxes need a Linux host with /dev/kvm.
        </p>
      )}
      {state.host === "unusable" && (
        <p className="muted">
          This Hoot server has /dev/kvm, but Hoot cannot use it, so no sandbox can start whatever is
          saved here. Ordinary replies and reads still work. Give Hoot's service account access to
          the device, for example through the kvm group.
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
            <span>Allow the sandbox in this channel</span>
          </label>
          {(state.previewsAvailable || state.previews) && (
            <label className="row">
              <input
                type="checkbox"
                checked={enabled && previews}
                disabled={pending || !enabled || (!state.previewsAvailable && !previews)}
                onChange={(event) => {
                  setPreviews(event.target.checked);
                  onEditing();
                }}
              />
              <span>
                Allow private live previews for channel members for up to five minutes. Preview code
                runs in the viewer’s browser.
              </span>
            </label>
          )}
          {state.network && origins !== undefined && (
            <div className="tight">
              <label className="row">
                <input
                  type="checkbox"
                  checked={enabled && outbound}
                  disabled={pending || !enabled || (blocked && !outbound)}
                  onChange={(event) => {
                    setOutbound(event.target.checked);
                    onEditing();
                  }}
                />
                <span>Allow outbound HTTPS from the sandbox</span>
              </label>
              <p>
                {origins === null ? (
                  <strong>Enabling this allows all public HTTPS destinations on port 443.</strong>
                ) : blocked ? (
                  <strong>Current network rules block all sandbox destinations.</strong>
                ) : (
                  <>
                    Enabling this allows HTTPS on port 443 only to{" "}
                    <strong>{origins.map((origin) => new URL(origin).hostname).join(", ")}</strong>.
                  </>
                )}{" "}
                <a className="link" href="#channel-network">
                  Edit network rules
                </a>
              </p>
              <p className="muted">
                Code, dependencies and browser pages can send workspace data to allowed sites. HTTPS
                allows writes as well as reads. Hoot’s runtime downloads are managed separately.
              </p>
            </div>
          )}
          {!!failure && <Notice error={failure} />}
          <SaveBar
            dirty={dirty}
            pending={pending}
            onSave={() => void save()}
            onDiscard={() => {
              setEnabled(state.enabled);
              setPreviews(!!state.previews);
              setOutbound(!!state.outbound);
              setFailure(undefined);
            }}
            saveLabel="Save sandbox"
          />
        </>
      ) : (
        <>
          {state.outbound && !blocked && (
            <p>The sandbox can send HTTPS requests under this channel’s network rules.</p>
          )}
          <p className="muted">Only a Hoot admin can change this.</p>
        </>
      )}
    </Section>
  );
}
