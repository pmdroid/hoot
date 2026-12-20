import { AppDetailsDialog } from "./AppDetailsDialog";
import { useEffect, useState } from "react";
import { RegistrationDetails } from "./RegistrationDetails";
import { appName, appSource, appState } from "./appPresentation";
import { encode, safeLocation, type RegistrationReview } from "./setup";
import { Badge, Notice, PluginMark, useDashboard } from "./shared";

type Pending = { id: string; plugin: string; source: string };
type Evidence = {
  account?: string;
  integrity?: string;
  reference?: string;
  notes?: string;
  pawsTemplateDigest?: string;
};
type Installed = {
  update?: { failed: boolean; version?: string; digest?: string; notes?: string };
  plugin: string;
  name?: string | null;
  icon?: import("./setup").PluginIcon | null;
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
        public_citations?: boolean;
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
  pawsDestinationRequired?: boolean;
};

function accessLabel(access: string) {
  return access === "read"
    ? "Reads data"
    : access === "write"
      ? "Can make changes"
      : "Review access";
}

function permissions(r: Release) {
  const permission = (label: string, value: unknown = label) => ({
    label,
    key: JSON.stringify([label, value]),
  });
  return [
    ...(r.access.routeFields ?? []).map((name) => permission("Route setting " + appName(name))),
    ...Object.entries(r.access.noteLinks ?? {}).map(([url, label]) =>
      permission("Saved link · " + label, url),
    ),
    ...r.access.origins.map((o) => permission("Destination " + o)),
    ...Object.entries(r.access.operations).map(([name, op]) =>
      permission(
        appName(name) +
          " · " +
          accessLabel(op.access) +
          " · " +
          op.method +
          " " +
          op.origin +
          op.route +
          (op.public_citations ? " · May cite public HTTPS results" : ""),
        op,
      ),
    ),
    ...r.tools.map((t) => permission(appName(t.name) + " · " + accessLabel(t.access), t)),
    permission("Credential requirements", r.access.credential),
    permission("Sign-in requirements", r.auth),
  ];
}

