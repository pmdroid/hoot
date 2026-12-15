import { CredentialForms } from "./CredentialForms";
import { useEffect, useRef, useState, type FormEvent } from "react";
import { ModelPicker, mode, useModelPicker } from "./ModelPicker";
import { Guide, Notice, names, sourceName, useDashboard } from "./shared";
import type { Provider, Settings, Source } from "./types";

type Props = { provider: Provider };
type Test = { test_id: string; expires_in: number; tools?: boolean; source?: Source };
type Discovery = { choose: keyof Source; options: string[]; scope: Partial<Source> };
const labels = { org: "Organization", project: "Project", environment: "Environment" };

export function Connection({ provider }: Props) {
  return <ConnectionForm key={provider} provider={provider} />;
}

function ConnectionForm({ provider }: Props) {
  const { settings, signal, request, write, navigate, busy } = useDashboard();
  const ai = provider === "openrouter";
  const heading = names[provider];
  const dd = provider === "datadog";
  const extra = dd || provider === "linear";
  const appSecret = useRef<HTMLInputElement>(null);
  const [site, setSite] = useState(settings.datadog || "datadoghq.com");
  const target = dd ? site : "All accessible projects";
  const saved = settings[provider];
  const unshared =
    settings.channels?.every((c) => !c.active || c.pending_sources.includes(provider)) ??
    settings.pending_sources?.includes(provider);
  const staging = !ai && (!saved || unshared);
  const canAuthorize = provider === "linear" && settings.linear_oauth_available;
  const [oauth, setOauth] = useState(!!canAuthorize && (!saved || !!settings.linear_oauth));
  const [writes, setWrites] = useState(!!settings.linear_writes);
  const [replace, setReplace] = useState(
    !saved || (provider === "linear" && !!settings.linear_oauth),
  );
  const [allProjects, setAllProjects] = useState(
    provider === "sentry" && (!settings.sentry || settings.sentry.project === "*"),
  );
  const [discovery, setDiscovery] = useState<Discovery | null>(null);
  const [choice, setChoice] = useState("");
  function clearDiscovery() {
    setChoice("");
    setDiscovery(null);
  }
  const secret = useRef<HTMLInputElement>(null);
  const picker = useModelPicker(ai ? settings.openrouter?.model : undefined);
  const [pending, setPending] = useState<"test" | "save" | null>(null);
  const [proof, setProof] = useState<Test | null>(null);
  const [error, setError] = useState<unknown>(null);
  const [validation, setValidation] = useState("");
  const disabled = busy || !!pending || !!picker.catalog.loading;
  const selected = picker.catalog.selected;

  useEffect(() => {
    if (saved && replace) secret.current?.focus();
  }, [saved, replace]);

  // Keep the original key out of props, state, storage and navigation history.
  useEffect(() => {
    const input = secret.current;
    function clear() {
      if (input) input.value = "";
      if (appSecret.current) appSecret.current.value = "";
    }
    signal.addEventListener("abort", clear, { once: true });
    return () => {
      signal.removeEventListener("abort", clear);
      clear();
    };
  }, [signal]);

  useEffect(() => {
    if (!proof || pending === "save") return;
    const timer = window.setTimeout(() => {
      if (signal.aborted) return;
      reset();
      setValidation("This test expired. Test again before saving.");
    }, proof.expires_in * 1000);
    return () => window.clearTimeout(timer);
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Expire a test only when the proof, pending action or signal changes.
  }, [proof, pending, signal]);

  function clearNotices() {
    setError(null);
    setValidation("");
  }

  function toggleCredential() {
    if (secret.current) secret.current.value = "";
    if (appSecret.current) appSecret.current.value = "";
    clearDiscovery();
    setReplace(!replace);
    clearNotices();
    picker.reset();
    if (replace && ai) void picker.load();
  }

  function reset() {
    clearDiscovery();
    setProof(null);
    clearNotices();
    if (replace) {
      if (secret.current) secret.current.value = "";
      if (appSecret.current) appSecret.current.value = "";
      picker.reset();
    }
  }

  function loadCatalog() {
    if (disabled || proof || (replace && !secret.current?.reportValidity())) return;
    clearNotices();
    void picker.load(replace ? secret.current?.value : undefined, selected?.id);
  }

  async function test(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (disabled || proof) return;
    if (oauth) {
      clearNotices();
      setPending("test");
      try {
        const { url } = await request<{ url: string }>("linear/authorize", {
          revision: settings.revision,
          writes,
        });
        const destination = new URL(url);
        if (
          destination.origin !== "https://linear.app" ||
          destination.pathname !== "/oauth/authorize"
        )
          throw new Error("Invalid Linear authorization URL");
        if (!signal.aborted) location.assign(destination.href);
      } catch (e) {
        setError(e);
        setPending(null);
      }
      return;
    }
    if (replace && !secret.current?.reportValidity()) return;
    clearNotices();
    if (ai && !selected) {
      setValidation("Load the catalog and choose an available chat model before testing.");
      return;
    }

    picker.toggle(false);
    setPending("test");
    try {
      const result = await request<Test | Discovery>("settings/test", {
        revision: settings.revision,
        provider,
        ...(replace
          ? {
              key:
                dd || (provider === "linear" && appSecret.current?.value)
                  ? secret.current?.value + ":" + appSecret.current?.value
                  : secret.current?.value,
            }
          : {}),
        ...(ai
          ? { model: selected?.id }
          : dd
            ? { target }
            : allProjects
              ? { target: "all" }
              : discovery
                ? { ...discovery.scope, [discovery.choose]: choice }
                : {}),
      });
      if (signal.aborted) return;
      if ("choose" in result) {
        setDiscovery(result);
        setChoice("");
        return;
      }
      clearDiscovery();
      if (secret.current) secret.current.value = "";
      if (appSecret.current) appSecret.current.value = "";
      setProof(result);
    } catch (failure) {
      if (!signal.aborted) setError(failure);
    } finally {
      if (!signal.aborted) setPending(null);
    }
  }

  async function disconnect() {
    if (
      disabled ||
      !window.confirm(
        "Disconnect " +
          heading +
          (unshared
            ? " and delete its saved credential?"
            : " and delete its saved credential? Hoot will pause until you activate it again."),
      )
    )
      return;
    try {
      const updated = await write(() =>
        request<Settings>("settings/disconnect", { provider, revision: settings.revision }),
      );
      if (!signal.aborted)
        navigate(
          "apps",
          heading +
            (updated.active
              ? " disconnected. Your channel is still active."
              : " disconnected. Hoot is paused."),
          updated,
        );
    } catch (failure) {
      if (!signal.aborted) setError(failure);
    }
  }

  async function save() {
    if (!proof || disabled) return;
    setPending("save");
    try {
      const updated = await write(() =>
        request<Settings>("settings/save", { test_id: proof.test_id }),
      );
      if (signal.aborted) return;
      const pause =
        settings.active && !updated.active ? " Hoot paused. Review activation to resume." : "";
      navigate("apps", heading + " saved." + pause, updated);
    } catch (failure) {
      if (signal.aborted) return;
      // The server consumes the proof even if its second provider check fails.
      reset();
      setPending(null);
      setError(failure);
    }
  }

  const selection =
    ai && selected
      ? selected.id + " · " + mode(!!proof?.tools)
      : extra
        ? target
        : proof?.source
          ? sourceName(proof.source)
          : "";
  const verified = replace ? "New credential verified" : "Saved credential verified";
  const note =
    pending === "test"
      ? "Checking " + heading + "…"
      : pending === "save"
        ? "Retesting and saving…"
        : proof
          ? verified +
            " for " +
            selection +
            ". Save within " +
            Math.ceil(proof.expires_in / 60) +
            " minutes."
          : "";

  return (
    <div className="grid wide">
      <section className="panel pad stack">
        <div className="between">
          <h2>Connection</h2>
          <button type="button" className="link" disabled={busy} onClick={() => navigate("apps")}>
            Back to apps
          </button>
        </div>
        <form className="stack" autoComplete="off" onSubmit={test}>
          <fieldset className="stack" disabled={disabled || !!proof}>
            {canAuthorize && (
              <>
                <label className="tight">
                  Authentication
                  <select
                    value={oauth ? "oauth" : "keys"}
                    onChange={(e) => {
                      setOauth(e.target.value === "oauth");
                      clearNotices();
                      if (secret.current) secret.current.value = "";
                      if (appSecret.current) appSecret.current.value = "";
                    }}
                  >
                    <option value="oauth">Linear app · OAuth</option>
                    <option value="keys">API keys</option>
                  </select>
                </label>
                {oauth && (
                  <>
                    <small>
                      Authorize the shared Linear app for all projects and teams it can access.
                      Review access in Apps after authorization.
                    </small>
                    <label>
                      <input
                        type="checkbox"
                        checked={writes}
                        onChange={(e) => setWrites(e.target.checked)}
                      />{" "}
                      Allow confirmed issue changes for all channel participants
                    </label>
                  </>
                )}
              </>
            )}
            {saved && !oauth && !(provider === "linear" && settings.linear_oauth) && (
              <div className="between">
                <strong>{replace ? "Replacement credential" : "Using saved credential"}</strong>
                <button type="button" className="link" onClick={toggleCredential}>
                  {replace ? "Use saved" : "Replace"}
                </button>
              </div>
            )}
            <label className="tight" hidden={!replace || oauth}>
              {ai || extra ? "API key" : "Integration token"}
              <input
                type="password"
                ref={secret}
                disabled={!replace || oauth}
                required
                autoComplete="off"
                maxLength={8192}
                pattern="[!-~]+"
                spellCheck={false}
                placeholder={
                  proof
                    ? "Verified for this connection"
                    : "Paste a dedicated " + heading + " credential"
                }
                onInput={() => {
                  clearDiscovery();
                  picker.reset();
                  clearNotices();
                }}
                onKeyDown={(event) => {
                  if (ai && event.key === "Enter") {
                    event.preventDefault();
                    loadCatalog();
                  }
                }}
              />
              <small>Encrypted in PostgreSQL. Saved values cannot be viewed.</small>
            </label>
            {extra && replace && !oauth && (
              <label className="tight">
                {dd ? "Application key" : "Optional separate Linear write key"}
                <input
                  type="password"
                  ref={appSecret}
                  required={dd}
                  autoComplete="off"
                  pattern="[A-Za-z0-9_]+"
                  placeholder={dd ? "Service account application key" : "Leave blank for read only"}
                />
              </label>
            )}
            {extra ? (
              <div className="stack">
                {dd && (
                  <label className="tight">
                    Datadog site
                    <select value={site} onChange={(e) => setSite(e.target.value)}>
                      {[
                        "datadoghq.com",
                        "datadoghq.eu",
                        "us3.datadoghq.com",
                        "us5.datadoghq.com",
                        "ap1.datadoghq.com",
                        "ap2.datadoghq.com",
                      ].map((v) => (
                        <option key={v}>{v}</option>
                      ))}
                    </select>
                  </label>
                )}
              </div>
            ) : ai ? (
              <ModelPicker picker={picker} reload={loadCatalog} />
            ) : (
              <div className="stack">
                <label className="tight">
                  Sentry access
                  <select
                    value={allProjects ? "all" : "one"}
                    onChange={(e) => {
                      setAllProjects(e.target.value === "all");
                      clearDiscovery();
                      clearNotices();
                    }}
                  >
                    <option value="all">All accessible projects</option>
                    <option value="one">One project and environment</option>
                  </select>
                </label>
                {allProjects && (
                  <small>
                    Hoot can discover all current and future projects and environments accessible to
                    this token. Use a tool-capable model. Testing checks project visibility. Event
                    permissions are checked when reading data.
                  </small>
                )}
                {!allProjects && !proof && !discovery && (
                  <small>
                    Test the token to discover accessible Sentry projects and environments. Hoot
                    will ask you to choose only if there are multiple matches.
                  </small>
                )}
                {discovery && (
                  <>
                    {discovery.scope.org && (
                      <code>
                        {[discovery.scope.org, discovery.scope.project].filter(Boolean).join(" / ")}
                      </code>
                    )}
                    <label className="tight">
                      {labels[discovery.choose]}
                      <select
                        required
                        value={choice}
                        onChange={(e) => {
                          setChoice(e.target.value);
                          clearNotices();
                        }}
                      >
                        <option value="">Choose {labels[discovery.choose].toLowerCase()}</option>
                        {discovery.options.map((value) => (
                          <option key={value} value={value}>
                            {value}
                          </option>
                        ))}
                      </select>
                    </label>
                    <button
                      type="button"
                      className="link"
                      onClick={() => {
                        clearDiscovery();
                        clearNotices();
                      }}
                    >
                      Start over
                    </button>
                  </>
                )}
              </div>
            )}
          </fieldset>
          {settings.active && (
            <small>
              {ai
                ? "A model change applies to new questions. Replacing the API key pauses Hoot until you activate it again."
                : staging
                  ? "Your channel stays active. After saving, choose whether to share this source in Apps."
                  : "Saving a token or source pauses Hoot until you review the channel and activate it again."}
            </small>
          )}
          {validation && (
            <div className="notice error" role="alert">
              {validation}
            </div>
          )}
          <Notice error={error} message={note} good={!!proof && !pending} />
          {proof ? (
            <div className="actions">
              <button type="button" className="button" onClick={reset} disabled={disabled}>
                Change
              </button>
              <button type="button" className="button primary" onClick={save} disabled={disabled}>
                {ai ? "Save model" : "Save connection"}
              </button>
            </div>
          ) : (
            <button type="submit" className="button primary" disabled={disabled}>
              {oauth
                ? settings.linear_oauth
                  ? "Reconnect with Linear"
                  : "Connect with Linear"
                : ai
                  ? "Test model →"
                  : "Test connection →"}
            </button>
          )}
        </form>
        {!proof && <CredentialForms provider={provider} />}
        {!ai && saved && !proof && (
          <button type="button" className="link" disabled={disabled} onClick={disconnect}>
            Disconnect {heading}
          </button>
        )}
      </section>
      <Details provider={provider} />
    </div>
  );
}

