import { AppDetailsDialog } from "./AppDetailsDialog";
import { useEffect, useRef, useState } from "react";
import { RegistrationDetails } from "./RegistrationDetails";
import { appName, appSource, appState } from "./appPresentation";
import { GITHUB_CODE, isGitHubCodeMethod } from "./githubCode";
import { encode, safeLocation, type RegistrationReview } from "./setup";
import { Badge, Notice, PluginMark, useDashboard } from "./shared";

type Pending = { id: string; plugin: string; source: string };
type Evidence = {
  account?: string;
  integrity?: string;
  reference?: string;
  notes?: string;
  templateDigest?: string;
};
// What the host says about the archive's detached signature. `key` is the
// fingerprint of the trusted key that verified it.
type Signature = { state: "verified" | "unsigned"; key?: string };
type Installed = {
  update?: { failed: boolean; version?: string; digest?: string; notes?: string };
  signature?: string | null;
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
    signature?: string | null;
  }[];

  pending: Pending[];
  installed: Installed[];
  workers: (Record<string, number> | null)[];
};
type Release = {
  name?: string | null;
  icon?: import("./setup").PluginIcon | null;
  version: string;
  access: {
    origins: string[];
    routeFields?: string[];
    noteLinks?: Record<string, string>;
    repository?: {
      origin: string;
      revisionRoute: string;
      archiveRoute: string;
      redirectOrigin?: string;
    };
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
        regions?: Record<string, { origin: string }>;
        text?: { redirect_hosts: string[] } | null;
      }
    >;
    credential: {
      kind: string;
      fields: { name: string; label: string }[];
      authorization_url?: string;
      token_url?: string;
      scopes?: string[];
      write_scopes?: string[];
      exchange?: { origin: string; route: string } | null;
    };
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
/** One piece of package text the model can read, as the server lists it. */
type ModelText = {
  id: string;
  kind: "provider" | "tool" | "skill";
  group: string;
  label: string;
  text: string | null;
  bytes: number;
  status?: "same" | "changed" | "added" | "removed";
  previous?: string;
};
type Review = Pending & {
  callback?: string;
  action: string;
  digest: string;
  candidate: Release;
  prior: Release | null;
  model?: ModelText[];
  priorSource: string | null;
  evidence?: Evidence | null;
  signature?: Signature | null;
  saved: boolean;
  destinationField?: { label: string } | null;
};

function accessLabel(access: string) {
  return access === "read"
    ? "Reads data"
    : access === "write"
      ? "Can make changes"
      : "Review access";
}

function apiPermission(op: Release["access"]["operations"][string]) {
  // Group only on the user-facing permission that is actually shared. Per-
  // operation limits/queries stay inspectable and count in update comparisons.
  return JSON.stringify([
    op.access,
    op.method,
    op.route,
    !!op.argument_path,
    op.mcp ?? null,
    op.mcp_tool ?? null,
  ]);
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
    ...(r.access.repository ? [permission("Read repository snapshots", r.access.repository)] : []),
    ...Object.entries(r.access.operations).map(([name, op]) =>
      permission(
        appName(name) +
          " · " +
          accessLabel(op.access) +
          " · " +
          op.method +
          " " +
          op.origin +
          op.route,
        op,
      ),
    ),
    ...r.tools.map((t) => permission(appName(t.name) + " · " + accessLabel(t.access), t)),
    permission("Credential requirements", r.access.credential),
    permission("Sign-in requirements", r.auth),
  ];
}

function textSize(bytes: number) {
  return bytes < 1024 ? bytes + " B" : (bytes / 1024).toFixed(1) + " kB";
}

const MODEL_TEXT_KIND = { provider: "Provider", tool: "Tool", skill: "Guide" };
const MODEL_TEXT_STATUS = { changed: "Changed", added: "Added", removed: "Removed" };

