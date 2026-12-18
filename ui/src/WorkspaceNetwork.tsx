import { useEffect, useRef, useState } from "react";
import { ApiError, client } from "./api";

type Mode = "all" | "selected";
type Preview = {
  revision: number;
  added_origins?: string[];
  removed_origins?: string[];
  affected_channels?: Array<{ name?: string }>;
};
type Change = { revision: number; origins: string[] };

function modeFor(origins: string[]): Mode {
  return origins.length ? "selected" : "all";
}

function destination(origin: string) {
  return origin.replace(/^https:\/\//, "");
}

export function WorkspaceNetwork({
  csrf,
  revision,
  origins,
  available,
}: {
  csrf: string;
  revision: number;
  origins: string[];
  available: string[];
}) {
  const [saved, setSaved] = useState<Change>({ revision, origins });
  const [mode, setMode] = useState<Mode>(modeFor(origins));
  const [selection, setSelection] = useState(origins);
  const [editing, setEditing] = useState(false);
  const [review, setReview] = useState<{ change: Change; result: Preview }>();
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();
  const [notice, setNotice] = useState<string>();
  const active = useRef<AbortController | null>(null);
  useEffect(() => () => active.current?.abort(), []);
  const choices = [...new Set([...available, ...selection])].sort();
  const invalid =
    mode === "selected" &&
    (selection.length === 0 || selection.some((x) => !available.includes(x)));
  const proposed = (mode === "all" ? [] : [...selection]).sort();
  const dirty = proposed.join("\n") !== [...saved.origins].sort().join("\n");

  function open() {
    setMode(modeFor(saved.origins));
    setSelection(saved.origins);
    setReview(undefined);
    setError(undefined);
    setNotice(undefined);
    setEditing(true);
  }

  async function submit(commit: boolean) {
    if (active.current || invalid || !dirty || (commit && !review)) return;
    const controller = new AbortController();
    active.current = controller;
    setBusy(true);
    setError(undefined);
    try {
      const send = client(controller.signal, csrf);
      if (commit && review) {
        const result = await send<Preview>("workspace/network", review.change);
        setSaved({ origins: review.change.origins, revision: result.revision });
        setEditing(false);
        setReview(undefined);
        setNotice("Workspace network rules saved.");
      } else {
        const change = { revision: saved.revision, origins: proposed };
        const result = await send<Preview>("workspace/network/preview", change);
        setReview({ change, result });
      }
    } catch (e) {
      if (controller.signal.aborted) return;
      setReview(undefined);
      setError(
        e instanceof ApiError && e.status === 409
          ? "Workspace rules changed elsewhere. Reload the page before trying again."
          : "Hoot couldn’t confirm the change. Reload to check the current rules.",
      );
    } finally {
      active.current = null;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  return (
    <div className="stack">
      <p>
        <strong>
          {saved.origins.length ? "Only selected destinations" : "All approved app destinations"}
        </strong>
        {saved.origins.length ? " · " + saved.origins.length + " allowed" : ""}
      </p>
      <p className="muted">
        These rules set the workspace limit. A channel can narrow it, but can’t add access.
      </p>
      {notice && <p role="status">{notice}</p>}
      {!editing ? (
        <div className="actions">
          <button className="button" type="button" onClick={open}>
            Edit workspace rules
          </button>
        </div>
      ) : (
        <>
          <fieldset className="stack" disabled={busy || !!review}>
            <legend>Where can apps send requests?</legend>
            <label className="row">
              <input
                type="radio"
                name="workspace-network-mode"
                checked={mode === "all"}
                onChange={() => setMode("all")}
              />
              All approved app destinations
            </label>
            <label className="row">
              <input
                type="radio"
                name="workspace-network-mode"
                checked={mode === "selected"}
                onChange={() => setMode("selected")}
              />
              Only selected destinations
            </label>
            {mode === "selected" && (
              <ul className="plain stack" aria-label="Approved app destinations">
                {choices.map((origin) => (
                  <li key={origin}>
                    <label className="row">
                      <input
                        type="checkbox"
                        checked={selection.includes(origin)}
                        onChange={(event) =>
                          setSelection(
                            event.target.checked
                              ? [...selection, origin]
                              : selection.filter((x) => x !== origin),
                          )
                        }
                      />
                      {destination(origin)}
                      {!available.includes(origin) && " (no longer available)"}
                    </label>
                  </li>
                ))}
              </ul>
            )}
          </fieldset>
          {invalid && (
            <p className="muted">
              Choose at least one available destination to restrict this workspace.
            </p>
          )}
          {error && <p role="alert">{error}</p>}
          {review ? (
            <div className="stack preview-scope" aria-label="Workspace network preview">
              <strong>Review workspace changes</strong>
              {review.result.added_origins?.length ? (
                <p>Now allowed: {review.result.added_origins.map(destination).join(", ")}</p>
              ) : null}
              {review.result.removed_origins?.length ? (
                <p>Now blocked: {review.result.removed_origins.map(destination).join(", ")}</p>
              ) : null}
              <p>Channels with narrower rules stay restricted.</p>
              <div className="actions">
                <button
                  type="button"
                  className="button primary"
                  disabled={busy}
                  onClick={() => void submit(true)}
                >
                  Save workspace rules
                </button>
                <button
                  type="button"
                  className="button"
                  disabled={busy}
                  onClick={() => setReview(undefined)}
                >
                  Back to editing
                </button>
              </div>
            </div>
          ) : (
            <div className="actions">
              <button
                type="button"
                className="button primary"
                disabled={busy || invalid || !dirty}
                onClick={() => void submit(false)}
              >
                Review changes
              </button>
              <button
                type="button"
                className="button"
                disabled={busy}
                onClick={() => setEditing(false)}
              >
                Cancel
              </button>
            </div>
          )}
        </>
      )}
    </div>
  );
}
