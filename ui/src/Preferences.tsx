import { useState } from "react";
import type { Request } from "./types";

type Personal = {
  preferences: { id: string; text: string }[];
  workspace_count: number | null;
};

export function Preferences({ request }: { request: Request }) {
  const [data, setData] = useState<Personal>();
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);

  async function refresh(remove?: string) {
    setBusy(true);
    setFailed(false);
    try {
      setData(await request<Personal>("preferences", { remove }));
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="card stack" aria-label="Preferences">
      <div className="between">
        <h2>Preferences</h2>
        <button
          type="button"
          className="button"
          disabled={busy}
          onClick={() => (data && !failed ? setData(undefined) : refresh())}
        >
          {failed ? "Reload" : data ? "Hide" : "View my preferences"}
        </button>
      </div>
      <p>
        Only your requests use these defaults. Ask Hoot in Slack to remember a preference and select
        Save on the private preview.
      </p>
      {failed && (
        <p role="alert">Couldn’t verify your preferences. Reload to check the current list.</p>
      )}
      {data && !failed && (
        <>
          {!data.preferences.length && <p>You have no saved preferences.</p>}
          {data.preferences.map(({ id, text }) => (
            <div className="between" key={id}>
              <strong>{text}</strong>
              <button type="button" className="button" disabled={busy} onClick={() => refresh(id)}>
                Forget
              </button>
            </div>
          ))}
          {data.workspace_count != null && (
            <small>Active preferences across this workspace · {data.workspace_count}</small>
          )}
        </>
      )}
    </section>
  );
}
