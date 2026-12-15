import { useEffect, useState } from "react";
import { encode } from "./setup";
import { Notice, useDashboard } from "./shared";

type Pending = { id: string; plugin: string; source: string };
type Installed = {
  plugin: string;
  version: string;
  state: string;
  source: string;
  digest: string;
  revision: number;
  connection: number | null;
  channels: string[];
  previous: string | null;
};
type Inventory = {
  pending: Pending[];
  installed: Installed[];
  workers: (Record<string, number> | null)[];
};
type Release = {
  version: string;
  access: {
    origins: string[];
    operations: Record<string, { access: string; method: string; route: string; origin: string }>;
    credential: { kind: string; fields: { name: string; label: string }[] };
  };
  tools: {
    name: string;
    description: string;
    access: string;
    capabilities: string[];
    operation: string;
  }[];
  skills: { name: string; description: string; default: boolean; tools: { name: string }[] }[];
  auth: unknown;
};
type Review = Pending & {
  action: string;
  digest: string;
  candidate: Release;
  prior: Release | null;
  priorSource: string | null;
  evidence?: { account?: string; integrity: string } | null;
};

function permissions(r: Release) {
  return [
    ...r.access.origins.map((o) => "Destination " + o),
    ...Object.entries(r.access.operations).map(
      ([name, op]) =>
        name +
        " · " +
        op.access +
        " · " +
        op.method +
        " " +
        op.origin +
        op.route +
        " " +
        JSON.stringify(op),
    ),
    ...r.tools.map(
      (t) => t.name + " · " + t.operation + " · " + t.access + " · " + t.capabilities.join(", "),
    ),
    "Credentials " + JSON.stringify(r.access.credential),
    "Sign-in " + JSON.stringify(r.auth),
  ];
}

function ReviewDetails({
  review,
  onApprove,
  onCancel,
}: {
  review: Review;
  onApprove: () => void;
  onCancel: () => void;
}) {
  const { candidate, prior } = review;
  const [approved, setApproved] = useState(false);
  const before = prior ? permissions(prior) : [];
  const after = permissions(candidate);
  return (
    <div className="stack" style={{ overflowWrap: "anywhere" }}>
      <h3>
        Review {review.action} · {review.plugin} {candidate.version}
      </h3>
      <p>
        Source · {review.source}{" "}
        {prior && (
          <span>
            {" "}
            (previously {review.priorSource} {prior.version})
          </span>
        )}
      </p>
      <p>
        Publisher identity unverified.{" "}
        {review.evidence?.integrity
          ? "npm SHA-512 integrity and bundle hashes checked."
          : "Bundle hashes checked."}{" "}
        Compare the SHA-256 digest with a trusted copy.
      </p>
      {review.evidence && (
        <details>
          <summary>npm registry evidence</summary>
          <p>Reported publisher · {review.evidence.account ?? "Unknown"}</p>
          <code>{review.evidence.integrity}</code>
        </details>
      )}
      <code>{review.digest}</code>
      <h3>Network and credentials</h3>
      <div>
        {candidate.access.origins.join(", ")} · {candidate.access.credential.kind} ·{" "}
        {candidate.access.credential.fields.map((f) => f.label).join(", ")}
      </div>
      {Object.entries(candidate.access.operations).map(([id, op]) => (
        <div key={id}>
          {id} · {op.access} · {op.method} {op.origin}
          {op.route}
        </div>
      ))}
      <details>
        <summary>Credential destinations and request limits</summary>
        <code>{JSON.stringify(candidate.access)}</code>
      </details>
      {prior && (
        <div>
          <h3>Permission changes</h3>
          {after
            .filter((a) => !before.includes(a))
            .map((a) => (
              <p key={a}>Added · {a}</p>
            ))}
          {before
            .filter((a) => !after.includes(a))
            .map((a) => (
              <p key={a}>Removed · {a}</p>
            ))}
          {after.every((a) => before.includes(a)) && before.every((a) => after.includes(a)) && (
            <p>No permission changes</p>
          )}
        </div>
      )}
      <h3>Tools and capabilities</h3>
      {candidate.tools.map((t) => (
        <div key={t.name}>
          <strong>{t.name}</strong> · {t.access} · {t.capabilities.join(", ")}
          <p>{t.description}</p>
        </div>
      ))}
      <h3>Bundled skills</h3>
      {candidate.skills.map((s) => (
        <div key={s.name}>
          <strong>{s.name}</strong> · {s.default ? "Default" : "Optional"}
          <p>{s.description}</p>
          <small>{s.tools.map((t) => t.name).join(", ")}</small>
        </div>
      ))}
      <p>
        New installations have no channel access. Permission changes require fresh channel approval.
        Only supported read tools can be shared.
      </p>
      <label className="row">
        <input type="checkbox" checked={approved} onChange={(e) => setApproved(e.target.checked)} />
        I approve these capabilities and credential destinations
      </label>
      <div className="row">
        <button className="button primary" disabled={!approved} onClick={onApprove}>
          Approve {review.action}
        </button>
        <button className="button" onClick={onCancel}>
          Close review
        </button>
      </div>
    </div>
  );
}

