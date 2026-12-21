import { McpToolCatalog } from "./McpToolCatalog";
import { McpSkillsReview } from "./McpSkillsReview";
import { AppDetailsDialog } from "./AppDetailsDialog";
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { RegistrationDetails } from "./RegistrationDetails";
import { ApiError } from "./api";
import { CredentialInput } from "./CredentialForms";
import { OptionPicker } from "./OptionPicker";
import { NotificationSetup } from "./NotificationSetup";
import { Badge, PluginMark, Notice, useDashboard } from "./shared";
import {
  CATEGORY_LABELS,
  MANIFEST_VERSION,
  action,
  appPath,
  connectionOf,
  dependents,
  encode,
  initialValues,
  notificationOnly,
  safeLocation,
  serialize,
  source,
  unsupported,
  validate,
  visible,
  type AppsResponse,
  type AppState,
  type AuthChoice,
  type Connection,
  type ConnectResponse,
  type Draft,
  type DynamicField,
  type OptionsResponse,
  type Pending,
  type PluginEntry,
  type PrivateChange,
  type SaveRequest,
  type SetupField,
  type TestResponse,
} from "./setup";

type Loaded = { data?: AppsResponse; error?: unknown };

/** Loads the Apps manifest and connection state the server allows this admin to see. */
export function useApps() {
  const { request } = useDashboard();
  const [state, setState] = useState<Loaded>({});
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    const controller = new AbortController();
    request<AppsResponse>("apps/setup", undefined, controller.signal)
      .then((data) => {
        if (data.version !== MANIFEST_VERSION || !Array.isArray(data.plugins))
          throw new ApiError(
            500,
            "Hoot sent Apps metadata in a version this dashboard cannot read. Update Hoot, then reload.",
          );
        setState({ data });
      })
      .catch((error) => {
        if (!controller.signal.aborted) setState({ error });
      });
    return () => controller.abort();
  }, [request, attempt]);
  const retry = () => {
    setState({});
    setAttempt((n) => n + 1);
  };
  return { ...state, retry, loading: !state.data && !state.error };
}

function Details({ state }: { state: AppState }) {
  return (
    <>
      {state.account && (
        <p>
          Connected account · <strong>{state.account}</strong>
        </p>
      )}
      {state.problem && <p role="alert">{state.problem}</p>}
      {state.channels?.map((c) => (
        <small key={c.name}>
          #{c.name} · {c.approved ? "Approved" : "Pending review"}
          {!c.active ? " · Paused" : ""}
        </small>
      ))}
    </>
  );
}

function status(connection?: Connection): [string, boolean] {
  if (!connection) return ["Set up", false];
  return connection.needs_review ? ["Needs attention", false] : ["Connected", true];
}

export function AppCards({ apps }: { apps: ReturnType<typeof useApps> }) {
  const { navigate, busy } = useDashboard();
  if (apps.error)
    return (
      <div className="stack">
        <Notice error={apps.error} />
        <button className="button" onClick={apps.retry}>
          Retry loading apps
        </button>
      </div>
    );
  if (!apps.data) return <p role="status">Loading apps…</p>;
  return apps.data.plugins.map((state) => {
    const entry = state.setup;
    const problem = state.active ? unsupported(entry) : "not available on this Hoot server yet";
    const connection = connectionOf(state);
    const [label, on] = status(connection);
    return (
      <section key={entry.id} className="panel pad" aria-label={entry.display_name}>
        <div className="between">
          <PluginMark name={entry.display_name} icon={entry.icon} />
          <Badge on={on && !problem}>{problem ? "Unavailable" : label}</Badge>
        </div>
        <h2>{entry.display_name}</h2>
        <p>
          {!state.active
            ? entry.summary + " This Hoot server cannot connect it yet."
            : problem
              ? "This app needs a newer Hoot dashboard (" + problem + ")."
              : entry.summary}
        </p>
        <Details state={state} />
        {state.channels?.some((c) => !c.approved) && (
          <button className="button" disabled={busy} onClick={() => navigate("activation")}>
            Review channel access
          </button>
        )}
        {state.connected !== undefined && (
          <a
            className="guide-link"
            target="_blank"
            rel="noopener noreferrer"
            href={"/docs/" + entry.id}
          >
            {entry.display_name} setup guide
          </a>
        )}
        <small>{CATEGORY_LABELS[entry.category] ?? CATEGORY_LABELS.other}</small>
        {!problem && (
          <button
            className="button"
            disabled={busy}
            onClick={() => navigate(("app:" + entry.id) as `app:${string}`)}
          >
            {connection ? "Manage" : (action(entry, "connect")?.label ?? "Set up")}
          </button>
        )}
      </section>
    );
  });
}

