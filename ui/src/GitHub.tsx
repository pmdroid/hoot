import { CredentialForms } from "./CredentialForms";
import { useState } from "react";
import { Guide, Notice, useDashboard } from "./shared";
import type { Settings } from "./types";

export function GitHub() {
  const { settings, request, write, navigate, signal, busy } = useDashboard();
  const app = settings.github_app_available;
  const [owner, setOwner] = useState(settings.github || "");
  const [error, setError] = useState<unknown>();
  const shared =
    settings.active &&
    settings.github &&
    (settings.channels?.some((c) => c.active && !c.pending_sources.includes("github")) ??
      !settings.pending_sources?.includes("github"));
  async function connect() {
    setError(undefined);
    try {
      const grant = await write(() =>
        request<{ url: string }>("github/authorize", {
          owner: app ? undefined : owner.trim(),
          revision: settings.revision,
        }),
      );
      const url = new URL(grant.url);
      if (
        url.origin !== "https://github.com" ||
        (app
          ? !/^\/apps\/[a-zA-Z0-9-]+\/installations\/new$/.test(url.pathname)
          : url.pathname !== "/login/oauth/authorize")
      )
        throw new Error();
      if (!signal.aborted) window.location.assign(url.href);
    } catch (e) {
      if (!signal.aborted) setError(e);
    }
  }
  async function disconnect() {
    if (
      !window.confirm(
        "Disconnect GitHub and remove its connection?" + (shared ? " Hoot will pause." : ""),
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
      <section className="panel pad stack">
        <form
          className="stack"
          onSubmit={(e) => {
            e.preventDefault();
            void connect();
          }}
        >
          <h2>GitHub App</h2>
          {app ? (
            <p>
              Choose repositories for the configured account on GitHub. Hoot will verify the
              installation when you return.
            </p>
          ) : settings.github_oauth_available ? (
            <label>
              Organization or user login
              <input required value={owner} onChange={(e) => setOwner(e.target.value)} />
            </label>
          ) : (
            <p>
              {settings.credential_forms?.some((f) => f.provider === "github")
                ? "Configure credentials below to enable GitHub login."
                : "Ask your server operator to configure the GitHub App. See the setup guide for details."}
            </p>
          )}
          {(app || settings.github_oauth_available) && (
            <button className="button primary" disabled={busy} type="submit">
              {app ? "Log in with GitHub" : "Connect with GitHub"}
            </button>
          )}
          <Notice error={error} />
          {settings.github && (
            <button type="button" className="button" disabled={busy} onClick={disconnect}>
              Disconnect GitHub
            </button>
          )}
        </form>
        <CredentialForms provider="github" />
      </section>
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