function Details({ provider }: Props) {
  const {
    settings: { openrouter, sentry },
  } = useDashboard();
  const ai = provider === "openrouter";
  const { settings } = useDashboard();
  if (provider === "datadog" || provider === "linear") {
    const linear = provider === "linear";
    return (
      <section className="panel pad stack">
        <h2>Shared access</h2>
        {settings[provider] && (
          <div className="selection tight">
            <strong>Currently saved</strong>
            <code>{settings[provider]}</code>
            {linear && (
              <small>
                {settings.linear_oauth ? "Linear app · OAuth" : "API keys"} ·{" "}
                {settings.linear_writes ? "Confirmed writes" : "Read only"}
              </small>
            )}
          </div>
        )}
        <p>
          {linear
            ? "Hoot can discover all projects and teams visible to the connected Linear account, including issues without a project."
            : "Hoot can query monitors, logs, metrics and traces available to this service account."}
        </p>
        <p>
          {linear
            ? "Read access is sufficient for investigation. Enabling writes lets every eligible participant confirm changes."
            : "Use a read-only service account."}{" "}
          Everyone who can read the channel can see the answers.
        </p>
        <strong>Try in Slack</strong>
        <code>
          {linear
            ? "@Hoot which Linear projects can you access?"
            : "@Hoot are any Datadog monitors alerting?"}
        </code>
        <small>For a text-only model use {linear ? "@Hoot linear ENG-42" : "@Hoot datadog"}.</small>
        <Guide provider={provider} />
      </section>
    );
  }
  const saved = ai ? openrouter?.model : sentry && sourceName(sentry);
  const details = ai
    ? [
        ["Tool calls", "Hoot can read from the apps approved for this channel."],
        [
          "Text only",
          "Use @Hoot sentry 30m, @Hoot linear ENG-42 or @Hoot datadog. The model only sees the approved fields.",
        ],
        [
          "One saved model",
          "Hoot does not switch models automatically. Refresh the catalog and test a new choice if the route is unavailable.",
        ],
      ]
    : [
        [
          "Read only",
          "Use a service account with org:read, project:read and event:read. Limit access to the intended project.",
        ],
        [
          "Shared answers",
          "Share only projects and environments suitable for everyone in the channel.",
        ],
        [
          "Issue summaries",
          "Hoot reads issue IDs, approved titles, counts and times. Raw events and stack traces stay in Sentry.",
        ],
      ];
  return (
    <section className="panel pad stack">
      <h2>{ai ? "Model behavior" : "Connection details"}</h2>
      {saved && (
        <div className="selection tight">
          <strong>Currently saved</strong>
          <code>{saved}</code>
          {ai && openrouter && <small>{mode(openrouter.tools)}</small>}
        </div>
      )}
      {details.map(([label, body]) => (
        <div className="tight" key={label}>
          <strong>{label}</strong>
          <p>{body}</p>
        </div>
      ))}
      {ai && <small>Testing uses synthetic prompts. OpenRouter may charge for test calls.</small>}
      <small>A failed test leaves the saved connection unchanged.</small>
      <Guide provider={provider} />
    </section>
  );
}
