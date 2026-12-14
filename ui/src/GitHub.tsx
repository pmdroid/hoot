import { useState } from "react";
import { Guide, Notice, useDashboard } from "./shared";
import type { Settings } from "./types";

export function GitHub() {
  const { settings, request, write, navigate, signal, busy } = useDashboard();
  const [owner, setOwner] = useState(settings.github || "");
  const [error, setError] = useState<unknown>();
  const shared =
    settings.active && settings.github && !settings.pending_sources?.includes("github");
  async function connect() {
    setError(undefined);
    try {
      const grant = await write(() =>
        request<{ url: string }>("github/authorize", {
          owner: owner.trim(),
          revision: settings.revision,
        }),
      );
      const url = new URL(grant.url);
      if (url.origin !== "https://github.com" || url.pathname !== "/login/oauth/authorize")
        throw new Error();
      if (!signal.aborted) window.location.assign(url.href);
    } catch (e) {
      if (!signal.aborted) setError(e);
    }
  }
  async function disconnect() {
    if (
      !window.confirm(
        "Disconnect GitHub and delete its credentials?" + (shared ? " Hoot will pause." : ""),
      )
    )
      return;
    try {
      const data = await write(() =>
        request<Settings>("settings/disconnect", {
          provider: "github",
          revision: settings.revision,
        }),
      );
      if (!signal.aborted) navigate("apps", "GitHub disconnected.", data);
    } catch (e) {
      if (!signal.aborted) setError(e);
    }
  }
  return (
    <div className="grid">
      <form
        className="panel pad stack"
        onSubmit={(e) => {
          e.preventDefault();
          void connect();
        }}
      >
        <h2>GitHub App</h2>
        <p>Install the app on selected repositories, then authorize the shared account.</p>
        <label className="tight">
          Organization or user login
          <input
            required
            maxLength={39}
            placeholder="octocat"
            value={owner}
            onChange={(e) => setOwner(e.target.value)}
            disabled={busy || !settings.github_oauth_available}
          />
        </label>
        {!settings.github_oauth_available && (
          <small>
            Set GITHUB_CLIENT_ID and GITHUB_CLIENT_SECRET on the server to enable OAuth.
          </small>
        )}
        <Notice error={error} />
        <button
          className="button primary"
          disabled={busy || !settings.github_oauth_available || !owner.trim()}
        >
          {settings.github ? "Reconnect with GitHub" : "Connect with GitHub"}
        </button>
        {settings.github && (
          <button type="button" className="button" disabled={busy} onClick={disconnect}>
            Disconnect GitHub
          </button>
        )}
      </form>
      <section className="panel pad stack">
        <h2>Read-only access</h2>
        {settings.github && <strong>Connected to {settings.github}</strong>}
        <p>
          Hoot can inspect code, issues, pull requests and checks. Selected content can be sent to
          OpenRouter and shared with everyone in the activated channel.
        </p>
        <small>
          {shared
            ? "Reconnecting pauses replies for access review."
            : "Review channel access in Apps after authorization."}
        </small>
        <Guide provider="github" />
        <button className="button" disabled={busy} onClick={() => navigate("apps")}>
          Back to Apps
        </button>
      </section>
    </div>
  );
}
