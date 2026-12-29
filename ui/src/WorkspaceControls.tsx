import { Pause as PauseIcon, Play } from "lucide-react";
import { useEffect, useRef, useState } from "react";
import { Dialog } from "./controls";
import { client } from "./api";
import { Mark, Notice } from "./shared";
import type { Dashboard as Actions, Session, Settings } from "./types";

export function workspaceNotifications(settings: Settings) {
  const { active } = settings;
  const notifications = [];
  if (!active) notifications.push("Workspace replies are paused.");
  if (settings.slack_working_scope_missing)
    notifications.push("Slack needs permission to show the working indicator.");
  if (!settings.openrouter) notifications.push("Set up OpenRouter to enable model replies.");
  if (settings.pending_sources?.length)
    notifications.push("New connections are waiting for channel approval.");
  return notifications;
}

export function WorkspaceAction({
  active,
  onPause,
  onResume,
}: {
  active: boolean;
  onPause: () => void;
  onResume: () => void;
}) {
  return active ? (
    <button className="button workspace-pause" onClick={onPause}>
      <PauseIcon size={14} />
      Pause Hoot
    </button>
  ) : (
    <button className="button workspace-pause" onClick={onResume}>
      <Play size={14} />
      Resume Hoot
    </button>
  );
}

export function ConfirmPause({
  onClose,
  onConfirm,
}: {
  onClose: () => void;
  onConfirm: () => void;
}) {
  return (
    <Dialog title="Pause Hoot everywhere?" onClose={onClose}>
      <p>
        Pausing stops replies in every channel. Channels that are already paused stay paused, and
        resuming the workspace later does not resume them.
      </p>
      <div className="actions">
        <button type="button" className="button" onClick={onClose}>
          Cancel
        </button>
        <button
          type="button"
          className="button danger"
          onClick={() => {
            onClose();
            onConfirm();
          }}
        >
          Pause workspace
        </button>
      </div>
    </Dialog>
  );
}

export function Pause({
  session,
  onSuccess,
  reload,
}: {
  session: Session;
  onSuccess: (s: Settings) => void;
  reload: Actions["reload"];
}) {
  const [attempt, setAttempt] = useState(0);
  const [error, setError] = useState<unknown>();
  const success = useRef(onSuccess);
  useEffect(() => {
    const controller = new AbortController();
    const request = client(controller.signal, session.csrf);
    request<Settings>("settings/pause", {})
      .then(success.current)
      .catch((e) => {
        if (!controller.signal.aborted) setError(e);
      });
    return () => controller.abort();
  }, [attempt, session.csrf]);
  return (
    <main className="loading">
      <Mark name="owl" size={60} />
      <Notice message="Pausing replies…" error={error} />
      {!!error && (
        <div className="actions">
          <button
            className="button primary"
            onClick={() => {
              setError(undefined);
              setAttempt((n) => n + 1);
            }}
          >
            Retry pause
          </button>
          <button className="button" onClick={() => reload()}>
            Reload workspace
          </button>
        </div>
      )}
    </main>
  );
}
