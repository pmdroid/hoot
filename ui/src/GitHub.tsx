import { useRef, useState } from "react";
import { Guide, Notice, useDashboard } from "./shared";
import type { Settings } from "./types";

export function GitHub() {
  const { settings, request, write, navigate, signal, busy } = useDashboard();
  const keyFile = useRef<HTMLInputElement>(null);
  const [oauth, setOauth] = useState(false);
  const [appId, setAppId] = useState("");
  const [owner, setOwner] = useState(settings.github || "");
  const [slug, setSlug] = useState(settings.github_app_slug || "");
  const [installed, setInstalled] = useState(!!settings.github);
  const appSlug = slug.trim();
  const installUrl = /^[a-zA-Z0-9][a-zA-Z0-9-]{0,99}$/.test(appSlug)
    ? "https://github.com/apps/" + appSlug + "/installations/new"
    : null;
  const [error, setError] = useState<unknown>();
  const shared =
    settings.active && settings.github && !settings.pending_sources?.includes("github");
  async function connect() {
    if (!installed) return;
    setError(undefined);
    try {
      if (!oauth) {
        const file = keyFile.current?.files?.[0];
        if (!file || file.size > 8192) {
          setError(new Error("Select a GitHub App PEM file up to 8 KiB."));
          return;
        }
        const data = await write(async () => {
          const pem = await file.text();
          const proof = await request<{ test_id: string }>("settings/test", {
            revision: settings.revision,
            provider: "github",
            target: owner.trim(),
            app_id: appId.trim(),
            key: pem,
          });
          if (keyFile.current) keyFile.current.value = "";
          return request<Settings>("settings/save", { test_id: proof.test_id });
        });
        if (!signal.aborted)
          navigate(
            "apps",
            shared
              ? "GitHub reconnected. Review activation to resume replies."
              : "GitHub connected. Review channel access in Apps.",
            data,
          );
        return;
      }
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
        <h3>1. Choose repositories on GitHub</h3>
        <p>
          Open the installation page, choose the account, then select{" "}
          <strong>Only select repositories</strong>. Install or save your changes and return here.
        </p>
        {!settings.github_app_slug && (
          <label className="tight">
            GitHub App slug
            <input
              value={slug}
              placeholder="my-hoot-app"
              onChange={(e) => setSlug(e.target.value)}
              disabled={busy}
            />
            <small>
              Use the part after github.com/apps/ in your app’s public URL. Find it in{" "}
              <a href="https://github.com/settings/apps" target="_blank" rel="noopener noreferrer">
                GitHub App settings
              </a>
              .
            </small>
          </label>
        )}
        {installUrl && (
          <a className="button primary" href={installUrl} target="_blank" rel="noopener noreferrer">
            Install or configure repositories ↗
          </a>
        )}
        {appSlug && !installUrl && (
          <small>Check the app slug. Use letters, numbers and hyphens only.</small>
        )}
        <label>
          <input
            type="checkbox"
            checked={installed}
            onChange={(e) => setInstalled(e.target.checked)}
            disabled={busy}
          />{" "}
          The app is installed on the intended repositories
        </label>
        <h3>2. Connect the installation</h3>
        {settings.github_oauth_available && (
          <label className="tight">
            Authentication
            <select
              disabled={busy}
              value={oauth ? "oauth" : "app"}
              onChange={(e) => setOauth(e.target.value === "oauth")}
            >
              <option value="app">GitHub App installation</option>
              <option value="oauth">GitHub App user authorization (OAuth)</option>
            </select>
          </label>
        )}
        <label className="tight">
          Organization or user login
          <input
            required
            maxLength={39}
            placeholder="octocat"
            value={owner}
            onChange={(e) => setOwner(e.target.value)}
            disabled={busy}
          />
        </label>
        {!oauth && (
          <>
            <label className="tight">
              App ID
              <input
                required
                inputMode="numeric"
                pattern="[0-9]+"
                maxLength={20}
                value={appId}
                disabled={busy}
                onChange={(e) => setAppId(e.target.value)}
              />
            </label>
            <label className="tight">
              GitHub App private key (.pem)
              <input required type="file" ref={keyFile} accept=".pem" disabled={busy} />
            </label>
            <small>
              Use a dedicated read-only app. Hoot encrypts its key in PostgreSQL and requests
              short-lived tokens for the chosen installation. No user OAuth is needed.
            </small>
          </>
        )}
        <Notice error={error} />
        <button className="button primary" disabled={busy || !installed || !owner.trim()}>
          {!oauth
            ? "Verify and save GitHub App"
            : settings.github
              ? "Reconnect with GitHub"
              : "Connect with GitHub"}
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
