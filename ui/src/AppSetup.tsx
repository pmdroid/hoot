import { useCallback, useEffect, useState, type ReactNode } from "react";
import { ApiError } from "./api";
import { CredentialInput } from "./CredentialForms";
import { OptionPicker } from "./OptionPicker";
import { Badge, Monogram, Notice, useDashboard } from "./shared";
import {
  CATEGORY_LABELS,
  MANIFEST_VERSION,
  action,
  appPath,
  dependents,
  encode,
  initialValues,
  safeLocation,
  serialize,
  source,
  unsupported,
  validate,
  visible,
  type AppsResponse,
  type AuthChoice,
  type Connection,
  type ConnectResponse,
  type Draft,
  type DynamicField,
  type OptionsResponse,
  type Pending,
  type PluginEntry,
  type SaveRequest,
  type SaveResponse,
  type SecretChange,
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
    request<AppsResponse>("apps", undefined, controller.signal)
      .then((data) => {
        if (data.manifest?.version !== MANIFEST_VERSION)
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

function status(connection?: Connection): [string, boolean] {
  if (!connection) return ["Set up", false];
  return connection.status === "connected" ? ["Connected", true] : ["Needs attention", false];
}

/** One card per reviewed plugin in the manifest. */
export function AppCards({ apps }: { apps: ReturnType<typeof useApps> }) {
  const { navigate, busy, settings } = useDashboard();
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
  const { manifest, connections } = apps.data;
  return manifest.plugins.map((entry) => {
    const problem = unsupported(entry);
    const connection = connections[entry.id];
    const [label, on] = status(connection);
    const pending = connection?.channels.filter((c) => c.access === "pending") ?? [];
    return (
      <section key={entry.id} className="panel pad" aria-label={entry.display_name}>
        <div className="between">
          <Monogram name={entry.display_name} />
          <Badge on={on && !problem}>{problem ? "Unavailable" : label}</Badge>
        </div>
        <h2>{entry.display_name}</h2>
        <p>
          {problem
            ? "This app needs a newer Hoot dashboard (" + problem + ")."
            : connection?.account || entry.summary}
        </p>
        <small>{CATEGORY_LABELS[entry.category] ?? CATEGORY_LABELS.other}</small>
        {!problem && settings.active && pending.length > 0 && (
          <small>Connected · Waiting for channel approval</small>
        )}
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
export function AppSetup({ id }: { id: string }) {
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
  const entry = apps.data!.manifest.plugins.find((p) => p.id === id);
  const problem = entry ? unsupported(entry) : "not installed";
  if (!entry || problem)
    return (
      <div className="stack">
        <Notice
          error={
            new ApiError(
              404,
              entry
                ? entry.display_name + " needs a newer Hoot dashboard (" + problem + ")."
                : "This app is not available in this Hoot workspace.",
            )
          }
        />
        <button className="button" onClick={() => navigate("apps")}>
          Back to Apps
        </button>
      </div>
    );
  return <SetupForm entry={entry} connection={apps.data!.connections[id]} />;
}

const domId = (field: string) => "app-field-" + field;

function SetupForm({ entry, connection }: { entry: PluginEntry; connection?: Connection }) {
  const { request, write, busy, navigate, signal, settings } = useDashboard();
  const [auth, setAuth] = useState<AuthChoice | undefined>(
    () => entry.auth.find((a) => a.id === connection?.auth) ?? entry.auth[0],
  );
  const [values, setValues] = useState<Draft>(() => initialValues(entry, connection));
  const [labels, setLabels] = useState(() => connection?.labels ?? {});
  // Write-only input lives only in this component. Navigation remounts the
  // page, so an unsaved secret never survives leaving it.
  const [pending, setPending] = useState<Pending>(() => ({
    secrets: {},
    cleared: [],
    credentials: connection ? undefined : {},
  }));
  const [draft, setDraft] = useState<string>();
  const [errors, setErrors] = useState<Record<string, string>>({});
  const [notice, setNotice] = useState<{ message?: string; error?: unknown }>({});
  const stored = connection?.stored ?? [];
  const editing = !!pending.credentials;
  const revision = entry.revision;
  const outdated = connection && connection.setup_revision !== revision;

  // Editing a field retires its error, and the summary once none remain.
  function forget(id: string) {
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

  async function test() {
    if (!auth || busy) return;
    const found = editing ? validate({ ...entry, sections: [] }, auth, {}, pending, stored) : {};
    if (showErrors(found)) return;
    setNotice({});
    try {
      const result = await write(async () =>
        request<TestResponse>(appPath(entry.id, "test"), {
          revision,
          auth: auth.id,
          credentials: await encodedCredentials(),
        }),
      );
      if (signal.aborted) return;
      setDraft(result.draft);
      setNotice({ message: result.message });
    } catch (error) {
      fail(error);
    }
  }

  async function connect(settingsRevision: number) {
    if (!auth) return;
    const result = await request<ConnectResponse>(appPath(entry.id, "connect"), {
      revision,
      settings_revision: settingsRevision,
      auth: auth.id,
    });
    const location = safeLocation(result.location);
    if (!location) throw new ApiError(502, "Hoot returned an invalid connection address.");
    window.location.assign(location);
  }

  async function save() {
    if (busy || !auth) return;
    if (showErrors(validate(entry, auth, values, pending, stored))) return;
    setNotice({});
    const redirect = !connection && auth.kind !== "apiKey" && !!action(entry, "connect");
    try {
      await write(async () => {
        const secrets: Record<string, SecretChange> = {};
        for (const name of pending.cleared) secrets[name] = { clear: true };
        for (const [name, value] of Object.entries(pending.secrets))
          secrets[name] = { replace: await encode(value) };
        const body: SaveRequest = {
          revision,
          settings_revision: connection?.settings_revision ?? null,
          auth: auth.id,
          values: serialize(entry, values, auth.id),
          credentials: await encodedCredentials(),
          secrets,
        };
        const result = await request<SaveResponse>(appPath(entry.id, "save"), body);
        if (redirect) await connect(result.connection.settings_revision);
        return result;
      });
      if (redirect || signal.aborted) return;
      navigate(
        ("app:" + entry.id) as `app:${string}`,
        entry.display_name +
          " settings saved. Channel access is unchanged. Approve it for each channel in Activation.",
      );
    } catch (error) {
      fail(error);
    }
  }

  async function reconnect() {
    if (busy || !connection) return;
    setNotice({});
    try {
      await write(() => connect(connection.settings_revision));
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
      await write(() =>
        request(appPath(entry.id, "disconnect"), {
          revision,
          settings_revision: connection.settings_revision,
        }),
      );
      if (!signal.aborted)
        navigate(
          ("app:" + entry.id) as `app:${string}`,
          entry.display_name + " disconnected. Its saved credentials and settings were deleted.",
        );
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
  const canLoad = !!connection || !!draft;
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
          <div className="between">
            <div className="row">
              <Monogram name={entry.display_name} />
              <div className="tight">
                <h2 id="app-connection">{entry.display_name}</h2>
                <small>{connection?.account || entry.summary}</small>
              </div>
            </div>
            <Badge on={on}>{badge}</Badge>
          </div>
          {connection?.problem && <Notice error={new ApiError(0, connection.problem)} />}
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
                      setPending((current) => ({ ...current, credentials: {} }));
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
          {auth && !editing && (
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
              {rotateAction && (
                <button type="button" className="link" disabled={busy} onClick={rotate}>
                  {rotateAction.label}
                </button>
              )}
            </div>
          )}
          <div className="actions">
            {testAction && auth && (
              <button type="button" className="button" disabled={busy} onClick={() => void test()}>
                {testAction.label}
              </button>
            )}
            {connection && connectAction && auth && auth.kind !== "apiKey" && (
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
        <Notice message={notice.message} error={notice.error} good={!!notice.message} />
        <div className="actions">
          <button type="submit" className="button primary" disabled={busy || !auth}>
            {connection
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
        <section className="panel pad stack" aria-labelledby="app-channels">
          <h2 id="app-channels">Channel access</h2>
          <p>
            Saving never shares {entry.display_name} with a channel. Everyone in an approved channel
            can ask about what this connection can read, so approve each channel in Activation.
          </p>
          <ChannelList connection={connection} />
          <button
            type="button"
            className="button"
            disabled={busy}
            onClick={() => navigate("activation")}
          >
            {settings.active ? "Review channel access" : "Review activation"}
          </button>
        </section>
      </aside>
    </div>
  );
}

function ChannelList({ connection }: { connection?: Connection }) {
  if (!connection?.channels.length) return <small>No channel can use this app yet.</small>;
  return (
    <ul className="tight plain">
      {connection.channels.map((channel) => (
        <li key={channel.id} className="between">
          <span>#{channel.name}</span>
          <Badge on={channel.access === "approved"}>
            {channel.access === "approved" ? "Approved" : "Waiting for review"}
          </Badge>
        </li>
      ))}
    </ul>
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
  const inputs: Record<string, string> = {};
  let missing: string | undefined;
  for (const [name, from] of Object.entries(field.inputs)) {
    const value = values[from];
    if (typeof value === "string" && value) inputs[name] = value;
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
          revision: entry.revision,
          field: field.id,
          inputs,
          query: query || undefined,
          cursor,
          draft,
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
