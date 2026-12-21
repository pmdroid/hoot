import { useEffect, useState } from "react";
import { Badge, Notice, useDashboard } from "./shared";
import type { NotificationSetup as Declaration } from "./setup";

type Status = {
  state: "available" | "pending" | "connected" | "server_managed";
  projectId?: string | null;
};

/** Host-owned integration setup, separate from plugin sign-in and channel access. */
export function NotificationSetup({
  plugin,
  declaration,
}: {
  plugin: string;
  declaration: Declaration;
}) {
  const resource = "apps/" + encodeURIComponent(plugin) + "/notifications";
  const panelId = plugin + "-notifications";
  const formId = plugin + "-setup-code";
  const { request, write, busy, session } = useDashboard();
  const admin = session.role === "owner" || session.role === "admin";
  const [status, setStatus] = useState<Status>();
  const [error, setError] = useState<unknown>();
  const [token, setToken] = useState("");
  const [checking, setChecking] = useState(true);
  const [connecting, setConnecting] = useState(false);

  function checkConnection() {
    setChecking(true);
    setError(undefined);
    request<Status>(resource)
      .then((result) => {
        setStatus(result);
        if (result.state === "connected" || result.state === "server_managed") setToken("");
      })
      .catch(setError)
      .finally(() => setChecking(false));
  }

  useEffect(() => {
    if (!admin) return;
    const controller = new AbortController();
    request<Status>(resource, undefined, controller.signal)
      .then(setStatus)
      .catch((cause) => {
        if (!controller.signal.aborted) setError(cause);
      })
      .finally(() => {
        if (!controller.signal.aborted) setChecking(false);
      });
    return () => controller.abort();
  }, [admin, request, resource]);

  if (!admin) return null;

  return (
    <section className="panel pad stack" aria-labelledby={panelId}>
      <div className="between">
        <h3 id={panelId}>{declaration.title}</h3>
        <Badge on={status?.state === "connected" || status?.state === "server_managed"}>
          {status?.state === "connected"
            ? "Connected"
            : status?.state === "pending"
              ? "Setup pending"
              : status?.state === "server_managed"
                ? "Managed by server"
                : checking
                  ? "Checking…"
                  : "Not connected"}
        </Badge>
      </div>
      <p>{declaration.description}</p>
      {status?.state === "connected" ? (
        <p>
          {status.projectId === null
            ? "Hoot can receive updates from all projects. It only notifies requesters for linked work they can still access."
            : "Hoot is ready to receive updates from the connection linked by your setup code."}
        </p>
      ) : status?.state === "server_managed" ? (
        <p>This receiver is managed by your Hoot server. No setup code is needed.</p>
      ) : status ? (
        <form
          className="stack"
          autoComplete="off"
          onSubmit={(event) => {
            event.preventDefault();
            if (!token.trim() || connecting || busy) return;
            setError(undefined);
            setConnecting(true);
            void write(() =>
              request<{ projectId?: string | null }>(resource, { setupToken: token.trim() }),
            )
              .then((result) => {
                setToken("");
                setStatus({ state: "connected", projectId: result?.projectId });
              })
              .catch(setError)
              .finally(() => setConnecting(false));
          }}
        >
          <p id={formId + "-help"}>
            {status.state === "pending"
              ? "Setup hasn’t finished. Paste the same code to retry. If the last request timed out, check the connection first."
              : declaration.instructions}
          </p>
          <label className="label" htmlFor={formId}>
            One-time setup code
          </label>
          <input
            id={formId}
            type="password"
            autoComplete="off"
            maxLength={128}
            aria-describedby={formId + "-help"}
            placeholder="Paste your setup code"
            value={token}
            onChange={(event) => setToken(event.target.value)}
            disabled={connecting || busy}
            required
          />
          <div className="actions">
            <button
              type="submit"
              className="button primary"
              disabled={!token.trim() || connecting || checking || busy}
            >
              {connecting
                ? "Connecting…"
                : error || status.state === "pending"
                  ? "Retry connection"
                  : "Connect notifications"}
            </button>
            <button
              type="button"
              className="button"
              disabled={connecting || checking || busy}
              onClick={checkConnection}
            >
              Check connection
            </button>
          </div>
        </form>
      ) : (
        <button
          type="button"
          className="button"
          disabled={checking || busy}
          onClick={checkConnection}
        >
          Check connection
        </button>
      )}
      <Notice error={error} />
    </section>
  );
}