/** The generated setup screen for one plugin, addressed as `/?app=<id>`. */
export function AppSetup({ id, compact = false }: { id: string; compact?: boolean }) {
  const apps = useApps();
  const { navigate } = useDashboard();
  if (apps.loading) return <p role="status">Loading app settings…</p>;
  if (apps.error)
    return (
      <div className="stack">
        <Notice error={apps.error} />
        <div className="actions">
          <button className="button primary" onClick={apps.retry}>
            Retry
          </button>
          <button className="button" onClick={() => navigate("apps")}>
            Back to Apps
          </button>
        </div>
      </div>
    );
  const state = apps.data!.plugins.find((p) => p.setup.id === id);
  const entry = state?.setup;
  const problem = !state
    ? "not installed"
    : state.active
      ? unsupported(state.setup)
      : "not available on this Hoot server yet";
  if (!entry || problem)
    return (
      <div className="stack">
        <Notice
          error={
            new ApiError(
              404,
              !entry
                ? "This app is not available in this Hoot workspace."
                : !state.active
                  ? entry.display_name + " is " + problem + "."
                  : entry.display_name + " needs a newer Hoot dashboard (" + problem + ").",
            )
          }
        />
        <button className="button" onClick={() => navigate("apps")}>
          Back to Apps
        </button>
      </div>
    );
  const connection = connectionOf(state!);
  return (
    <div className="stack">
      {entry.notification_setup && (
        <NotificationSetup plugin={entry.id} declaration={entry.notification_setup} />
      )}
      {(!entry.notification_setup || entry.auth.length > 0 || entry.sections.length > 0) && (
        <SetupForm state={state!} entry={entry} connection={connection} compact={compact} />
      )}
      {state?.mcp_tool_preview && connection && !connection.needs_review && (
        <McpToolCatalog
          key={entry.id + entry.revision + connection.revision}
          plugin={entry.id}
          revision={entry.revision}
        />
      )}
      {state?.mcp_skill_preview && connectionOf(state) && !state.needs_review && (
        <McpSkillsReview
          key={entry.id + entry.revision}
          plugin={entry.id}
          revision={entry.revision}
        />
      )}
    </div>
  );
}

const domId = (field: string) => "app-field-" + field;

