import { useEffect, useState } from "react";
import { ApiError } from "./api";
import { SearchField, StatusPill } from "./controls";
import { nativeId } from "./McpOAuthApps";
import { useDashboard } from "./shared";

export type ReviewedPreview = { fingerprint: string; names: string[] };
const fingerprintPattern = /^[0-9a-f]{64}$/;

export function catalogFingerprint(value: unknown): string {
  if (typeof value !== "string" || !fingerprintPattern.test(value))
    throw new Error("Invalid MCP catalog fingerprint");
  return value;
}

type Receipt = {
  id: string;
  revision: number;
  fingerprint: string;
  tool_count: number;
  read_count: number;
};

function approvalReceipt(input: unknown, revision: number): Receipt | null {
  if (input === null) return null;
  if (!input || typeof input !== "object") throw new Error("Invalid MCP approval");
  const value = input as Partial<Receipt>;
  if (
    typeof value.id !== "string" ||
    !nativeId.test(value.id) ||
    value.revision !== revision ||
    typeof value.tool_count !== "number" ||
    !Number.isSafeInteger(value.tool_count) ||
    value.tool_count < 1 ||
    value.tool_count > 512 ||
    typeof value.read_count !== "number" ||
    !Number.isSafeInteger(value.read_count) ||
    value.read_count < 0 ||
    value.read_count > value.tool_count
  )
    throw new Error("Invalid MCP approval");
  return {
    id: value.id,
    revision,
    fingerprint: catalogFingerprint(value.fingerprint),
    tool_count: value.tool_count,
    read_count: value.read_count,
  };
}

type Load = { receipt: Receipt | null } | { error: "unavailable" | "failed" };

export function McpCatalogReview({
  path,
  revision,
  preview,
  onClose,
  onDiscover,
  canDiscover,
  onInvalidatePreview,
}: {
  path: string;
  revision: number;
  preview?: ReviewedPreview;
  onClose: () => void;
  onDiscover: () => void;
  canDiscover: boolean;
  onInvalidatePreview: () => void;
}) {
  const { request, write, busy } = useDashboard();
  const [loaded, setLoaded] = useState<Load>();
  const [reload, setReload] = useState(0);
  const [notice, setNotice] = useState("");
  const [confirmRevoke, setConfirmRevoke] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    request<{ approval: unknown }>(path, undefined, controller.signal)
      .then((value) => {
        if (!controller.signal.aborted)
          setLoaded({ receipt: approvalReceipt(value.approval, revision) });
      })
      .catch((error) => {
        if (!controller.signal.aborted)
          setLoaded({
            error: error instanceof ApiError && error.status === 404 ? "unavailable" : "failed",
          });
      });
    return () => controller.abort();
  }, [path, revision, request, reload]);

  function refresh() {
    setLoaded(undefined);
    setConfirmRevoke(false);
    setReload((n) => n + 1);
  }

  function fail(error: unknown) {
    if (error instanceof ApiError && error.status === 409) {
      setNotice(
        "The connection or catalog changed. Refresh MCP status and discover the tools again before approving.",
      );
      onInvalidatePreview();
      refresh();
    } else {
      setNotice("Hoot could not confirm the request. Refresh approval status before trying again.");
      refresh();
    }
  }

  const receipt = loaded && "receipt" in loaded ? loaded.receipt : undefined;
  return (
    <section className="panel pad stack mcp-review" aria-label="MCP catalog review">
      <div className="between actions">
        <h3>Catalog review</h3>
        <button className="button" disabled={busy} onClick={onClose}>
          Close catalog review
        </button>
      </div>
      <p>
        Catalog approval records your review. It does not make tools callable or grant channel
        access.
      </p>
      {notice && <p role="status">{notice}</p>}
      {!loaded && <p role="status">Loading catalog approval…</p>}
      {loaded && "error" in loaded && (
        <div className="between actions">
          <p>
            {loaded.error === "unavailable"
              ? "Catalog approval isn’t available on this Hoot server."
              : "Hoot could not load the catalog approval."}
          </p>
          <button className="button" disabled={busy} onClick={refresh}>
            Refresh approval status
          </button>
        </div>
      )}
      {receipt && (
        <div className="stack">
          <div className="between actions">
            <strong>
              {receipt.tool_count} approved · {receipt.read_count} marked read-only
            </strong>
            <StatusPill tone="accent">Catalog approved</StatusPill>
          </div>
          {receipt.read_count === 0 && (
            <p>
              This connection can’t be shared with a channel yet. Revoke this approval, discover
              tools again, and mark the tools you’ve verified as read-only.
            </p>
          )}
          {preview && preview.fingerprint !== receipt.fingerprint && (
            <p>
              This approval is for a different catalog. Revoke it before approving the latest
              discovery.
            </p>
          )}
          {!confirmRevoke ? (
            <button
              className="button mcp-back"
              disabled={busy}
              onClick={() => setConfirmRevoke(true)}
            >
              Revoke catalog approval
            </button>
          ) : (
            <div className="actions">
              <p>This removes the saved approval for this connection.</p>
              <button className="button" disabled={busy} onClick={() => setConfirmRevoke(false)}>
                Keep approval
              </button>
              <button
                className="button"
                disabled={busy}
                onClick={() => {
                  setNotice("");
                  void write(async () => {
                    const value = await request<{ revoked: boolean }>(path + "/revoke", {
                      id: receipt.id,
                    });
                    if (value.revoked !== true) throw new Error("Revocation not confirmed");
                    setLoaded({ receipt: null });
                    setConfirmRevoke(false);
                    setNotice("Catalog approval revoked.");
                  }).catch(fail);
                }}
              >
                Confirm revoke
              </button>
            </div>
          )}
        </div>
      )}
      {receipt === null && !preview && (
        <div className="between actions">
          <p>No catalog approval. Discover the current tool list before reviewing it.</p>
          {canDiscover && (
            <button className="button" disabled={busy} onClick={onDiscover}>
              Discover for review
            </button>
          )}
        </div>
      )}
      {receipt === null && preview && (
        <Selection
          key={preview.fingerprint}
          preview={preview}
          onApprove={(selection, read_only) => {
            setNotice("");
            void write(async () => {
              const response = await request<{ approval: unknown }>(path, {
                revision,
                fingerprint: preview.fingerprint,
                selection,
                read_only,
              });
              const saved = approvalReceipt(response.approval, revision);
              const count =
                selection.mode === "all" ? preview.names.length : selection.names.length;
              if (
                !saved ||
                saved.fingerprint !== preview.fingerprint ||
                saved.tool_count !== count ||
                saved.read_count !== read_only.length
              )
                throw new Error("Unexpected catalog approval receipt");
              setLoaded({ receipt: saved });
              setNotice("Catalog approved. No channel access was granted.");
            }).catch(fail);
          }}
        />
      )}
    </section>
  );
}

