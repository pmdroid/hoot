import { useEffect, useState } from "react";
import { RegistrationDetails } from "./RegistrationDetails";
import { encode, safeLocation, type RegistrationReview } from "./setup";
import { Badge, Notice, PluginMark, useDashboard } from "./shared";

type Pending = { id: string; plugin: string; source: string };
type Evidence = { account?: string; integrity?: string; reference?: string; notes?: string };
type Installed = {
  update?: { failed: boolean; version?: string; digest?: string; notes?: string };
  plugin: string;
  version: string;
  state: string;
  source: string;
  digest: string;
  revision: number;
  connection: number | null;
  channels: string[];
  write_channels: string[];
  writes: boolean;
  oauth: boolean;
  previous: string | null;
};
type Inventory = {
  sources?: { id: string; label: string; placeholder: string }[];
  discovery?: {
    plugin: string;
    name: string;
    icon?: import("./setup").PluginIcon | null;
    version: string;
    state: string;
    runtime: string;
    source: string;
    tools: number;
    digest: string;
    evidence?: Evidence;
  }[];

  pending: Pending[];
  installed: Installed[];
  workers: (Record<string, number> | null)[];
};
type Release = {
  version: string;
  access: {
    origins: string[];
    routeFields?: string[];
    noteLinks?: Record<string, string>;
    operations: Record<
      string,
      {
        access: string;
        method: string;
        route: string;
        argument_path?: boolean;
        origin: string;
        mcp?: string;
        mcp_tool?: string;
      }
    >;
    credential: { kind: string; fields: { name: string; label: string }[] };
  };
  tools: {
    name: string;
    description: string;
    access: string;
    capabilities: string[];
    operation: string;
  }[];
  skills: {
    id: string;
    name: string;
    description: string;
    default: boolean;
    tools: { name: string }[];
  }[];
  auth: { oauth?: RegistrationReview }[];
  sections: unknown;
  bodies?: Record<string, string>;
};
type Review = Pending & {
  callback?: string;
  action: string;
  digest: string;
  candidate: Release;
  prior: Release | null;
  priorSource: string | null;
  evidence?: Evidence | null;
  saved: boolean;
};