function SetupForm({
  state,
  entry,
  connection,
  compact,
}: {
  state: AppState;
  entry: PluginEntry;
  connection?: Connection;
  compact: boolean;
}) {
  const { request, write, busy, navigate, signal, settings } = useDashboard();
  // Display labels of options picked in this view. Saved values show as stored.
  const [auth, setAuth] = useState<AuthChoice | undefined>(
    () => entry.auth.find((a) => a.id === connection?.auth) ?? entry.auth[0],
  );
  const shared = state.connected !== undefined;
  const config = state.forms?.find((f) => f.id === auth?.id);
  const configured = !!config && config.source !== "none";
  const [values, setValues] = useState<Draft>(() => initialValues(entry, connection));
  const [labels, setLabels] = useState<Record<string, Record<string, string>>>({});
  // Write-only input lives only in this component. Navigation remounts the
  // page, so an unsaved secret never survives leaving it.
  const [pending, setPending] = useState<Pending>(() => ({
    secrets: {},
    cleared: [],
    credentials: connection || configured || auth?.oauth ? undefined : {},
  }));
  const [draft, setDraft] = useState<string>();
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState<{
    message?: string;
    error?: unknown;
    authorizationUrls?: URL[];
    repositories?: string[];
    possiblyMore?: boolean;
  }>({});
  const stored = [
    ...(connection?.stored ?? []),
    ...(configured ? config.fields.map((f) => f.name) : []),
  ];
  const editing = !!pending.credentials;
  const revision = entry.revision;
  const outdated = connection?.needs_review;

  // Editing a field retires its error, and the summary once none remain.
  function forget(id: string) {
    if (notice.authorizationUrls) setNotice({});
    setErrors((current) => {
      if (!(id in current)) return current;
      const { [id]: _, ...rest } = current;
      if (!Object.keys(rest).length) setNotice({});
      return rest;
    });
  }

  function fail(error: unknown) {
    if (signal.aborted) return;
    if (error instanceof ApiError && error.field) setErrors({ [error.field]: error.message });
    setNotice({ error });
  }

  function change(
    field: string,
    value: Draft[string] | undefined,
    nextLabels?: Record<string, string>,
  ) {
    const cleared = dependents(entry, field);
    setValues((current) => {
      const next = { ...current };
      if (value === undefined) delete next[field];
      else next[field] = value;
      for (const id of cleared) delete next[id];
      return next;
    });
    setLabels((current) => {
      const next = { ...current };
      if (nextLabels) next[field] = nextLabels;
      for (const id of cleared) delete next[id];
      return next;
    });
    forget(field);
  }

  function credential(name: string, value: string | File | undefined) {
    setDraft(undefined);
    if (shared && !connection) {
      const dynamic = entry.sections
        .flatMap((s) => s.fields)
        .filter((f) => f.kind === "dynamicSelect" && !f.host);
      setValues((current) => {
        const next = { ...current };
        for (const f of dynamic) delete next[f.id];
        return next;
      });
      setLabels({});
    }
    setPending((current) => {
      const credentials = { ...current.credentials };
      if (value === undefined) delete credentials[name];
      else credentials[name] = value;
      return { ...current, credentials };
    });
    forget(name);
  }

  function secret(name: string, value: string | File | undefined) {
    setPending((current) => {
      const secrets = { ...current.secrets };
      if (value === undefined || value === "") delete secrets[name];
      else secrets[name] = value;
      return { ...current, secrets, cleared: current.cleared.filter((c) => c !== name) };
    });
    forget(name);
  }

  function showErrors(found: Record<string, string>) {
    setErrors(found);
    const first = Object.keys(found)[0];
    if (!first) return false;
    setNotice({ error: new ApiError(400, "Check the highlighted fields.") });
    const target =
      document.getElementById(domId(first)) ?? document.getElementById("app-credential-" + first);
    target?.focus();
    return true;
  }

  async function encodedCredentials() {
    if (!pending.credentials || !auth) return undefined;
    const out: Record<string, string> = {};
    for (const input of auth.fields)
      out[input.name] = await encode(pending.credentials[input.name]);
    return out;
  }

  async function privateChanges() {
    const changes: Record<string, PrivateChange> = {};
    for (const name of pending.cleared) changes[name] = { action: "clear" };
    for (const [name, value] of Object.entries(pending.secrets))
      changes[name] = {
        action: "replace",
        value: await encode(value),
        ...(typeof value === "string" ? {} : { name: value.name }),
      };
    return changes;
  }
  async function verifyIssuer() {
    setNotice({});
    try {
      await write(() => request(appPath(entry.id, "verify-issuer"), { schema_revision: revision }));
      if (!signal.aborted)
        setNotice({ message: "Issuer metadata matches the reviewed registration endpoint." });
    } catch (error) {
      fail(error);
    }
  }

  async function test() {
    if (!auth || busy) return;
    const found = editing ? validate({ ...entry, sections: [] }, auth, {}, pending, stored) : {};
    if (showErrors(found)) return;
    setNotice({});
    try {
      const result = await write(async () =>
        request<TestResponse>(appPath(entry.id, "test"), {
          schema_revision: revision,
          auth: auth.id,
          fields: await encodedCredentials(),
          ...(shared
            ? { values: serialize(entry, values, auth.id), private: await privateChanges() }
            : {}),
        }),
      );
      if (signal.aborted) return;
      if (result.ok === false) {
        setDraft(undefined);
        const authorizationUrls = result.authorization_urls.map((raw) => {
          const url = new URL(raw);
          if (url.protocol !== "https:" || url.username || url.password || url.href !== raw) {
            throw new Error("Invalid authorization URL");
          }
          return url;
        });
        setNotice({ authorizationUrls });
        return;
      }
      setDraft(result.candidate);
      setNotice({
        repositories: result.repositories,
        possiblyMore: result.possibly_more,
        message: result.candidate
          ? "Connection works. Save within " +
            Math.max(1, Math.floor((result.expires_in ?? 300) / 60)) +
            " minutes to keep these credentials."
          : "Connection works.",
      });
    } catch (error) {
      fail(error);
    }
  }

  async function connect(settingsRevision: number) {
    if (!auth) return;
    const result = await request<ConnectResponse>(appPath(entry.id, "connect"), {
      revision: settingsRevision,
      ...(auth.oauth ? { callback: state.callback, reviewed_client: editing } : {}),
      schema_revision: revision,
      auth: auth.id,
      ...(shared
        ? { values: serialize(entry, values, auth.id), fields: await encodedCredentials() }
        : {}),
    });
    const location = safeLocation(result.location);
    if (!location) throw new ApiError(502, "Hoot returned an invalid connection address.");
    window.location.assign(location);
  }

  async function save() {
    if (busy || !auth) return;
    if (showErrors(validate(entry, auth, values, pending, stored))) return;
    setNotice({});
    if (
      auth.oauth &&
      editing &&
      !window.confirm(
        "Have you verified this public client and callback with the issuer? Continuing replaces any saved client, removes its OAuth grant and requires new channel approvals.",
      )
    )
      return;
    const redirect = auth.kind !== "apiKey" && !!action(entry, "connect");
    try {
      const updated = await write(async () => {
        if (redirect) return connect(state.settings.revision);
        const changes = await privateChanges();
        const body: SaveRequest = {
          revision: state.settings.revision,
          schema_revision: revision,
          auth: auth.id,
          values: serialize(entry, values, auth.id),
        };
        if (Object.keys(changes).length) body.private = changes;
        // A passed test already holds the credentials; send them only once.
        if (draft) body.candidate = draft;
        else if (pending.credentials)
          body.credentials = { action: "replace", fields: (await encodedCredentials())! };
        await request<AppState>(appPath(entry.id, "save"), body);
        return request<typeof settings>("settings");
      });
      if (redirect || signal.aborted) return;
      navigate(
        ("app:" + entry.id) as `app:${string}`,
        entry.display_name + " settings saved. Review channel access in Activation.",
        updated || undefined,
      );
    } catch (error) {
      fail(error);
    }
  }

  async function reconnect() {
    if (busy || !connection || showErrors(validate(entry, auth, values, pending, stored))) return;
    setNotice({});
    try {
      await write(() => connect(connection.revision));
    } catch (error) {
      fail(error);
    }
  }

  async function disconnect() {
    const confirm = action(entry, "disconnect");
    if (busy || !connection || !confirm) return;
    if (!window.confirm(confirm.confirm ?? confirm.label + "?")) return;
    setNotice({});
    try {
      const updated = await write(async () => {
        await request(appPath(entry.id, "disconnect"), { revision: connection.revision });
        return request<typeof settings>("settings");
      });
      if (!signal.aborted)
        navigate(
          ("app:" + entry.id) as `app:${string}`,
          entry.display_name + " disconnected. Review activation before resuming channel access.",
          updated,
        );
    } catch (error) {
      fail(error);
    }
  }

  async function removeClient() {
    if (!config || busy || !window.confirm("Delete saved " + config.label + " credentials?"))
      return;
    try {
      const updated = await write(() =>
        request<typeof settings>("settings/credentials", {
          id: config.id,
          revision: state.settings.revision,
          fields: {},
        }),
      );
      navigate(`app:${entry.id}`, config.label + " credentials deleted.", updated);
    } catch (error) {
      fail(error);
    }
  }

  function rotate() {
    const rotation = action(entry, "rotate");
    if (busy || (rotation?.confirm && !window.confirm(rotation.confirm))) return;
    setDraft(undefined);
    setPending((current) => ({ ...current, credentials: {} }));
  }

  const testAction = action(entry, "test");
  const connectAction = action(entry, "connect");
  const rotateAction = action(entry, "rotate");
  const disconnectAction = action(entry, "disconnect");
  const canLoad = (!!connection && !editing) || !!draft;
  const [badge, on] = status(connection);

  return (
    <div className="grid wide">
      <form
        className="stack"
        noValidate
        autoComplete="off"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <section className="panel pad stack" aria-labelledby="app-connection">
          {compact ? (
            <h4 id="app-connection">
              {entry.notification_setup?.action_credentials_label ?? "Sign-in settings"}
            </h4>
          ) : (
            <div className="between">
              <div className="row">
                <PluginMark name={entry.display_name} icon={entry.icon} />
                <div className="tight">
                  <h2 id="app-connection">{entry.display_name}</h2>
                  <small>{entry.summary}</small>
                </div>
              </div>
              <Badge on={on}>{badge}</Badge>
            </div>
          )}
          <Details state={compact ? { ...state, channels: undefined } : state} />
          {entry.notification_setup && (
            <p>These credentials are separate from notification setup.</p>
          )}
          {auth?.oauth && (
            <>
              {connection && !editing ? (
                <AppDetailsDialog title="Sign-in technical details">
                  <RegistrationDetails review={auth.oauth} callback={state.callback} />
                </AppDetailsDialog>
              ) : (
                <RegistrationDetails review={auth.oauth} callback={state.callback} />
              )}
              <small>
                {editing
                  ? "Check the issuer for an existing public client with this callback before creating another."
                  : "Connect uses the saved client or registers a public client with this callback. Channel access requires separate approval."}
              </small>
              <button
                type="button"
                className="link"
                disabled={busy}
                onClick={() => {
                  setPending((current) => ({ ...current, credentials: editing ? undefined : {} }));
                  setErrors({});
                  setNotice({});
                }}
              >
                {editing ? "Use saved or automatic setup" : "Use manual setup"}
              </button>
              {auth.oauth.registration.source === "metadata" && (
                <button
                  type="button"
                  className="button"
                  disabled={busy}
                  onClick={() => void verifyIssuer()}
                >
                  Verify issuer metadata
                </button>
              )}
            </>
          )}
          {config &&
            (connection && !editing ? (
              <AppDetailsDialog title="App callback">
                <small>Callback URL · {config.callback}</small>
              </AppDetailsDialog>
            ) : (
              <small>Callback URL · {config.callback}</small>
            ))}
          {config?.source === "environment" && <small>Using server credentials</small>}
          {outdated && (
            <Notice message="This app's settings changed since they were saved. Review them and save again." />
          )}
          {entry.auth.length > 1 && (editing || !connection) && (
            <fieldset className="stack" disabled={busy}>
              <legend className="label">Connection method</legend>
              {entry.auth.map((choice) => (
                <label key={choice.id} className="choice">
                  <input
                    type="radio"
                    name="auth"
                    value={choice.id}
                    checked={auth?.id === choice.id}
                    onChange={() => {
                      setAuth(choice);
                      setDraft(undefined);
                      const savedForm = state.forms?.some(
                        (f) => f.id === choice.id && f.source !== "none",
                      );
                      setPending({
                        secrets: {},
                        cleared: [],
                        credentials: savedForm || choice.oauth ? undefined : {},
                      });
                      setErrors({});
                    }}
                  />
                  <span className="tight">
                    {choice.label}
                    {choice.description && <small>{choice.description}</small>}
                  </span>
                </label>
              ))}
            </fieldset>
          )}
          {auth && editing && (
            <fieldset className="stack" disabled={busy} aria-label={auth.label + " credentials"}>
              <small>
                Hoot encrypts credentials and never displays saved values.
                {connection && " Enter every field to replace the stored credentials."}
              </small>
              {auth.fields.map((input) => (
                <CredentialInput
                  key={auth.id + input.name}
                  id={"app-credential-" + input.name}
                  field={input}
                  error={errors[input.name]}
                  hint={
                    input.kind === "file"
                      ? (input.accept ?? "File") + " · up to " + input.max_bytes + " bytes"
                      : undefined
                  }
                  onChange={(value) => credential(input.name, value)}
                />
              ))}
            </fieldset>
          )}
          {auth && !editing && (!auth.oauth || connection) && (
            <div className="selection stack">
              <strong>{auth.label}</strong>
              {auth.fields.map((input) => (
                <div key={input.name} className="between">
                  <span>{input.label}</span>
                  <Badge on={stored.includes(input.name)}>
                    {stored.includes(input.name) ? "Stored ••••" : "Not stored"}
                  </Badge>
                </div>
              ))}
              {!connection && config?.source === "database" && (
                <button
                  type="button"
                  className="link"
                  disabled={busy}
                  onClick={() => void removeClient()}
                >
                  Delete saved credentials
                </button>
              )}
              {rotateAction && !auth.oauth && (
                <button type="button" className="link" disabled={busy} onClick={rotate}>
                  {rotateAction.label}
                </button>
              )}
            </div>
          )}
          <div className="actions">
            {testAction && auth && (auth.kind === "apiKey" || (connection && !editing)) && (
              <button type="button" className="button" disabled={busy} onClick={() => void test()}>
                {testAction.label}
              </button>
            )}
            {connection && !editing && connectAction && auth && auth.kind !== "apiKey" && (
              <button
                type="button"
                className="button"
                disabled={busy}
                onClick={() => void reconnect()}
              >
                {auth.kind === "githubApp" ? "Install or update App" : "Authorize again"}
              </button>
            )}
          </div>
        </section>
        {entry.sections.map((section) => {
          const fields = section.fields.filter((f) => visible(f, values, auth?.id));
          if (!fields.length) return null;
          return (
            <section
              key={section.id}
              className="panel pad stack"
              aria-labelledby={"app-section-" + section.id}
            >
              <div className="tight">
                <h2 id={"app-section-" + section.id}>{section.title}</h2>
                {section.description && <p>{section.description}</p>}
              </div>
              <fieldset className="stack" disabled={busy}>
                {fields.map((field) => (
                  <Field
                    key={field.id}
                    entry={entry}
                    field={field}
                    value={values[field.id]}
                    labels={labels[field.id] ?? {}}
                    error={errors[field.id]}
                    stored={stored.includes(field.id) && !pending.cleared.includes(field.id)}
                    cleared={pending.cleared.includes(field.id)}
                    values={values}
                    draft={draft}
                    autoSelect={shared}
                    canLoad={canLoad}
                    disabled={busy}
                    onChange={(value, nextLabels) => change(field.id, value, nextLabels)}
                    onSecret={(value) => secret(field.id, value)}
                    onClear={() =>
                      setPending((current) => ({
                        ...current,
                        secrets: Object.fromEntries(
                          Object.entries(current.secrets).filter(([k]) => k !== field.id),
                        ),
                        cleared: current.cleared.includes(field.id)
                          ? current.cleared.filter((c) => c !== field.id)
                          : [...current.cleared, field.id],
                      }))
                    }
                  />
                ))}
              </fieldset>
            </section>
          );
        })}
        {notice.authorizationUrls && (
          <section role="status" style={{ overflowWrap: "anywhere" }}>
            <strong>Additional authorization required</strong>
            <p>
              Check the destination before continuing. Access may be shared with everyone using this
              connection.
            </p>
            {notice.authorizationUrls.map((url, i) => (
              <p key={i}>
                <strong>{url.origin}</strong>
                <br />
                <a
                  href={url.href}
                  target="_blank"
                  rel="noopener noreferrer"
                  referrerPolicy="no-referrer"
                >
                  {url.href}
                </a>
              </p>
            ))}
            <p>After signing in, select Test connection again.</p>
          </section>
        )}
        <Notice message={notice.message} error={notice.error} good={!!notice.message} />
        {notice.repositories && (
          <section className="panel pad stack" aria-label="Accessible repositories">
            <h2>Accessible repositories</h2>
            <ul>
              {notice.repositories.map((repository) => (
                <li key={repository}>{repository}</li>
              ))}
            </ul>
            {notice.possiblyMore && (
              <p>More repositories may be available in the connected account.</p>
            )}
          </section>
        )}
        <div className="actions">
          <button type="submit" className="button primary" disabled={busy || !auth}>
            {auth?.oauth
              ? "Connect"
              : connection
                ? "Save changes"
                : auth && auth.kind !== "apiKey" && connectAction
                  ? "Save and " + connectAction.label.toLowerCase()
                  : (connectAction?.label ?? "Save")}
          </button>
          <button type="button" className="button" disabled={busy} onClick={() => navigate("apps")}>
            Cancel
          </button>
          {connection && disconnectAction && (
            <button
              type="button"
              className="button danger"
              disabled={busy}
              onClick={() => void disconnect()}
            >
              {disconnectAction.label}
            </button>
          )}
        </div>
      </form>
      <aside className="stack">
        <section className="panel pad stack" aria-labelledby="app-guide">
          <h2 id="app-guide">Setup guide</h2>
          <ol className="guide">
            {entry.guide.map((step, index) => (
              <li key={index}>{step}</li>
            ))}
          </ol>
        </section>
        {!notificationOnly(entry) && (
          <section className="panel pad stack" aria-labelledby="app-channels">
            <h2 id="app-channels">Channel access</h2>
            <p>
              Saving never shares {entry.display_name} with a channel. Everyone in an approved
              channel can ask about what this connection can read, so approve each channel in
              Activation.
            </p>
            <button
              type="button"
              className="button"
              disabled={busy}
              onClick={() => navigate("activation")}
            >
              {settings.active ? "Review channel access" : "Review activation"}
            </button>
          </section>
        )}
      </aside>
    </div>
  );
}