type CatalogSelection = { mode: "all" } | { mode: "subset"; names: string[] };

function Selection({
  preview,
  onApprove,
}: {
  preview: ReviewedPreview;
  onApprove: (selection: CatalogSelection, reads: string[]) => void;
}) {
  const { busy } = useDashboard();
  const [mode, setMode] = useState<"all" | "subset">("all");
  const [included, setIncluded] = useState<string[]>([]);
  const [reads, setReads] = useState<string[]>([]);
  const [confirmed, setConfirmed] = useState(false);
  const [query, setQuery] = useState("");
  const [limit, setLimit] = useState(12);
  const count = mode === "all" ? preview.names.length : included.length;
  const needle = query.trim().toLowerCase();
  const matches = preview.names.filter((name) => name.toLowerCase().includes(needle));
  const toggle = (values: string[], name: string, checked: boolean) =>
    checked
      ? [...values.filter((value) => value !== name), name]
      : values.filter((value) => value !== name);
  return (
    <form
      className="stack"
      onSubmit={(event) => {
        event.preventDefault();
        if (!busy && confirmed && count)
          onApprove(mode === "all" ? { mode: "all" } : { mode: "subset", names: included }, reads);
      }}
    >
      <fieldset className="stack" disabled={busy}>
        <label>
          Tools to approve
          <select
            value={mode}
            onChange={(event) => {
              const next = event.target.value === "subset" ? "subset" : "all";
              setMode(next);
              setConfirmed(false);
              if (next === "subset")
                setReads((current) => current.filter((name) => included.includes(name)));
            }}
          >
            <option value="all">All discovered tools</option>
            <option value="subset">Selected tools only</option>
          </select>
        </label>
        <p>
          {count} selected · {reads.length} marked read-only
        </p>
        <p>
          Mark a tool read-only only after verifying that it cannot make changes. Provider hints do
          not select anything for you.
        </p>
        <SearchField
          label="Search discovered tools"
          placeholder="Find a tool"
          value={query}
          onChange={(value) => {
            setQuery(value);
            setLimit(12);
          }}
        />
        <div className="stack mcp-review-tools">
          {matches.slice(0, limit).map((name) => {
            const chosen = mode === "all" || included.includes(name);
            return (
              <div className="between actions divider" key={name}>
                <strong>{name}</strong>
                <div className="actions">
                  {mode === "subset" && (
                    <label className="row">
                      <input
                        type="checkbox"
                        aria-label={"Include " + name}
                        checked={chosen}
                        onChange={(event) => {
                          const checked = event.target.checked;
                          setIncluded((current) => toggle(current, name, checked));
                          if (!checked)
                            setReads((current) => current.filter((item) => item !== name));
                          setConfirmed(false);
                        }}
                      />{" "}
                      Include
                    </label>
                  )}
                  <label className="row">
                    <input
                      type="checkbox"
                      aria-label={"Mark " + name + " read-only"}
                      disabled={!chosen}
                      checked={reads.includes(name)}
                      onChange={(event) => {
                        const checked = event.target.checked;
                        setReads((current) => toggle(current, name, checked));
                        setConfirmed(false);
                      }}
                    />{" "}
                    Read-only
                  </label>
                </div>
              </div>
            );
          })}
          {!matches.length && <p>No matching tools.</p>}
          {matches.length > limit && (
            <button className="button mcp-back" type="button" onClick={() => setLimit(limit + 12)}>
              Show more tools
            </button>
          )}
        </div>
        <label className="row">
          <input
            type="checkbox"
            checked={confirmed}
            onChange={(event) => setConfirmed(event.target.checked)}
          />
          I reviewed the selected tools and verified any read-only classifications.
        </label>
        <button className="button primary mcp-back" disabled={!confirmed || !count}>
          Approve catalog
        </button>
      </fieldset>
    </form>
  );
}