export function InstallApps() {
  const { request, settings, write, busy, reload } = useDashboard();
  const [inventory, setInventory] = useState<Inventory>();
  const [review, setReview] = useState<Review>();
  const [error, setError] = useState<unknown>();
  const [source, setSource] = useState("npm");
  const [open, setOpen] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    request<Inventory>("apps/installs", undefined, controller.signal)
      .then(setInventory)
      .catch((e) => {
        if (!controller.signal.aborted) setError(e);
      });
    return () => controller.abort();
  }, [request]);
  async function run(task: () => Promise<void>) {
    setError(undefined);
    try {
      await write(task);
    } catch (e) {
      setError(e);
    }
  }
  async function inspect(id: string) {
    setReview(undefined);
    setOpen(true);
    setReview(await request<Review>("apps/review", { id }));
  }
  async function stage(input: object) {
    const { id } = await request<{ id: string }>("apps/stage", input);
    setInventory(await request<Inventory>("apps/installs"));
    await inspect(id);
  }
  function commit(input: object) {
    void run(async () => {
      await request("apps/installs", input);
      reload("Plugin change committed.", "apps");
    });
  }
  return (
    <section className="panel pad stack" aria-label="Plugin installation">
      <div className="between">
        <h2>Installed plugins</h2>
        <button
          className="button"
          disabled={busy}
          onClick={() => {
            setOpen(!open);
            setReview(undefined);
          }}
        >
          {open ? "Close" : "Install or update"}
        </button>
      </div>
      {((inventory?.installed.length ?? 0) > 0 || error != null) && (
        <button className="button" disabled={busy} onClick={() => reload(undefined, "apps")}>
          Refresh status
        </button>
      )}
      {error != null && <Notice error={error} />}
      <fieldset className="stack" disabled={busy}>
        {inventory?.pending.map((item) => (
          <div key={item.id} className="between">
            <span>
              Pending review · {item.plugin} · {item.source}
            </span>
            <button className="button" onClick={() => void run(() => inspect(item.id))}>
              Review
            </button>
          </div>
        ))}
        {open && !review && (
          <form
            className="stack"
            onSubmit={(e) => {
              e.preventDefault();
              const form = new FormData(e.currentTarget);
              void run(async () => {
                if (source === "npm")
                  return stage({
                    kind: "npm",
                    name: String(form.get("name")).trim(),
                    version: String(form.get("version")).trim(),
                  });
                const file = form.get("file");
                if (!(file instanceof File) || !file.name.endsWith(".hoot") || file.size > 2097152)
                  throw new Error("Choose a .hoot archive up to 2 MiB.");
                await stage({ kind: "local", bytes: await encode(file) });
              });
            }}
          >
            <label>
              Package source
              <select value={source} onChange={(e) => setSource(e.target.value)}>
                <option value="npm">npm registry</option>
                <option value="local">Local archive</option>
              </select>
            </label>
            {source === "npm" ? (
              <>
                <label>
                  Scoped npm package
                  <input required name="name" placeholder="@team/plugin" />
                </label>
                <label>
                  Exact version
                  <input name="version" placeholder="Leave blank to resolve latest" />
                </label>
              </>
            ) : (
              <label>
                Local .hoot file
                <input required name="file" type="file" accept=".hoot" />
              </label>
            )}
            <button className="button primary">Review package</button>
          </form>
        )}
        {review && (
          <ReviewDetails
            key={review.id}
            review={review}
            onCancel={() => {
              setReview(undefined);
              setOpen(false);
            }}
            onApprove={() =>
              commit({
                action: "approve",
                id: review.id,
                digest: review.digest,
                approve_capabilities: true,
              })
            }
          />
        )}
        {inventory?.installed.map((item) => {
          const { plugin, revision, connection } = item;
          const enabled = item.state === "enabled";
          const incompatible = inventory.workers.filter((w) => !w).length;
          const pending = inventory.workers.filter(
            (w) => w && (enabled ? w[plugin] !== revision : plugin in w),
          ).length;
          return (
            <div className="stack divider" key={plugin}>
              <strong>
                {plugin} {item.version} · {item.source}
              </strong>
              <span>
                Committed revision {revision} · {item.state} ·{" "}
                {!inventory.workers.length
                  ? "Waiting for workers"
                  : pending
                    ? pending + " pending activation"
                    : !incompatible
                      ? "Workers current"
                      : ""}{" "}
                {incompatible ? incompatible + " incompatible or unavailable workers" : ""}
              </span>
              <div className="row">
                <button
                  className="button"
                  onClick={() =>
                    commit({ action: enabled ? "disable" : "enable", plugin, revision })
                  }
                >
                  {enabled ? "Disable" : "Enable"}
                </button>
                {item.previous && (
                  <button
                    className="button"
                    onClick={() =>
                      void run(() =>
                        stage({ kind: "rollback", plugin, revision, digest: item.previous }),
                      )
                    }
                  >
                    Review rollback
                  </button>
                )}
                <button
                  className="button"
                  onClick={() => {
                    if (
                      window.confirm(
                        "Uninstall " +
                          plugin +
                          " and revoke its channel access? Saved settings and history are retained.",
                      )
                    )
                      commit({ action: "remove", plugin, revision });
                  }}
                >
                  Uninstall
                </button>
              </div>
              <small>
                {item.channels.length
                  ? "Approved channels · " + item.channels.join(", ")
                  : "No channel access"}
              </small>
              {enabled && connection && (
                <form
                  className="row"
                  onSubmit={(e) => {
                    e.preventDefault();
                    const channel = String(new FormData(e.currentTarget).get("channel")).trim();
                    if (
                      window.confirm(
                        "Approve supported read tools from " +
                          plugin +
                          " in " +
                          channel +
                          "? This activates Hoot in this channel.",
                      )
                    )
                      void run(async () => {
                        await request("settings/activate", {
                          revision: settings.revision,
                          channel,
                          plugin: { id: plugin, revision, connection },
                        });
                        reload("Channel access approved.", "apps");
                      });
                  }}
                >
                  <label>
                    Slack channel ID
                    <input
                      required
                      pattern="C[A-Z0-9]+"
                      name="channel"
                      list="plugin-channels"
                      placeholder="C012345"
                    />
                  </label>
                  <button className="button">Approve read access</button>
                </form>
              )}
            </div>
          );
        })}
        <datalist id="plugin-channels">
          {settings.channels?.map((c) => (
            <option key={c.id} value={c.id}>
              #{c.name}
            </option>
          ))}
        </datalist>
      </fieldset>
    </section>
  );
}
