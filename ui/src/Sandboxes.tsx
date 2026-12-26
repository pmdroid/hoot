import { useEffect, useState } from "react";
import { Section } from "./controls";
import { Notice, useDashboard } from "./shared";

type Vm = {
  id: string;
  host: string;
  channel: string;
  channel_name: string | null;
  actor: string | null;
  kind: "chat" | "implementer" | "preview";
  mode: string;
  state: "starting" | "running" | "stopping";
  /** The process that owns the VM still sends figures. */
  reporting: boolean;
  age_ms: number;
  left_ms: number | null;
  /** How long a preview stays up without a visit. */
  idle_left_ms: number | null;
  vcpus: number | null;
  cpu_percent: number | null;
  memory_bytes: number | null;
  memory_limit_bytes: number | null;
  disk_bytes: number | null;
  disk_limit_bytes: number | null;
};

type View = { sandboxes: Vm[]; truncated: boolean };

const kinds = { chat: "Chat reply", implementer: "Background job", preview: "Preview link" };
const states = { starting: "Starting", running: "Running", stopping: "Stopping" };
const REFRESH_MS = 10_000;

function duration(ms: number | null) {
  if (ms == null) return "–";
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return seconds + " s";
  const minutes = Math.round(seconds / 60);
  if (minutes < 60) return minutes + " min";
  const rest = minutes % 60;
  return Math.floor(minutes / 60) + " h" + (rest ? " " + rest + " min" : "");
}

function size(bytes: number) {
  const mib = bytes / 2 ** 20;
  return mib < 1024 ? Math.round(mib) + " MiB" : +(mib / 1024).toFixed(1) + " GiB";
}

function used(bytes: number | null, limit: number | null) {
  if (bytes == null) return "–";
  return limit == null ? size(bytes) : size(bytes) + " of " + size(limit);
}

function cpu(vm: Vm) {
  if (vm.cpu_percent == null || vm.vcpus == null) return "–";
  const share = Math.round(vm.cpu_percent) + "% of " + vm.vcpus;
  return share + (vm.vcpus === 1 ? " CPU" : " CPUs");
}

/**
 * The sandbox VMs of every Hoot host, for workspace admins. The host sends
 * identifiers and figures only, never commands, output or preview links.
 */
export function Sandboxes() {
  const { request } = useDashboard();
  const [view, setView] = useState<View>();
  const [failure, setFailure] = useState<unknown>();
  const [loading, setLoading] = useState(true);
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const abort = new AbortController();
    let next: number | undefined;
    request<View>("workspace/sandboxes", undefined, abort.signal)
      .then((result) => {
        if (abort.signal.aborted) return;
        setView(result);
        setFailure(undefined);
        next = window.setTimeout(() => setReload((value) => value + 1), REFRESH_MS);
      })
      .catch((error) => {
        if (!abort.signal.aborted) setFailure(error);
      })
      .finally(() => {
        if (!abort.signal.aborted) setLoading(false);
      });
    return () => {
      abort.abort();
      window.clearTimeout(next);
    };
  }, [request, reload]);

  const vms = view?.sandboxes ?? [];
  return (
    <Section
      title="Running sandboxes"
      actions={
        <button
          type="button"
          className="button"
          disabled={loading}
          onClick={() => {
            setLoading(true);
            setReload((value) => value + 1);
          }}
        >
          Refresh
        </button>
      }
    >
      <p>
        Every sandbox VM that is up now. Time left is the longest a VM can stay; most stop sooner,
        when their work ends. Commands and output are never shown here.
      </p>
      {!!failure && <Notice error={failure} />}
      {!view && !failure && <p role="status">Loading sandboxes…</p>}
      {view && vms.length === 0 && <p className="muted">No sandbox is running.</p>}
      {vms.length > 0 && (
        <div className="queue-scroll">
          <table className="queue-table">
            <caption>Sandbox VMs</caption>
            <thead>
              <tr>
                <th scope="col">VM</th>
                <th scope="col">Member</th>
                <th scope="col">Channel</th>
                <th scope="col">Used by</th>
                <th scope="col">State</th>
                <th scope="col">Age</th>
                <th scope="col">Time left</th>
                <th scope="col">CPU</th>
                <th scope="col">Memory</th>
                <th scope="col">Disk</th>
                <th scope="col">Host</th>
              </tr>
            </thead>
            <tbody>
              {vms.map((vm) => (
                <tr key={vm.id}>
                  <th scope="row">
                    <code>{vm.id.slice(0, 8)}</code>
                  </th>
                  <td>{vm.actor ? <code>{vm.actor}</code> : "–"}</td>
                  <td>{vm.channel_name ? "#" + vm.channel_name : vm.channel}</td>
                  <td>{kinds[vm.kind] ?? vm.kind}</td>
                  <td>{vm.reporting ? (states[vm.state] ?? vm.state) : "Not reporting"}</td>
                  <td>{duration(vm.age_ms)}</td>
                  <td>
                    {duration(vm.left_ms)}
                    {vm.idle_left_ms != null && ` (${duration(vm.idle_left_ms)} if not visited)`}
                  </td>
                  <td>{cpu(vm)}</td>
                  <td>{used(vm.memory_bytes, vm.memory_limit_bytes)}</td>
                  <td>{used(vm.disk_bytes, vm.disk_limit_bytes)}</td>
                  <td>
                    <code>{vm.host}</code>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      {vms.some((vm) => !vm.reporting) && (
        <p className="muted">
          A VM is not reporting when its host stopped or lost the database. Its row clears when Hoot
          starts on that host again.
        </p>
      )}
      {view?.truncated && (
        <p className="muted">Only the first {vms.length} sandboxes are listed.</p>
      )}
    </Section>
  );
}
