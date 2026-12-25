import { useEffect, useRef, useState, type FormEvent } from "react";
import { ImageModelSettings } from "./ImageModel";
import { ModelPicker, mode, useModelPicker } from "./ModelPicker";
import { Guide, Notice, names, useDashboard } from "./shared";
import type { Settings } from "./types";
type Test = { test_id: string; expires_in: number; tools?: boolean; smart?: boolean };
export function OpenRouter({ inSettings = false }: { inSettings?: boolean }) {
  const provider = "openrouter";
  const { settings, signal, request, write, navigate, busy } = useDashboard();
  const saved = settings.openrouter;
  const [replace, setReplace] = useState(!saved);
  const heading = names[provider];
  const secret = useRef<HTMLInputElement>(null);
  const picker = useModelPicker(settings.openrouter?.model);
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
    setReplace(!replace);
    clearNotices();
    picker.reset();
    if (replace) void picker.load();
  }

  function reset() {
    setProof(null);
    clearNotices();
    if (replace) {
      if (secret.current) secret.current.value = "";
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
    if (replace && !secret.current?.reportValidity()) return;
    clearNotices();
    if (!selected) {
      setValidation("Load the catalog and choose an available chat model before testing.");
      return;
    }

    picker.toggle(false);
    setPending("test");
    try {
      const result = await request<Test>("settings/test", {
        revision: settings.revision,
        provider,
        key: replace ? secret.current?.value : undefined,
        model: selected.id,
      });
      if (signal.aborted) return;
      if (secret.current) secret.current.value = "";
      setProof(result);
    } catch (failure) {
      if (!signal.aborted) setError(failure);
    } finally {
      if (!signal.aborted) setPending(null);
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
      navigate(inSettings ? "intelligence" : "apps", heading + " saved." + pause, updated);
    } catch (failure) {
      if (signal.aborted) return;
      // The server consumes the proof even if its second provider check fails.
      reset();
      setPending(null);
      setError(failure);
    }
  }

  const selection = selected ? selected.id + " · " + mode(!!proof?.tools) : "";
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
    <div className={inSettings ? "stack intelligence-settings" : "grid wide"}>
      <section className="panel pad stack">
        <div className="between">
          <h2>{inSettings ? "OpenRouter" : "Connection"}</h2>
          <button type="button" className="link" disabled={busy} onClick={() => navigate("apps")}>
            {inSettings ? "Manage connection" : "Back to apps"}
          </button>
        </div>
        {inSettings && saved && (
          <p>
            Currently saved: <code>{saved.model}</code>
          </p>
        )}
        <form className="stack" autoComplete="off" onSubmit={test}>
          <fieldset className="stack" disabled={disabled || !!proof}>
            {saved && (
              <div className="between">
                <strong>{replace ? "Replacement credential" : "Using saved credential"}</strong>
                <button type="button" className="link" onClick={toggleCredential}>
                  {replace ? "Use saved" : "Replace"}
                </button>
              </div>
            )}
            <label className="tight" hidden={!replace}>
              API key
              <input
                type="password"
                ref={secret}
                disabled={!replace}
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
                  picker.reset();
                  clearNotices();
                }}
                onKeyDown={(event) => {
                  if (event.key === "Enter") {
                    event.preventDefault();
                    loadCatalog();
                  }
                }}
              />
              <small>Encrypted in PostgreSQL. Saved values cannot be viewed.</small>
            </label>
            <ModelPicker picker={picker} reload={loadCatalog} />
          </fieldset>
          {settings.active && (
            <small>
              A model change applies to new questions. Replacing the API key pauses Hoot until you
              activate it again.
            </small>
          )}
          {validation && (
            <div className="notice error" role="alert">
              {validation}
            </div>
          )}
          <Notice error={error} message={note} good={!!proof && !pending} />
          {proof?.smart === false && (
            <div className="notice" role="alert">
              The Smart mode test failed. You can still save this model and use mentions, but Hoot
              may miss messages without a mention.
            </div>
          )}
          {proof ? (
            <div className="actions">
              <button type="button" className="button" onClick={reset} disabled={disabled}>
                Change
              </button>
              <button type="button" className="button primary" onClick={save} disabled={disabled}>
                Save model
              </button>
            </div>
          ) : (
            <button type="submit" className="button primary" disabled={disabled}>
              Test model →
            </button>
          )}
        </form>
      </section>
      {inSettings ? (
        <>
          <CouncilSettings />
          <ImplementerSettings />
          <ImageModelSettings />
        </>
      ) : (
        <Details />
      )}
    </div>
  );
}