/** The full model-facing text of a package and, on an update, what changed. */
function ModelTextReview({ items }: { items: ModelText[] }) {
  const groups = new Map<string, ModelText[]>();
  for (const item of items) {
    const key = item.kind + ":" + item.group;
    groups.set(key, [...(groups.get(key) ?? []), item]);
  }
  const count = (status: ModelText["status"]) =>
    items.filter((item) => item.status === status).length;
  const total = items.reduce((sum, item) => sum + item.bytes, 0);
  return (
    <section className="panel pad stack" aria-label="Text the model will see">
      <div className="tight">
        <h2>Text the model will see</h2>
        <p>
          Everything this package adds to the model’s instructions and tool definitions, in full.{" "}
          {items.length} {items.length === 1 ? "item" : "items"} · {textSize(total)}
        </p>
        {items.some((item) => item.status) && (
          <p>
            <strong>
              {count("changed")} changed · {count("added")} added · {count("removed")} removed
            </strong>{" "}
            since the installed version
          </p>
        )}
      </div>
      {[...groups].map(([key, rows]) => (
        <div key={key} className="tight divider" role="group" aria-label={rows[0]!.group}>
          <h3>
            {MODEL_TEXT_KIND[rows[0]!.kind]} · {rows[0]!.group}
          </h3>
          {rows.map((item) => (
            <div key={item.id} className="tight" data-model-text={item.id}>
              <div className="row">
                <strong>{item.label}</strong>
                <small>{textSize(item.bytes)}</small>
                {item.status && item.status !== "same" && (
                  <span className="badge install-review-write">
                    {MODEL_TEXT_STATUS[item.status]}
                  </span>
                )}
              </div>
              {item.previous !== undefined && (
                <>
                  <small>
                    Previous · {textSize(new TextEncoder().encode(item.previous).length)}
                  </small>
                  <pre className="install-review-text" tabIndex={0}>
                    {item.previous}
                  </pre>
                </>
              )}
              {item.text !== null && (
                <>
                  {item.previous !== undefined && <small>Proposed</small>}
                  <pre className="install-review-text" tabIndex={0}>
                    {item.text}
                  </pre>
                </>
              )}
            </div>
          ))}
        </div>
      ))}
    </section>
  );
}

