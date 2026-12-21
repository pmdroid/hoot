import { useEffect, useRef, useState, type FormEvent } from "react";
import { StatusPill } from "./controls";
import { useDashboard } from "./shared";

const api = "apps/mcp-oauth-apps";
const fieldLimit = 2048;
export const nativeId = /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i;
export type OAuthApp = {
  id: string;
  revision: number;
  display_name: string;
  resource: string;
  redirect_uri: string;
};

export function httpsOAuthUrl(value: unknown, queries = false) {
  if (
    typeof value !== "string" ||
    !value.startsWith("https://") ||
    value.length > fieldLimit ||
    /[\s\\]/.test(value)
  )
    return undefined;
  try {
    const url = new URL(value);
    return !url.hostname ||
      url.username ||
      url.password ||
      url.port ||
      url.hash ||
      (!queries && url.search)
      ? undefined
      : value;
  } catch {
    return undefined;
  }
}

function appRecord(input: unknown): OAuthApp {
  if (!input || typeof input !== "object") throw new Error("Invalid OAuth app");
  const app = input as Partial<OAuthApp>;
  if (
    typeof app.id !== "string" ||
    !nativeId.test(app.id) ||
    typeof app.revision !== "number" ||
    !Number.isSafeInteger(app.revision) ||
    app.revision < 0 ||
    typeof app.display_name !== "string" ||
    !app.display_name.trim() ||
    app.display_name.length > 100 ||
    typeof app.resource !== "string" ||
    !httpsOAuthUrl(app.resource) ||
    typeof app.redirect_uri !== "string" ||
    !httpsOAuthUrl(app.redirect_uri)
  )
    throw new Error("Invalid OAuth app");
  return {
    id: app.id,
    revision: app.revision,
    display_name: app.display_name,
    resource: app.resource,
    redirect_uri: app.redirect_uri,
  };
}

function callbackUrl(template: unknown, id: string) {
  if (
    typeof template !== "string" ||
    !template.endsWith("/auth/mcp/{id}/callback") ||
    template.indexOf("{id}") !== template.lastIndexOf("{id}") ||
    !nativeId.test(id)
  )
    return undefined;
  return httpsOAuthUrl(template.replace("{id}", id));
}

type OAuthMeta = { redirect_uri_template: string; applications: OAuthApp[] };

export function useNativeMcpOAuth(enabled: boolean) {
  const { request } = useDashboard();
  const [data, setData] = useState<OAuthMeta>();
  useEffect(() => {
    if (!enabled) return;
    const abort = new AbortController();
    request<{ redirect_uri_template: unknown; applications: unknown[] }>(
      api,
      undefined,
      abort.signal,
    )
      .then((value) => {
        if (abort.signal.aborted) return;
        const template = value.redirect_uri_template;
        if (
          typeof template !== "string" ||
          !callbackUrl(template, "00000000-0000-4000-8000-000000000000")
        )
          return;
        setData({
          redirect_uri_template: template,
          applications: value.applications.map(appRecord),
        });
      })
      .catch(() => {
        if (!abort.signal.aborted) setData(undefined);
      });
    return () => abort.abort();
  }, [enabled, request]);
  return {
    data: enabled ? data : undefined,
    add: (app: OAuthApp) => {
      setData(
        (previous) => previous && { ...previous, applications: [...previous.applications, app] },
      );
    },
  };
}