type FieldProps = {
  entry: PluginEntry;
  field: SetupField;
  value: Draft[string] | undefined;
  values: Draft;
  labels: Record<string, string>;
  error?: string;
  stored: boolean;
  cleared: boolean;
  draft?: string;
  autoSelect: boolean;
  canLoad: boolean;
  disabled: boolean;
  onChange: (value: Draft[string] | undefined, labels?: Record<string, string>) => void;
  onSecret: (value: string | File | undefined) => void;
  onClear: () => void;
};

function Field(props: FieldProps) {
  const { field, value, error, onChange } = props;
  const id = domId(field.id);
  const helpId = field.help ? id + "-help" : undefined;
  const errorId = error ? id + "-error" : undefined;
  const describedBy = [helpId, errorId].filter(Boolean).join(" ") || undefined;
  const common = {
    id,
    "aria-invalid": error ? true : undefined,
    "aria-describedby": describedBy,
    "aria-required": field.required || undefined,
  };
  let control: ReactNode;
  switch (field.kind) {
    case "boolean":
      return (
        <div className="tight">
          <label className="toggle">
            <input
              {...common}
              type="checkbox"
              role="switch"
              checked={value === true}
              onChange={(e) => onChange(e.currentTarget.checked)}
            />
            <span>{field.label}</span>
          </label>
          <Help id={helpId} text={field.help} error={error} errorId={errorId} />
        </div>
      );
    case "text":
      control = field.multiline ? (
        <textarea
          {...common}
          value={typeof value === "string" ? value : ""}
          placeholder={field.placeholder}
          maxLength={field.max_length}
          onChange={(e) => onChange(e.currentTarget.value)}
        />
      ) : (
        <input
          {...common}
          type="text"
          value={typeof value === "string" ? value : ""}
          placeholder={field.placeholder}
          maxLength={field.max_length}
          spellCheck={false}
          onChange={(e) => onChange(e.currentTarget.value)}
        />
      );
      break;
    case "number":
      control = (
        <input
          {...common}
          type="number"
          inputMode={field.integer ? "numeric" : "decimal"}
          min={field.min}
          max={field.max}
          step={field.integer ? 1 : "any"}
          value={typeof value === "string" ? value : ""}
          onChange={(e) => onChange(e.currentTarget.value)}
        />
      );
      break;
    case "select":
      control = field.multiple ? (
        <div className="stack" role="group" aria-labelledby={id + "-label"}>
          {field.choices.map((choice) => {
            const chosen = Array.isArray(value) ? value : [];
            return (
              <label key={choice.value} className="choice">
                <input
                  type="checkbox"
                  checked={chosen.includes(choice.value)}
                  onChange={(e) =>
                    onChange(
                      e.currentTarget.checked
                        ? [...chosen, choice.value]
                        : chosen.filter((v) => v !== choice.value),
                    )
                  }
                />
                <span className="tight">
                  {choice.label}
                  {choice.help && <small>{choice.help}</small>}
                </span>
              </label>
            );
          })}
        </div>
      ) : (
        <select
          {...common}
          value={typeof value === "string" ? value : ""}
          onChange={(e) => onChange(e.currentTarget.value || undefined)}
        >
          {(!field.required || value === undefined) && <option value="">Not set</option>}
          {field.choices.map((choice) => (
            <option key={choice.value} value={choice.value}>
              {choice.label}
              {choice.help ? " · " + choice.help : ""}
            </option>
          ))}
        </select>
      );
      break;
    case "secret":
    case "file":
      control = (
        <>
          <input
            {...common}
            type={field.kind === "secret" ? "password" : "file"}
            accept={field.kind === "file" ? field.accept.join(",") : undefined}
            autoComplete={field.kind === "secret" ? "new-password" : "off"}
            spellCheck={false}
            disabled={props.cleared}
            onChange={(e) =>
              props.onSecret(
                field.kind === "file"
                  ? (e.currentTarget.files?.[0] ?? undefined)
                  : e.currentTarget.value,
              )
            }
          />
          <small>
            {props.cleared
              ? "The stored value will be deleted when you save."
              : props.stored
                ? "Stored ••••. Leave empty to keep it."
                : field.kind === "file"
                  ? field.accept.join(", ") + " · up to " + field.max_bytes + " bytes"
                  : "Not stored."}
          </small>
          {(props.stored || props.cleared) && !field.required && (
            <button type="button" className="link" onClick={props.onClear}>
              {props.cleared ? "Keep stored value" : "Delete stored value"}
            </button>
          )}
        </>
      );
      break;
    case "dynamicSelect":
      control = <Dynamic {...props} field={field} id={id} describedBy={describedBy} />;
      break;
  }
  const picker = field.kind === "dynamicSelect";
  return (
    <div className="tight">
      {picker || (field.kind === "select" && field.multiple) ? (
        <span className="label" id={id + "-label"}>
          {field.label}
          {field.required ? "" : " (optional)"}
        </span>
      ) : (
        <label className="label" htmlFor={id} id={id + "-label"}>
          {field.label}
          {field.required ? "" : " (optional)"}
        </label>
      )}
      {control}
      <Help id={helpId} text={field.help} error={error} errorId={errorId} />
    </div>
  );
}