function ReviewDetails({
  review,
  onApprove,
  onSetPawsDestination,
  onCancel,
  name,
}: {
  review: Review;
  name: string;
  onApprove: () => void;
  onSetPawsDestination: (origin: string) => void;
  onCancel: () => void;
}) {
  const { candidate, prior } = review;
  const [approved, setApproved] = useState(false);
  if (review.pawsDestinationRequired) {
    return (
      <form
        className="panel pad stack"
        onSubmit={(event) => {
          event.preventDefault();
          onSetPawsDestination(String(new FormData(event.currentTarget).get("origin")));
        }}
      >
        <h3>Configure the Paws destination</h3>
        {review.saved && <p>Disconnect Paws before approving a different server.</p>}
        <p>
          Enter your Paws control plane’s HTTPS URL. Hoot will show the exact destination and
          permissions before installing.
        </p>
        <label>
          Paws server URL
          <input
            type="url"
            name="origin"
            required
            maxLength={181}
            placeholder="https://paws.example.com"
            defaultValue={prior?.access.origins[0]}
          />
        </label>
        <div className="row">
          <button className="button primary">Review destination</button>
          <button className="button" type="button" onClick={onCancel}>
            Close review
          </button>
        </div>
      </form>
    );
  }

  const incompatible =
    review.saved &&
    prior &&
    (JSON.stringify(prior.auth) !== JSON.stringify(candidate.auth) ||
      JSON.stringify(prior.sections) !== JSON.stringify(candidate.sections));
  const before = prior ? permissions(prior) : [];
  const after = permissions(candidate);
  const added = after.filter(({ key }) => !before.some((item) => item.key === key));
  const removed = before.filter(({ key }) => !after.some((item) => item.key === key));
  return (
    <div className="stack" style={{ overflowWrap: "anywhere" }}>
      <h3>
        Review {review.action} · {name} {candidate.version}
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
        {review.evidence?.pawsTemplateDigest
          ? "Compare the original archive fingerprint with a trusted copy and verify the destination before approving."
          : "Compare the SHA-256 fingerprint with a trusted copy before approving."}
      </p>
      {review.evidence?.integrity && (
        <div className="stack">
          <h4>npm registry evidence</h4>
          <p>Reported publisher · {review.evidence.account ?? "Unknown"}</p>
          <code>{review.evidence.integrity}</code>
        </div>
      )}
      {review.evidence?.reference && <p>Release and asset · {review.evidence.reference}</p>}
      {review.evidence?.notes && <p>Release notes · {review.evidence.notes}</p>}
      <div className="stack">
        <h4>Package fingerprint</h4>
        <p>SHA-256</p>
        <code>{review.digest}</code>
        {review.evidence?.pawsTemplateDigest && (
          <p>
            Original archive SHA-256 · <code>{review.evidence.pawsTemplateDigest}</code>
          </p>
        )}
      </div>
      {incompatible && (
        <p role="alert">
          Saved settings conflict with this release. Disconnect the app before changing its setup
          fields.
        </p>
      )}
      {prior && (
        <AppDetailsDialog title="Setup fields and skill changes">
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
        </AppDetailsDialog>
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
          {op.public_citations && " · May cite public HTTPS results (no page access)"}
          {op.mcp &&
            " · MCP " +
              op.mcp +
              " · " +
              (op.mcp_tool ?? (op.access === "read" ? "tools/list" : "tools/call (any tool)"))}
        </div>
      ))}
      <AppDetailsDialog title="Credential destinations and request limits">
        <pre style={{ whiteSpace: "pre-wrap" }}>{JSON.stringify(candidate.access, null, 2)}</pre>
        <h4>Tool bindings and capabilities</h4>
        <pre style={{ whiteSpace: "pre-wrap" }}>{JSON.stringify(candidate.tools, null, 2)}</pre>
      </AppDetailsDialog>
      {prior && (
        <div>
          <h3>Permission changes</h3>
          {added.map(({ key, label }) => (
            <p key={key}>Added · {label}</p>
          ))}
          {removed.map(({ key, label }) => (
            <p key={key}>Removed · {label}</p>
          ))}
          {!added.length && !removed.length && <p>No permission changes</p>}
        </div>
      )}
      <h3>Tools and capabilities</h3>
      {candidate.tools.map((t) => (
        <div key={t.name}>
          <strong>{appName(t.name)}</strong> · {accessLabel(t.access)}
          <p>{t.description}</p>
        </div>
      ))}
      <h3>Bundled skills</h3>
      {candidate.skills.map((s) => (
        <div key={s.name}>
          <strong>{s.name}</strong> · {s.default ? "Default" : "Optional"}
          <p>{s.description}</p>
          {candidate.bodies && (
            <AppDetailsDialog title="Read instructions">
              <div style={{ whiteSpace: "pre-wrap" }}>{candidate.bodies[s.id]}</div>
            </AppDetailsDialog>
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
  const nameFor = (plugin: string) =>
    inventory?.discovery?.find((item) => item.plugin === plugin && item.name)?.name ??
    appName(plugin);
  const channelName = (id: string) => settings.channels?.find((c) => c.id === id)?.name;
  const channelLabel = (id: string) => {
    const name = channelName(id);
    return name ? "#" + name : "Slack channel";
  };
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
        </div>
      </div>
      {matches && (
        <section className="stack">
          <h2>Discover plugins</h2>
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
                  {appSource(item.source)} · {appState(item.state)}
                </span>
                <span>{item.tools === 1 ? "1 tool" : item.tools + " tools"}</span>
                <AppDetailsDialog title="Trust evidence">
                  {item.source !== "embedded" && <p>Publisher identity unverified</p>}
                  <p>{item.evidence?.reference ?? item.evidence?.integrity}</p>
                  {item.runtime && <p>Runtime · {item.runtime}</p>}
                  <code>SHA-256 {item.digest}</code>
                </AppDetailsDialog>
              </article>
            ))}
            {!matches.length && <p>No matching plugins</p>}
          </div>
        </section>
      )}
      {error != null && <Notice error={error} />}
      <fieldset className="stack" disabled={busy}>
        {inventory?.pending.map((item) => (
          <div key={item.id} className="between">
            <span>Pending review · {nameFor(item.plugin)}</span>
            <button className="button" onClick={() => void run(() => inspect(item.id))}>
              Review
            </button>
          </div>
        ))}
        {!review && (
          <form
            className="panel pad stack"
            aria-labelledby="install-app-title"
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
            <h2 id="install-app-title">Install or update an app</h2>
            <p className="muted">Choose a package source, then review what the app can access.</p>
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
            name={nameFor(review.plugin)}
            onCancel={() => setReview(undefined)}
            onSetPawsDestination={(origin) =>
              void run(async () => {
                setReview(
                  await request<Review>("apps/review", {
                    id: review.id,
                    paws_destination: { origin, digest: review.digest },
                  }),
                );
                setInventory(await request<Inventory>("apps/installs"));
              })
            }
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
          const name = item.name || entry?.name || appName(plugin);
          const rollout = !inventory.workers.length
            ? "Waiting to apply changes"
            : pending || incompatible
              ? "Changes aren’t active everywhere yet"
              : undefined;
          return (
            <article className="panel pad stack" key={plugin} aria-label={name}>
              <div className="between actions">
                <div className="row">
                  <PluginMark icon={item.icon ?? entry?.icon} name={name} />
                  <div className="tight">
                    <h3>{name}</h3>
                    <small>
                      {connection != null ? "Account connected" : "No account connected"}
                    </small>
                  </div>
                </div>
                <Badge on={enabled}>{appState(item.state)}</Badge>
              </div>
              {rollout && <p role="status">{rollout}</p>}
              {item.update?.failed && (
                <p>Can’t check for updates right now. Hoot will try again.</p>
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
                            const access = item.write_channels?.includes(id)
                              ? "read and write"
                              : "read only";
                            return channelLabel(id) + " (" + access + ")";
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
                              name +
                              " in " +
                              item.channels.map(channelLabel).join(", ") +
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
                    const selection = String(data.get("channel")).trim();
                    const matches = settings.channels?.filter(
                      ({ name }) => "#" + name === selection,
                    );
                    const channel = matches?.length === 1 ? matches[0].id : selection;
                    if (!/^C[A-Z0-9]+$/.test(channel)) {
                      setError(
                        new Error("Choose a Slack channel by name, or enter its channel ID."),
                      );
                      return;
                    }
                    const label = channelName(channel) ? channelLabel(channel) : selection;
                    const access = String(data.get("access"));
                    const message =
                      access === "disabled"
                        ? "Disable " + name + " in " + label + "?"
                        : "Allow everyone in " +
                          label +
                          " to use " +
                          name +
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
                    Slack channel
                    <input
                      required
                      name="channel"
                      list="plugin-channels"
                      placeholder="#engineering"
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
                          name +
                          " and revoke its channel access? Saved settings and history are retained.",
                      )
                    )
                      commit({ action: "remove", plugin, revision });
                  }}
                >
                  Uninstall
                </button>
              </div>
              <AppDetailsDialog title="Technical details">
                <p>
                  App ID · {plugin} · Version {item.version}
                </p>
                <p>Source · {item.source}</p>
                <p>Committed revision {revision}</p>
                <p>
                  {pending} pending activation · {incompatible} incompatible or unavailable workers
                </p>
                {item.digest && (
                  <p>
                    Package fingerprint · <code>{item.digest}</code>
                  </p>
                )}
              </AppDetailsDialog>
            </article>
          );
        })}
        <datalist id="plugin-channels">
          {settings.channels
            ?.filter((c) => c.name)
            .map((c) => (
              <option key={c.id} value={"#" + c.name} />
            ))}
        </datalist>
      </fieldset>
    </section>
  );
}