export function McpOAuthApps({
  model,
  onBack,
  inline,
}: {
  model: ReturnType<typeof useNativeMcpOAuth>;
  onBack: () => void;
  inline?: { resource: string; onRegistered: (app: OAuthApp) => void };
}) {
  const { request, write, busy } = useDashboard();
  const [draft, setDraft] = useState<string>(() => (inline ? crypto.randomUUID() : ""));
  const [message, setMessage] = useState("");
  const [error, setError] = useState("");
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => heading.current?.focus(), [draft]);
  const config = model.data;
  const redirect = config && draft ? callbackUrl(config.redirect_uri_template, draft) : undefined;

  function save(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!draft || !redirect || busy) return;
    setError("");
    const form = new FormData(event.currentTarget);
    const read = (field: string) => String(form.get(field) ?? "").trim();
    const canonical = (field: string) => {
      const url = httpsOAuthUrl(read(field));
      return url ? new URL(url).href : undefined;
    };
    const display_name = read("display_name");
    const resource = canonical("resource");
    const issuer = canonical("issuer");
    const authorization_endpoint = canonical("authorization_endpoint");
    const token_endpoint = canonical("token_endpoint");
    const client_id = read("client_id");
    const scopes = read("scopes").split(/\s+/).filter(Boolean);
    if (
      !display_name ||
      !resource ||
      !issuer ||
      !authorization_endpoint ||
      !token_endpoint ||
      !client_id ||
      new Set(scopes).size !== scopes.length ||
      scopes.length > 24
    ) {
      setError("Enter valid HTTPS URLs, a public client ID, and unique space-separated scopes.");
      return;
    }
    void write(async () => {
      const output = await request<unknown>(api, {
        id: draft,
        display_name,
        resource,
        application: { issuer, authorization_endpoint, token_endpoint, client_id, scopes },
      });
      const app = appRecord(output);
      if (
        app.id !== draft ||
        new URL(app.resource).href !== new URL(resource).href ||
        app.redirect_uri !== redirect
      )
        throw new Error("The registration did not match the reviewed settings");
      model.add(app);
      if (inline) {
        inline.onRegistered(app);
        return;
      }
      setDraft("");
      setMessage(
        "OAuth app registered in Hoot. Choose it on a matching MCP server to authorize access.",
      );
    }).catch(() =>
      setError(
        "Hoot could not confirm the OAuth registration. Review the provider settings and reload before trying again.",
      ),
    );
  }

  return (
    <section className="stack mcp-oauth" aria-label="MCP OAuth applications">
      <button
        className="link mcp-back"
        type="button"
        onClick={() => {
          if (inline) onBack();
          else if (draft) {
            setDraft("");
            setError("");
          } else onBack();
        }}
        disabled={busy}
      >
        {inline ? "← Server settings" : draft ? "← OAuth apps" : "← MCP servers"}
      </button>
      <h3 ref={heading} tabIndex={-1}>
        {draft ? "Register OAuth app" : "MCP OAuth apps"}
      </h3>
      {message && <p role="status">{message}</p>}
      {!config ? (
        <p role="status">OAuth app registration is not available on this Hoot server.</p>
      ) : !draft || !redirect ? (
        <>
          <p>
            Register a public OAuth client for a specific MCP server URL. Registration does not sign
            in or enable tools.
          </p>
          {!config.applications.length && <p>No OAuth apps registered.</p>}
          {config.applications.map((app) => (
            <div className="between actions divider" key={app.id}>
              <div className="tight">
                <strong>{app.display_name}</strong>
                <small>{app.resource}</small>
              </div>
              <StatusPill>App registered</StatusPill>
            </div>
          ))}
          <button
            className="button primary"
            type="button"
            disabled={busy}
            onClick={() => {
              setDraft(crypto.randomUUID());
              setMessage("");
            }}
          >
            Register OAuth app
          </button>
        </>
      ) : (
        <form className="stack" onSubmit={save} onInput={() => error && setError("")}>
          <p>
            Add this redirect URI to your public client at the provider. Then enter the details
            below. No client secret is needed.
          </p>
          <label>
            Redirect URI{" "}
            <input value={redirect} readOnly onFocus={(event) => event.currentTarget.select()} />
          </label>
          <fieldset className="stack" disabled={busy}>
            <label>
              OAuth app name <input name="display_name" required maxLength={100} />
            </label>
            <label>
              MCP resource URL{" "}
              <input
                type="url"
                name="resource"
                required
                maxLength={fieldLimit}
                defaultValue={inline?.resource}
                readOnly={!!inline}
                placeholder="https://mcp.example.com/mcp"
              />
            </label>
            <label>
              Issuer URL <input type="url" name="issuer" required maxLength={fieldLimit} />
            </label>
            <label>
              Authorization endpoint{" "}
              <input type="url" name="authorization_endpoint" required maxLength={fieldLimit} />
            </label>
            <label>
              Token endpoint{" "}
              <input type="url" name="token_endpoint" required maxLength={fieldLimit} />
            </label>
            <label>
              Public client ID{" "}
              <input name="client_id" required autoComplete="off" maxLength={256} />
            </label>
            <label>
              Scopes <input name="scopes" maxLength={1024} placeholder="read:docs read:search" />
            </label>
            <p className="muted">
              Enter only the scopes the server needs. This connection has no refresh token and
              expires within one hour.
            </p>
            {error && <p role="alert">{error}</p>}
            <button className="button primary">Save OAuth app</button>
          </fieldset>
        </form>
      )}
    </section>
  );
}
