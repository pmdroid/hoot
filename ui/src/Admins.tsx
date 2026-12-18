import { useState, type FormEvent } from "react";
import { Badge, Mark, Notice, Person, useDashboard } from "./shared";
import type { Member } from "./types";

const changes = {
  add: {
    label: "Add admin",
    explanation: "This member can manage credentials, choose a model and activate or pause Hoot.",
  },
  remove: {
    label: "Remove admin",
    explanation:
      "This ends their dashboard sessions immediately. Their Slack participation is unchanged.",
  },
  transfer: {
    label: "Transfer ownership",
    explanation:
      "You’ll become an admin. Only the new owner can manage admins. You’ll both need to sign in again.",
  },
};

type Change = { action: keyof typeof changes; target: Member };

export function Admins({ inSettings = false }: { inSettings?: boolean }) {
  const { session, signal, request, write, busy, reload } = useDashboard();
  const [change, setChange] = useState<Change | null>(null);
  const [actor, setActor] = useState("");
  const [checking, setChecking] = useState(false);
  const [error, setError] = useState<unknown>();

  function review(next: Change | null) {
    setChange(next);
    setError(undefined);
    setActor("");
  }

  async function lookup(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (checking || busy) return;
    setChecking(true);
    setError(undefined);
    try {
      const target = await request<Member>("member/" + encodeURIComponent(actor.trim()));
      if (!signal.aborted) review({ action: "add", target });
    } catch (reason) {
      if (!signal.aborted) setError(reason);
    } finally {
      setChecking(false);
    }
  }

  async function confirm() {
    if (!change || busy) return;
    const { action, target } = change;
    setError(undefined);
    try {
      await write(() => request("admins", { action, actor: target.actor }));
      if (signal.aborted) return;
      if (action === "transfer") reload("Ownership transferred. Sign in again to continue.");
      else reload("Dashboard roles updated.", inSettings ? "administrators" : "admins");
    } catch (reason) {
      if (!signal.aborted) setError(reason);
    }
  }

  return (
    <div className={inSettings ? "stack workspace-roles" : "grid"}>
      <section className="panel pad stack">
        {inSettings && (
          <>
            <h2>Workspace roles</h2>
            <p>Only the owner can grant or remove administrator access.</p>
          </>
        )}
        {change ? (
          <div className="stack">
            <Person user={change.target} />
            <div className="tight">
              <strong>{changes[change.action].label}?</strong>
              <p>{changes[change.action].explanation}</p>
            </div>
            {change.action === "transfer" && (
              <>
                <p>Transfer requires a Slack sign-in within five minutes.</p>
                <a className="button primary" href="/auth/slack">
                  <Mark name="slack" size={21} />
                  Sign in again
                </a>
              </>
            )}
            <div className="actions">
              <button
                className="button"
                type="button"
                autoFocus
                disabled={busy}
                onClick={() => review(null)}
              >
                Cancel
              </button>
              <button
                type="button"
                className={change.action === "add" ? "button primary" : "button danger"}
                disabled={busy}
                onClick={confirm}
              >
                {changes[change.action].label}
              </button>
            </div>
          </div>
        ) : (
          <div className="stack">
            {session.admins.map((member) => {
              const owner = member.role === "owner";
              return (
                <div className={inSettings ? "workspace-role" : "stack"} key={member.actor}>
                  <div className="between">
                    <Person user={member} />
                    {(!inSettings || owner) && (
                      <Badge on={owner}>{owner ? "Owner" : "Admin"}</Badge>
                    )}
                  </div>
                  {!owner && (
                    <label className="tight">
                      {!inSettings && <>Role for {member.name || member.actor}</>}
                      <select
                        aria-label={"Role for " + (member.name || member.actor)}
                        value=""
                        disabled={busy || checking}
                        onChange={(event) => {
                          const action = event.target.value as "transfer" | "remove" | "";
                          event.target.value = "";
                          // Selecting a role only stages intent; the write
                          // happens after the confirmation below.
                          if (action) review({ action, target: member });
                        }}
                      >
                        <option value="">{inSettings ? "Administrator" : "Change role…"}</option>
                        <option value="transfer">Transfer ownership</option>
                        <option value="remove">Remove admin</option>
                      </select>
                    </label>
                  )}
                </div>
              );
            })}
          </div>
        )}
        <Notice
          error={error}
          message={
            checking
              ? "Verifying workspace membership…"
              : busy && change
                ? "Updating dashboard roles…"
                : ""
          }
        />
        {!change && (
          <form className="stack" autoComplete="off" onSubmit={lookup}>
            <fieldset className="stack" disabled={checking || busy}>
              <label className="tight">
                Slack member ID
                <input
                  placeholder="Slack member ID"
                  autoComplete="off"
                  spellCheck={false}
                  required
                  pattern="[UW][A-Z0-9]+"
                  maxLength={64}
                  value={actor}
                  onChange={(event) => {
                    setError(undefined);
                    setActor(event.target.value);
                  }}
                />
                <small>Copy the member ID from the person’s Slack profile.</small>
              </label>
            </fieldset>
            <button type="submit" className="button" disabled={checking || busy}>
              Look up member
            </button>
          </form>
        )}
      </section>
      <section className={inSettings ? "settings-role-note stack" : "panel pad stack"}>
        <h2>Who manages Hoot?</h2>
        <p>
          Removing an admin or transferring ownership ends their dashboard sessions immediately.
          They must sign in with Slack again.
        </p>
        <div className="tight">
          <strong>Owner</strong>
          <p>Manage apps and replies, appoint admins and transfer ownership.</p>
        </div>
        <div className="tight">
          <strong>Admin</strong>
          <p>Manage credentials, model selection and activation.</p>
        </div>
        <div className="tight">
          <strong>Team member</strong>
          <p>Ask @Hoot questions in Slack without a dashboard login.</p>
        </div>
      </section>
    </div>
  );
}