function ReviewDetails({
  review,
  onApprove,
  onSetDestination,
  onCancel,
  name,
}: {
  review: Review;
  name: string;
  onApprove: () => void;
  onSetDestination: (origin: string) => void;
  onCancel: () => void;
}) {
  const { candidate, prior } = review;
  const [approved, setApproved] = useState(false);
  const [copied, setCopied] = useState("");
  const heading = useRef<HTMLHeadingElement>(null);
  useEffect(() => {
    heading.current?.focus();
  }, []);
  async function copy(label: string, digest: string) {
    try {
      await navigator.clipboard.writeText(digest);
      setCopied(label + " copied.");
    } catch {
      setCopied("Copy unavailable. Select the fingerprint to copy it manually.");
    }
  }
  const groups = new Map<
    string,
    { aliases: string[]; op: Release["access"]["operations"][string]; regions: string[] }[]
  >();
  for (const [id, op] of Object.entries(candidate.access.operations)) {
    const targets = new Map<string, string[]>([[op.origin, []]]);
    for (const [region, endpoint] of Object.entries(op.regions ?? {})) {
      targets.set(endpoint.origin, [...(targets.get(endpoint.origin) ?? []), region]);
    }
    for (const [origin, regions] of targets) {
      const peers = groups.get(origin) ?? [];
      const existing = peers.find(
        (peer) =>
          apiPermission(peer.op) === apiPermission(op) &&
          JSON.stringify(peer.regions) === JSON.stringify(regions) &&
          JSON.stringify(peer.op.text?.redirect_hosts) === JSON.stringify(op.text?.redirect_hosts),
      );
      if (existing) existing.aliases.push(id);
      else peers.push({ aliases: [id], op, regions });
      groups.set(origin, peers);
    }
  }
  const origins = [...new Set([...candidate.access.origins, ...groups.keys()])];
  const writes =
    candidate.tools.some((tool) => tool.access === "write") ||
    Object.values(candidate.access.operations).some((operation) => operation.access === "write");
  const fields = candidate.access.credential.fields ?? [];
  const credential = candidate.access.credential;
  if (review.destinationField) {
    return (
      <form
        className="panel pad stack"
        aria-labelledby="plugin-review-title"
        onSubmit={(event) => {
          event.preventDefault();
          onSetDestination(String(new FormData(event.currentTarget).get("origin")));
        }}
      >
        <h1 id="plugin-review-title" ref={heading} tabIndex={-1}>
          Configure the destination
        </h1>
        {review.saved && <p>Disconnect this app before approving a different server.</p>}
        <p>
          Enter the server’s HTTPS URL. Hoot will show the exact destination and permissions before
          installing.
        </p>
        <label>
          {review.destinationField.label}
          <input
            type="url"
            name="origin"
            required
            maxLength={181}
            placeholder="https://service.example.com"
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
    <article className="stack" aria-labelledby="plugin-review-title">
      <div className="row install-review-identity">
        <PluginMark name={name} icon={candidate.icon} size={48} />
        <div className="tight">
          <small>
            Review {review.action} ·{" "}
            {appSource(review.source.startsWith("npm:") ? "npm" : review.source)}
          </small>
          <h1 id="plugin-review-title" ref={heading} tabIndex={-1}>
            {name} <span>{candidate.version}</span>
          </h1>
          {prior && (
            <p>
              Previously {prior.version} · {review.priorSource}
            </p>
          )}
          {review.source !== "Local archive" && <p>{review.source}</p>}
        </div>
      </div>
      {review.signature?.state === "verified" ? (
        <div className="notice good">
          <strong>Signature verified.</strong> This archive is signed with a key this deployment
          trusts for {review.source}. Key fingerprint <code>{review.signature.key}</code>. Review
          the capabilities and destinations before approving.
        </div>
      ) : (
        <div className="notice error">
          <strong>Unsigned archive. Publisher identity unverified.</strong>{" "}
          {review.evidence?.integrity
            ? "npm integrity and bundle hashes checked."
            : "Bundle hashes checked."}{" "}
          Compare the {review.evidence?.templateDigest ? "original archive " : ""}SHA-256 with a
          trusted copy before approving.
        </div>
      )}
      {incompatible && (
        <p className="notice error" role="alert">
          Saved settings conflict with this release. Disconnect the app before changing its setup
          fields.
        </p>
      )}
      {prior && (
        <section className="panel pad tight" aria-label="Permission changes">
          <h2>Permission changes</h2>
          {added.map(({ key, label }) => (
            <p key={key}>Added · {label}</p>
          ))}
          {removed.map(({ key, label }) => (
            <p key={key}>Removed · {label}</p>
          ))}
          {!added.length && !removed.length && <p>No permission changes</p>}
          {(JSON.stringify(prior.auth) !== JSON.stringify(candidate.auth) ||
            JSON.stringify(prior.sections) !== JSON.stringify(candidate.sections)) && (
            <p>
              <strong>Setup or sign-in requirements changed.</strong> Review the proposed setup
              below.
            </p>
          )}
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
        </section>
      )}
      <div className="install-review-columns">
        <section className="panel pad stack" aria-label="What the plugin can do">
          <div className="between actions">
            <h2>What it can do</h2>
            {writes ? (
              <span className="badge install-review-write">Can make changes</span>
            ) : (
              <Badge on>Read only</Badge>
            )}
          </div>
          {candidate.tools.length ? (
            <ul className="install-review-list">
              {candidate.tools.map((tool) => (
                <li key={tool.name} className="tight">
                  <strong>{appName(tool.name.replace(review.plugin + "_", ""))}</strong>
                  <p>{tool.description.split(" Example arguments: ")[0]}</p>
                  {writes && <small>{accessLabel(tool.access)}</small>}
                </li>
              ))}
            </ul>
          ) : (
            <p>This package adds no agent tools.</p>
          )}
          {candidate.skills.length > 0 && (
            <div className="tight divider">
              <h3>Bundled instructions</h3>
              {candidate.skills.map((skill) => (
                <div key={skill.id} className="tight">
                  <div className="row">
                    <strong>{skill.name.replaceAll("_", " ")}</strong>
                    <small>{skill.default ? "Default" : "Optional"}</small>
                  </div>
                  <p>{skill.description}</p>
                  {candidate.bodies?.[skill.id] && (
                    <AppDetailsDialog title="Read instructions">
                      <div style={{ whiteSpace: "pre-wrap" }}>{candidate.bodies[skill.id]}</div>
                    </AppDetailsDialog>
                  )}
                </div>
              ))}
            </div>
          )}
        </section>
        <section className="panel pad stack" aria-label="Destinations and credentials">
          <div className="tight">
            <h2>Destinations and credentials</h2>
            {fields.length > 0 ? (
              <p>
                Required: <strong>{fields.map((field) => field.label).join(", ")}</strong>
              </p>
            ) : (
              <p>
                {credential.kind === "none"
                  ? "No plugin credential required."
                  : "Credential type: " + appName(credential.kind)}
              </p>
            )}
          </div>
          {origins.length > 0 ? (
            <ul className="install-review-list">
              {origins.map((origin) => (
                <li key={origin} className="tight">
                  <strong>{origin}</strong>
                  {groups.has(origin) && credential.kind === "api_key" && (
                    <small>Receives the connected API credential.</small>
                  )}
                  {groups.has(origin) && credential.kind === "oauth2" && (
                    <small>Receives the OAuth access token.</small>
                  )}
                  {groups.has(origin) && credential.kind === "private_key" && (
                    <small>
                      Receives {credential.exchange ? "an exchanged token" : "a signed token"}, not
                      the private key.
                    </small>
                  )}
                  {groups.get(origin)?.map(({ aliases, op, regions }) => (
                    <div className="tight" key={aliases[0]}>
                      <p>
                        {aliases.map(appName).join(" and ")} · {accessLabel(op.access)}
                      </p>
                      <small>
                        {op.method} {op.route}
                        {op.mcp
                          ? " · MCP " +
                            (op.mcp_tool ??
                              (op.access === "read" ? "tools/list" : "tools/call (any tool)"))
                          : ""}
                        {op.argument_path && " · IDs from tool arguments"}
                        {regions.length > 0 && " · Regions: " + regions.join(", ")}
                      </small>
                      {!!op.text?.redirect_hosts.length && (
                        <small>May redirect to: {op.text.redirect_hosts.join(", ")}</small>
                      )}
                    </div>
                  ))}
                </li>
              ))}
            </ul>
          ) : (
            <p>No network destinations declared.</p>
          )}
          {candidate.access.repository && (
            <div className="tight">
              <strong>Read repository snapshots</strong>
              <small>
                {candidate.access.repository.origin}
                {candidate.access.repository.revisionRoute}
              </small>
              <small>
                {candidate.access.repository.origin}
                {candidate.access.repository.archiveRoute}
              </small>
              {candidate.access.repository.redirectOrigin && (
                <small>Archives may redirect to {candidate.access.repository.redirectOrigin}</small>
              )}
            </div>
          )}
          {credential.kind === "oauth2" && (
            <div className="tight">
              {credential.authorization_url && <p>Sign-in URL · {credential.authorization_url}</p>}
              {credential.token_url && <p>Token endpoint · {credential.token_url}</p>}
              {!!credential.scopes?.length && (
                <p>Requested scopes · {credential.scopes.join(", ")}</p>
              )}
              {!!credential.write_scopes?.length && (
                <p>Additional write scopes · {credential.write_scopes.join(", ")}</p>
              )}
            </div>
          )}
          {credential.exchange && (
            <p>
              Token exchange · {credential.exchange.origin}
              {credential.exchange.route}
            </p>
          )}
          {candidate.auth
            ?.flatMap((auth) => (auth.oauth ? [auth.oauth] : []))
            .map((oauth, index) => (
              <RegistrationDetails key={index} review={oauth} callback={review.callback} />
            ))}
          {Object.entries(candidate.access.noteLinks ?? {}).map(([url, label]) => (
            <p key={url}>
              Saved link · {label} · {url}
            </p>
          ))}
          {candidate.access.routeFields?.length ? (
            <p>Route settings · {candidate.access.routeFields.map(appName).join(", ")}</p>
          ) : null}
          <AppDetailsDialog title="Request limits and tool bindings">
            <pre style={{ whiteSpace: "pre-wrap" }}>
              {JSON.stringify(candidate.access, null, 2)}
            </pre>
            <pre style={{ whiteSpace: "pre-wrap" }}>{JSON.stringify(candidate.tools, null, 2)}</pre>
          </AppDetailsDialog>
        </section>
      </div>
      {!!review.model?.length && <ModelTextReview items={review.model} />}
      <section className="panel pad stack" aria-label="Package fingerprint and approval">
        <div className="tight">
          <h2>Verify the package</h2>
          <div className="between actions install-review-fingerprint">
            <div className="tight">
              <small>SHA-256 fingerprint</small>
              <code>{review.digest}</code>
            </div>
            <button
              className="button"
              type="button"
              onClick={() => void copy("Fingerprint", review.digest)}
            >
              Copy fingerprint
            </button>
          </div>
          {review.evidence?.templateDigest && (
            <div className="between actions install-review-fingerprint">
              <div className="tight">
                <small>Original archive SHA-256</small>
                <code>{review.evidence.templateDigest}</code>
              </div>
              <button
                className="button"
                type="button"
                onClick={() => void copy("Original fingerprint", review.evidence!.templateDigest!)}
              >
                Copy original fingerprint
              </button>
            </div>
          )}
          {copied && <small role="status">{copied}</small>}
          {review.evidence?.integrity && (
            <p>
              npm registry · Reported publisher: {review.evidence.account ?? "Unknown"} ·{" "}
              <code>{review.evidence.integrity}</code>
            </p>
          )}
          {review.evidence?.reference && <p>Release and asset · {review.evidence.reference}</p>}
          {review.evidence?.notes && <p>Release notes · {review.evidence.notes}</p>}
        </div>
        <div className="tight divider">
          <strong>
            {review.action === "install" && !prior
              ? "No channel access on install"
              : "Channel approval is separate"}
          </strong>
          <p>
            {review.action === "install" && !prior && "Choose channels after installation. "}
            Permission changes require fresh channel approval. Only supported read tools can be
            shared.
          </p>
        </div>
        <label className="row install-review-consent">
          <input
            type="checkbox"
            checked={approved}
            onChange={(e) => setApproved(e.target.checked)}
          />
          I approve these capabilities and credential destinations
        </label>
        <div className="actions">
          <button
            type="button"
            className="button primary"
            disabled={!approved || !!incompatible}
            onClick={onApprove}
          >
            Approve {review.action}
          </button>
          <button type="button" className="button" onClick={onCancel}>
            Close review
          </button>
        </div>
      </section>
    </article>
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
  const matches = inventory?.discovery?.filter(
    (item) =>
      (item.plugin === GITHUB_CODE || !isGitHubCodeMethod(item.plugin)) &&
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
  function commit(input: object, destination: "apps" | "plugins" = "plugins", archive = false) {
    void run(async () => {
      const done = await request<{ signature?: Signature } | undefined>("apps/installs", input);
      // An approved archive without a signature must not look like a signed one.
      reload(
        archive && done?.signature?.state === "unsigned"
          ? "Plugin change committed. The archive is unsigned."
          : "Plugin change committed.",
        destination,
      );
    });
  }
  if (review)
    return (
      <section className="stack plugin-install-review" aria-label="Plugin installation">
        {error != null && <Notice error={error} />}
        <fieldset className="stack" disabled={busy}>
          <ReviewDetails
            key={review.id + ":" + review.digest}
            review={review}
            name={review.candidate.name || nameFor(review.plugin)}
            onCancel={() => setReview(undefined)}
            onSetDestination={(origin) =>
              void run(async () => {
                setReview(
                  await request<Review>("apps/review", {
                    id: review.id,
                    destination: { origin, digest: review.digest },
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
                true,
              )
            }
          />
        </fieldset>
      </section>
    );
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
                  {item.source !== "embedded" &&
                    (item.signature ? (
                      <p>
                        Signature verified · Key <code>{item.signature}</code>
                      </p>
                    ) : (
                      <p>Unsigned archive · Publisher identity unverified</p>
                    ))}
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
              // The detached signature is optional here. The host decides
              // whether this deployment requires one.
              const signature = form.get("signature");
              if (!(signature instanceof File) || !signature.name)
                return stage({ kind: "local", bytes: await encode(file) });
              if (signature.size > 1024)
                throw new Error("Choose the plugin.hoot.sig file that belongs to this archive.");
              await stage({
                kind: "local",
                bytes: await encode(file),
                signature: await encode(signature),
              });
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
            <>
              <label>
                Local .hoot file
                <input required name="file" type="file" accept=".hoot" />
              </label>
              <label>
                Signature file (plugin.hoot.sig), if the publisher signs releases
                <input name="signature" type="file" accept=".sig" />
              </label>
            </>
          )}
          <button className="button primary">Review package</button>
        </form>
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
                {item.signature ? (
                  <p>
                    Signature · Verified with key <code>{item.signature}</code>
                  </p>
                ) : (
                  item.source !== "embedded" && <p>Signature · None. This archive is unsigned.</p>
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