function permissions(r: Release) {
  return [
    ...(r.access.routeFields ?? []).map((name) => "Route setting " + name),
    ...Object.keys(r.access.noteLinks ?? {}).map((url) => "Saved link " + url),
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
  const incompatible =
    review.saved &&
    prior &&
    (JSON.stringify(prior.auth) !== JSON.stringify(candidate.auth) ||
      JSON.stringify(prior.sections) !== JSON.stringify(candidate.sections));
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
      {review.evidence?.integrity && (
        <details>
          <summary>npm registry evidence</summary>
          <p>Reported publisher · {review.evidence.account ?? "Unknown"}</p>
          <code>{review.evidence.integrity}</code>
        </details>
      )}
      {review.evidence?.reference && <p>Release and asset · {review.evidence.reference}</p>}
      {review.evidence?.notes && <p>Release notes · {review.evidence.notes}</p>}
      <code>{review.digest}</code>
      {incompatible && (
        <p role="alert">
          Saved settings conflict with this release. Disconnect the app before changing its setup
          fields.
        </p>
      )}
      {prior && (
        <details>
          <summary>Setup fields and skill changes</summary>
          {(["sections", "auth", "skills", "bodies"] as const).map(
            (key) =>
              JSON.stringify(prior[key]) !== JSON.stringify(candidate[key]) && (
                <div key={key}>
                  <strong>{key}</strong>
                  <p>Previous · {JSON.stringify(prior[key])}</p>
                  <p>Proposed · {JSON.stringify(candidate[key])}</p>
                </div>
              ),
          )}
        </details>
      )}
      <h3>Network and credentials</h3>
      <div>
        {candidate.access.origins.join(", ")} · {candidate.access.credential.kind} ·{" "}
        {candidate.access.credential.fields.map((f) => f.label).join(", ")}
      </div>
      {candidate.auth?.[0]?.oauth && (
        <RegistrationDetails review={candidate.auth[0].oauth} callback={review.callback} />
      )}
      {Object.entries(candidate.access.noteLinks ?? {}).map(([url, label]) => (
        <div key={url}>
          Saved link · {label} · {url}
        </div>
      ))}
      {candidate.access.routeFields?.length ? (
        <div>Route settings · {candidate.access.routeFields.join(", ")}</div>
      ) : null}
      {Object.entries(candidate.access.operations).map(([id, op]) => (
        <div key={id}>
          {id} · {op.access} · {op.method} {op.origin}
          {op.route}
          {op.argument_path && " · IDs supplied by tool arguments"}
          {op.mcp &&
            " · MCP " +
              op.mcp +
              " · " +
              (op.mcp_tool ?? (op.access === "read" ? "tools/list" : "tools/call (any tool)"))}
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
          {candidate.bodies && (
            <details>
              <summary>Read instructions</summary>
              <div style={{ whiteSpace: "pre-wrap" }}>{candidate.bodies[s.id]}</div>
            </details>
          )}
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
        <button
          className="button primary"
          disabled={!approved || !!incompatible}
          onClick={onApprove}
        >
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
  const { request, settings, write, busy, reload, navigate } = useDashboard();
  const [inventory, setInventory] = useState<Inventory>();
  const [review, setReview] = useState<Review>();
  const [error, setError] = useState<unknown>();
  const [source, setSource] = useState("npm");
  const [query, setQuery] = useState("");
  const resolver = inventory?.sources?.find((item) => item.id === source);
  const matches = inventory?.discovery?.filter((item) =>
    [item.plugin, item.name, item.source, item.version, item.state]
      .join(" ")
      .toLowerCase()
      .includes(query.trim().toLowerCase()),
  );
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
  function commit(input: object, destination: "apps" | "plugins" = "plugins") {
    void run(async () => {
      await request("apps/installs", input);
      reload("Plugin change committed.", destination);
    });
  }
  return (
    <section className="stack" aria-label="Plugin installation">
      <div className="between actions">
        <button className="link" disabled={busy} onClick={() => navigate("apps")}>
          ← Back to apps
        </button>
        <div className="actions">
          {((inventory?.installed.length ?? 0) > 0 || error != null) && (
            <button className="button" disabled={busy} onClick={() => reload(undefined, "plugins")}>
              Refresh status
            </button>
          )}
          <button
            className="button primary"
            aria-expanded={open}
            disabled={busy}
            onClick={() => {
              setOpen(!open);
              setReview(undefined);
            }}
          >
            {open ? "Close" : "Install or update"}
          </button>
        </div>
      </div>
      {matches && (
        <details>
          <summary>Discover plugins</summary>
          <label>
            Search plugins
            <input type="search" value={query} onChange={(e) => setQuery(e.target.value)} />
          </label>
          <div
            style={{
              display: "grid",
              gridTemplateColumns: "repeat(auto-fit,minmax(min(100%,16rem),1fr))",
              gap: "1rem",
            }}
          >
            {matches.map((item, index) => (
              <article
                className="panel pad stack"
                style={{ overflowWrap: "anywhere" }}
                key={item.digest + index}
              >
                <strong>
                  <PluginMark icon={item.icon} size={20} /> {item.name || item.plugin} ·{" "}
                  {item.version}
                </strong>
                <span>
                  {item.source === "embedded" ? "Bundled" : item.source} ·{" "}
                  {item.state === "removed"
                    ? "Uninstalled"
                    : item.state === "pending"
                      ? "Awaiting approval"
                      : "Installed · " + item.state}
                </span>
                <span>
                  {item.tools} tools ·{" "}
                  {item.runtime ? "Runtime " + item.runtime : "Built into Hoot"}
                </span>
                <details>
                  <summary>Trust evidence</summary>
                  {item.source !== "embedded" && <p>Publisher identity unverified</p>}
                  <p>{item.evidence?.reference ?? item.evidence?.integrity}</p>
                  <code>SHA-256 {item.digest}</code>
                </details>
              </article>
            ))}
            {!matches.length && <p>No matching plugins</p>}
          </div>
        </details>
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
                if (resolver)
                  return stage({
                    kind: "release",
                    source,
                    name: String(form.get("name")).trim(),
                    version: String(form.get("version")).trim(),
                  });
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
                {inventory?.sources?.map((item) => (
                  <option key={item.id} value={item.id}>
                    {item.label}
                  </option>
                ))}
                <option value="local">Local archive</option>
              </select>
            </label>
            {resolver ? (
              <>
                <label>
                  Repository
                  <input required name="name" placeholder={resolver.placeholder} />
                </label>
                <label>
                  Release tag
                  <input name="version" placeholder="Leave blank to resolve latest" />
                </label>
              </>
            ) : source === "npm" ? (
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
              commit(
                {
                  action: "approve",
                  id: review.id,
                  digest: review.digest,
                  approve_capabilities: true,
                },
                review.action === "install" ? "apps" : "plugins",
              )
            }
          />
        )}
        {inventory && <h2>Installed plugins</h2>}
        {inventory?.installed.length === 0 && <p>No plugins installed yet.</p>}
        {inventory?.installed.map((item) => {
          const { plugin, revision, connection } = item;
          const enabled = item.state === "enabled";
          const incompatible = inventory.workers.filter((w) => !w).length;
          const pending = inventory.workers.filter(
            (w) => w && (enabled ? w[plugin] !== revision : plugin in w),
          ).length;
          const entry = inventory.discovery?.find(
            (d) => d.plugin === plugin && d.digest === item.digest,
          );
          return (
            <div className="panel pad stack" key={plugin}>
              <div className="between actions">
                <div className="row">
                  <PluginMark icon={entry?.icon} name={plugin} />
                  <div className="tight">
                    <strong>
                      {entry?.name || plugin} {item.version}
                    </strong>
                    <small>
                      {item.source} · Committed revision {revision} ·{" "}
                      {!inventory.workers.length
                        ? "Waiting for workers"
                        : pending
                          ? pending + " pending activation"
                          : !incompatible
                            ? "Workers current"
                            : ""}{" "}
                      {incompatible ? incompatible + " incompatible or unavailable workers" : ""}
                    </small>
                  </div>
                </div>
                <Badge on={enabled}>{item.state}</Badge>
              </div>
              {item.update?.failed && (
                <p>
                  Update check failed. Hoot will retry automatically. Any displayed update is
                  cached.
                </p>
              )}
              {item.update?.digest && (
                <div>
                  <strong>Update available · {item.update.version}</strong>
                  <p>{item.update.notes || "No release notes supplied."}</p>
                  <button
                    className="button"
                    onClick={() =>
                      void run(() =>
                        stage({ kind: "update", plugin, revision, digest: item.update?.digest }),
                      )
                    }
                  >
                    Review update
                  </button>
                </div>
              )}
              <div className="between actions divider">
                <div className="tight">
                  <strong>Channel access</strong>
                  <small>
                    {item.channels.length
                      ? "Approved channels · " +
                        item.channels
                          .map((id) => {
                            const name = settings.channels?.find((c) => c.id === id)?.name;
                            const access = item.write_channels?.includes(id)
                              ? "read and write"
                              : "read only";
                            return (name ? "#" + name : id) + " (" + access + ")";
                          })
                          .join(", ")
                      : "No channel access"}
                  </small>
                </div>
                {enabled && connection && item.writes && item.oauth && (
                  <button
                    className="button"
                    onClick={() =>
                      void run(async () => {
                        if (
                          item.channels.length &&
                          !window.confirm(
                            "Reauthorizing can change the connected account. You’ll need to reapprove " +
                              plugin +
                              " in " +
                              item.channels.join(", ") +
                              ". Continue?",
                          )
                        )
                          return;
                        const { location } = await request<{ location: string }>(
                          "plugins/" + encodeURIComponent(plugin) + "/authorize",
                          { writes: true, redirect: true },
                        );
                        const destination = safeLocation(location);
                        if (!destination) throw new Error("Invalid authorization destination.");
                        window.location.assign(destination);
                      })
                    }
                  >
                    Authorize writes with OAuth
                  </button>
                )}
              </div>
              {enabled && connection && (
                <form
                  className="actions plugin-access"
                  onSubmit={(e) => {
                    e.preventDefault();
                    const data = new FormData(e.currentTarget);
                    const channel = String(data.get("channel")).trim();
                    const access = String(data.get("access"));
                    const message =
                      access === "disabled"
                        ? "Disable " + plugin + " in " + channel + "?"
                        : "Allow everyone in " +
                          channel +
                          " to use " +
                          plugin +
                          (access === "write"
                            ? " for reads and confirmed writes"
                            : " for reads only") +
                          "? This activates Hoot in this channel.";
                    if (window.confirm(message))
                      void run(async () => {
                        await request("settings/activate", {
                          revision: settings.revision,
                          channel,
                          plugin: { id: plugin, revision, connection, access },
                        });
                        reload("Channel access updated.", "plugins");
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
                  <label>
                    Channel access
                    <select aria-label="Channel access" name="access" defaultValue="read">
                      <option value="disabled">Disabled</option>
                      <option value="read">Read only</option>
                      {item.writes && <option value="write">Read and write</option>}
                    </select>
                  </label>
                  <button className="button">Save channel access</button>
                </form>
              )}
              <div className="actions divider">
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
