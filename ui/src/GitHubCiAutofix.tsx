import { useCallback, useEffect, useState, type FormEvent } from "react";
import { ApiError, client } from "./api";
import { StatusPill } from "./controls";

type WebhookSettings = {
  configured: boolean;
  endpoint_url: string;
  revision: number;
  updated_by?: string | null;
  updated_at?: string | null;
};

type ChannelCiSettings = {
  channel: string;
  enabled: boolean;
  open_as_draft: boolean;
  max_attempts: number;
  revision: number;
  webhook_configured: boolean;
};

function errorText(error: unknown, fallback: string): string {
  if (error instanceof ApiError) return error.message;
  if (error instanceof Error && error.message) return error.message;
  return fallback;
}

export function GitHubWebhookSettings({ csrf }: { csrf: string }) {
  const [view, setView] = useState<WebhookSettings>();
  const [available, setAvailable] = useState(true);
  const [secret, setSecret] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  const [reload, setReload] = useState(0);
  const refresh = useCallback(() => setReload((n) => n + 1), []);

  useEffect(() => {
    const controller = new AbortController();
    client(
      controller.signal,
      csrf,
    )<WebhookSettings>("settings/github-webhook")
      .then((data) => {
        if (!controller.signal.aborted) {
          setView(data);
          setAvailable(true);
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) setAvailable(false);
      });
    return () => controller.abort();
  }, [csrf, reload]);

  if (!available || !view) return null;

  async function save(event: FormEvent) {
    event.preventDefault();
    if (busy || !view) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      const updated = await client(new AbortController().signal, csrf)<WebhookSettings>(
        "settings/github-webhook",
        { secret, revision: view.revision },
      );
      setView(updated);
      setSecret("");
      setNotice("GitHub webhook secret saved.");
      refresh();
    } catch (e) {
      setError(errorText(e, "Could not save GitHub webhook secret."));
    } finally {
      setBusy(false);
    }
  }

  async function clear() {
    if (busy || !view) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      const updated = await client(new AbortController().signal, csrf)<WebhookSettings>(
        "settings/github-webhook",
        { clear: true, revision: view.revision },
      );
      setView(updated);
      setSecret("");
      setNotice("GitHub webhook secret cleared.");
      refresh();
    } catch (e) {
      setError(errorText(e, "Could not clear GitHub webhook secret."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="panel pad stack" aria-label="GitHub CI webhooks">
      <div className="between">
        <div className="tight">
          <h2>GitHub CI webhooks</h2>
          <p className="muted">
            Receive signed GitHub check and workflow events to automatically fix failing CI on
            Hoot-opened pull requests and report PR readiness in Slack.
          </p>
        </div>
        <StatusPill tone={view.configured ? "good" : "warn"}>
          {view.configured ? "Configured" : "Not configured"}
        </StatusPill>
      </div>
      <div className="tight">
        <strong>Webhook payload URL</strong>
        <code>{view.endpoint_url}</code>
        <small>
          Configure a GitHub repository or organization webhook pointing here with content type{" "}
          <code>application/json</code> and events: Check runs, Check suites, Workflow runs, and
          Pull requests.
        </small>
      </div>
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      <form className="stack" onSubmit={(e) => void save(e)}>
        <label className="tight">
          {view.configured ? "Rotate webhook secret" : "Webhook secret"}
          <input
            type="password"
            required
            minLength={16}
            maxLength={256}
            autoComplete="new-password"
            placeholder="At least 16 characters"
            value={secret}
            onChange={(event) => setSecret(event.target.value)}
          />
        </label>
        <div className="actions">
          <button type="submit" className="button primary" disabled={busy || secret.length < 16}>
            {view.configured ? "Rotate secret" : "Save secret"}
          </button>
          {view.configured && (
            <button type="button" className="button" disabled={busy} onClick={() => void clear()}>
              Clear secret
            </button>
          )}
        </div>
      </form>
    </section>
  );
}

export function ChannelCiAutofix({ csrf, channel }: { csrf: string; channel: string }) {
  const path = "channels/" + encodeURIComponent(channel) + "/ci-autofix";
  const [view, setView] = useState<ChannelCiSettings>();
  const [available, setAvailable] = useState(true);
  const [enabled, setEnabled] = useState(false);
  const [openAsDraft, setOpenAsDraft] = useState(true);
  const [maxAttempts, setMaxAttempts] = useState(2);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();

  useEffect(() => {
    const controller = new AbortController();
    client(
      controller.signal,
      csrf,
    )<ChannelCiSettings>(path)
      .then((data) => {
        if (!controller.signal.aborted) {
          setView(data);
          setEnabled(data.enabled);
          setOpenAsDraft(data.open_as_draft);
          setMaxAttempts(data.max_attempts);
          setAvailable(true);
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) setAvailable(false);
      });
    return () => controller.abort();
  }, [csrf, path]);

  if (!available || !view) return null;

  const dirty =
    enabled !== view.enabled ||
    openAsDraft !== view.open_as_draft ||
    maxAttempts !== view.max_attempts;

  async function save(event: FormEvent) {
    event.preventDefault();
    if (busy || !view || !dirty) return;
    setBusy(true);
    setError(undefined);
    setNotice(undefined);
    try {
      const updated = await client(new AbortController().signal, csrf)<ChannelCiSettings>(
        path,
        {
          enabled,
          open_as_draft: openAsDraft,
          max_attempts: maxAttempts,
          revision: view.revision,
        },
        undefined,
        "PUT",
      );
      setView(updated);
      setEnabled(updated.enabled);
      setOpenAsDraft(updated.open_as_draft);
      setMaxAttempts(updated.max_attempts);
      setNotice("CI auto-fix settings saved.");
    } catch (e) {
      setError(errorText(e, "Could not save CI auto-fix settings."));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="panel pad stack" aria-label="GitHub CI auto-fix">
      <div className="between">
        <div className="tight">
          <h2>GitHub CI auto-fix</h2>
          <p className="muted">
            Watch Hoot-opened pull requests for failing CI checks, run bounded fixes in the
            background Implementer, and report PR readiness in the Slack thread.
          </p>
        </div>
        <StatusPill tone={view.enabled ? "good" : "warn"}>
          {view.enabled ? "Enabled" : "Off"}
        </StatusPill>
      </div>
      {!view.webhook_configured && (
        <p className="muted">
          Configure a GitHub webhook secret under Settings → Security before enabling CI webhooks.
        </p>
      )}
      {error && <p role="alert">{error}</p>}
      {notice && <p role="status">{notice}</p>}
      <form className="stack" onSubmit={(e) => void save(e)}>
        <label className="row">
          <input
            type="checkbox"
            checked={enabled}
            onChange={(event) => setEnabled(event.target.checked)}
          />
          Automatically retry failing CI checks on Hoot pull requests
        </label>
        <label className="row">
          <input
            type="checkbox"
            checked={openAsDraft}
            disabled={!enabled}
            onChange={(event) => setOpenAsDraft(event.target.checked)}
          />
          Open Hoot pull requests as Draft until CI checks pass
        </label>
        <label className="tight">
          Maximum auto-fix attempts (1–5)
          <input
            type="number"
            min={1}
            max={5}
            disabled={!enabled}
            value={maxAttempts}
            onChange={(event) => setMaxAttempts(Number(event.target.value) || 1)}
          />
        </label>
        <div className="actions">
          <button type="submit" className="button primary" disabled={busy || !dirty}>
            Save CI auto-fix settings
          </button>
        </div>
      </form>
    </section>
  );
}