function CouncilSettings() {
  const { settings, session, request, write, navigate, busy, reload } = useDashboard();
  const saved = settings.council;
  const primary = settings.openrouter?.model;
  const picker = useModelPicker(saved?.model ?? undefined);
  const [mode, setMode] = useState<"inherit" | "off" | "selected">(saved?.mode ?? "inherit");
  const [error, setError] = useState<unknown>();
  const model = picker.catalog.selected?.id ?? saved?.model;
  const enabled = mode === "selected";
  const dirty = mode !== saved?.mode || (enabled && model !== saved?.model);
  const valid = !enabled || !!model;

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!saved || !dirty || !valid || busy) return;
    setError(undefined);
    try {
      const updated = await write(() =>
        request<Settings>("settings/council", {
          revision: settings.revision,
          mode,
          ...(enabled ? { model } : {}),
        }),
      );
      navigate("intelligence", "Council settings saved.", updated);
    } catch (failure) {
      setError(failure);
    }
  }

  return (
    <section className="panel pad stack" aria-labelledby="council-heading">
      <h2 id="council-heading">Council</h2>
      <p>
        When someone asks for a review or a second opinion, Hoot asks three reviewers for feedback
        on its draft: one looks for mistakes, one checks the claims, one looks for a better way.
        Delegating to Paws always needs a review. Each review costs extra model requests.
      </p>
      <p>
        {saved?.effective_model ? (
          <>
            Currently using <code>{saved.effective_model}</code>.
          </>
        ) : (
          "Currently off."
        )}
      </p>
      {saved && (session.role === "owner" || session.role === "admin") && (
        <form className="stack" onSubmit={save}>
          <fieldset className="stack" disabled={busy}>
            <label>
              Council
              <select value={mode} onChange={(event) => setMode(event.target.value as typeof mode)}>
                <option value="inherit">On, use the default model</option>
                <option value="off">Off</option>
                <option value="selected" disabled={!primary}>
                  On, choose a model
                </option>
              </select>
            </label>
            {mode === "inherit" && (
              <small>The default is {saved.default_model ?? "your chat model"}.</small>
            )}
            {enabled && (
              <ModelPicker
                picker={picker}
                reload={() => void picker.load()}
                showPrimaryGuidance={false}
              />
            )}
            <button className="button primary" type="submit" disabled={!dirty || !valid}>
              Save council
            </button>
          </fieldset>
          <Notice error={error} message="" good={false} />
          {Boolean(error) && (
            <button type="button" className="link" onClick={() => void reload()}>
              Reload settings
            </button>
          )}
        </form>
      )}
    </section>
  );
}

function ImplementerSettings() {
  const { settings, session, request, write, navigate, busy, reload } = useDashboard();
  const saved = settings.implementer;
  const primary = settings.openrouter?.model;
  const picker = useModelPicker(saved?.model ?? undefined, undefined, true);
  const [mode, setMode] = useState<"inherit" | "selected">(saved?.mode ?? "inherit");
  const [error, setError] = useState<unknown>();
  const model = picker.catalog.selected?.id ?? saved?.model;
  const enabled = mode === "selected";
  const dirty = mode !== saved?.mode || (enabled && model !== saved?.model);
  const valid = !enabled || !!model;

  async function save(event: FormEvent) {
    event.preventDefault();
    if (!saved || !dirty || !valid || busy) return;
    setError(undefined);
    try {
      const updated = await write(() =>
        request<Settings>("settings/implementer", {
          revision: settings.revision,
          mode,
          ...(enabled ? { model } : {}),
        }),
      );
      navigate("intelligence", "Implementer model saved.", updated);
    } catch (failure) {
      setError(failure);
    }
  }

  return (
    <section className="panel pad stack" aria-labelledby="implementer-heading">
      <h2 id="implementer-heading">Implementer model</h2>
      <p>
        The model that background coding jobs use. It needs tool calls. A job keeps the model it
        started with, so a change here applies to jobs started afterwards.
      </p>
      <p>
        {saved?.effective_model ? (
          <>
            Currently using <code>{saved.effective_model}</code>.
          </>
        ) : (
          "No chat model is set up yet."
        )}
      </p>
      {saved && (session.role === "owner" || session.role === "admin") && (
        <form className="stack" onSubmit={save}>
          <fieldset className="stack" disabled={busy}>
            <label>
              Implementer model
              <select value={mode} onChange={(event) => setMode(event.target.value as typeof mode)}>
                <option value="inherit">Use the chat model</option>
                <option value="selected" disabled={!primary}>
                  Choose a model with tool calls
                </option>
              </select>
            </label>
            {enabled && (
              <ModelPicker
                picker={picker}
                reload={() => void picker.load()}
                showPrimaryGuidance={false}
              />
            )}
            <button className="button primary" type="submit" disabled={!dirty || !valid}>
              Save Implementer model
            </button>
          </fieldset>
          <Notice error={error} message="" good={false} />
          {Boolean(error) && (
            <button type="button" className="link" onClick={() => void reload()}>
              Reload settings
            </button>
          )}
        </form>
      )}
    </section>
  );
}

function Details() {
  const {
    settings: { openrouter },
  } = useDashboard();
  const saved = openrouter?.model;
  const details = [
    ["Tool calls", "Hoot can read from the apps approved for this channel."],
    [
      "Text only",
      "The model answers from the Slack thread and cannot request lookups from connected apps.",
    ],
    [
      "Primary model",
      "Hoot does not switch models automatically. Refresh the catalog and test another choice if its route is unavailable.",
    ],
  ];
  return (
    <section className="panel pad stack">
      <h2>Model behavior</h2>
      {saved && (
        <div className="selection tight">
          <strong>Currently saved</strong>
          <code>{saved}</code>
          {openrouter && <small>{mode(openrouter.tools)}</small>}
        </div>
      )}
      {details.map(([label, body]) => (
        <div className="tight" key={label}>
          <strong>{label}</strong>
          <p>{body}</p>
        </div>
      ))}
      <small>Testing uses synthetic prompts. OpenRouter may charge for test calls.</small>
      <small>A failed test leaves the saved connection unchanged.</small>
      <Guide provider="openrouter" />
    </section>
  );
}