function Help(props: { id?: string; text?: string; error?: string; errorId?: string }) {
  return (
    <>
      {props.text && <small id={props.id}>{props.text}</small>}
      {props.error && (
        <small className="field-error" id={props.errorId}>
          {props.error}
        </small>
      )}
    </>
  );
}

function Dynamic(props: FieldProps & { field: DynamicField; id: string; describedBy?: string }) {
  const { entry, field, values, draft, canLoad } = props;
  const { request } = useDashboard();
  // The host takes source inputs keyed by the id of the field that supplies them.
  const inputs: Record<string, string> = {};
  let missing: string | undefined;
  for (const from of Object.values(field.inputs)) {
    const value = values[from];
    if (typeof value === "string" && value) inputs[from] = value;
    else missing ??= from;
  }
  const missingLabel =
    missing && entry.sections.flatMap((s) => s.fields).find((f) => f.id === missing)?.label;
  const blocked = missingLabel
    ? "Choose " + missingLabel.toLowerCase() + " first"
    : !field.host && !canLoad
      ? "Test the connection to load options"
      : undefined;
  const signature = JSON.stringify([inputs, draft ?? null]);
  const searchable = field.host ? false : (source(entry, field.source)?.search ?? false);
  const load = useCallback(
    (query: string, cursor: string | undefined, signal: AbortSignal) =>
      request<OptionsResponse>(
        appPath(entry.id, "options"),
        {
          schema_revision: entry.revision,
          field: field.id,
          inputs: Object.keys(inputs).length ? inputs : undefined,
          query: query || undefined,
          cursor,
          candidate: draft,
        },
        signal,
      ),
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- `signature` covers inputs and draft.
    [request, entry.id, entry.revision, field.id, signature],
  );
  const value = Array.isArray(props.value)
    ? props.value
    : typeof props.value === "string"
      ? [props.value]
      : [];
  return (
    <OptionPicker
      autoSelect={props.autoSelect && !field.host}
      key={signature}
      id={props.id}
      label={field.label}
      describedBy={props.describedBy}
      invalid={!!props.error}
      multiple={field.multiple}
      searchable={searchable}
      value={value}
      labels={props.labels}
      blocked={blocked}
      disabled={props.disabled}
      load={load}
      onChange={(next, labels) => props.onChange(field.multiple ? next : next[0], labels)}
    />
  );
}
