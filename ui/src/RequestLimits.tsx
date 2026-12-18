import { useEffect, useState } from "react";
import { SaveBar, Section, SelectRow } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice, useDashboard } from "./shared";

type Limits = {
  revision: number;
  cost_micros: number | null;
  timeout_secs: number | null;
  max_cost_micros: number;
  max_timeout_secs: number;
  effective_cost_micros: number;
  effective_timeout_secs: number;
};

const endpoint = "workspace/request-limits";
const costLabel = (n: number) => "$" + (n / 1_000_000).toFixed(2);
function choices(
  max: number,
  options: number[],
  label: (n: number) => string,
  stored: number | null,
) {
  return [
    { label: "Server default (" + label(max) + ")", value: "" },
    ...Array.from(new Set(options.concat(stored == null ? [] : [stored])))
      .sort((a, b) => a - b)
      .map((n) => ({
        value: String(n),
        label: label(n) + (n > max ? " (above server limit)" : ""),
        disabled: n > max,
      })),
  ];
}

export function RequestLimits() {
  const { request } = useDashboard();
  const [saved, setSaved] = useState<Limits>();
  const [cost, setCost] = useState("");
  const [timeout, setTimeout] = useState("");
  const [failure, setFailure] = useState<unknown>();
  const [pending, setPending] = useState(false);
  const [notice, setNotice] = useState("");
  const [reload, setReload] = useState(0);
  const dirty =
    !!saved &&
    (cost !== String(saved.cost_micros ?? "") || timeout !== String(saved.timeout_secs ?? ""));
  useUnsavedChanges(dirty);

  function apply(result: Limits) {
    setSaved(result);
    setCost(String(result.cost_micros ?? ""));
    setTimeout(String(result.timeout_secs ?? ""));
  }

  useEffect(() => {
    const abort = new AbortController();
    request<Limits>(endpoint, undefined, abort.signal)
      .then((result) => {
        if (!abort.signal.aborted) apply(result);
      })
      .catch((error) => {
        if (!abort.signal.aborted) setFailure(error);
      });
    return () => abort.abort();
  }, [request, reload]);

  async function save() {
    if (!saved || pending || !dirty) return;
    setPending(true);
    setFailure(undefined);
    setNotice("");
    try {
      apply(
        await request<Limits>(endpoint, {
          revision: saved.revision,
          cost_micros: cost ? Number(cost) : null,
          timeout_secs: timeout ? Number(timeout) : null,
        }),
      );
      setNotice("Request limits saved.");
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  return (
    <Section title="Request limits">
      <p>
        Set lower limits for model attempts during interactive investigations. Effort selection,
        triage and background work are unaffected.
      </p>
      <SelectRow
        label="Reasoning effort"
        value="automatic"
        options={[{ label: "Automatic", value: "automatic" }]}
        disabled
        reason="Hoot sets effort from each request; it is not a workspace override."
        onChange={() => {}}
      />
      {!!failure && <Notice error={failure} />}
      {!saved && !failure && <p role="status">Loading request limits…</p>}
      {!!failure && (
        <button
          type="button"
          className="button"
          disabled={pending || dirty}
          onClick={() => {
            setFailure(undefined);
            setReload((value) => value + 1);
          }}
        >
          Reload request limits
        </button>
      )}
      {saved && (
        <>
          <SelectRow
            label="Spend per request"
            value={cost}
            onChange={setCost}
            disabled={pending}
            help={"Model attempt cap. Effective: " + costLabel(saved.effective_cost_micros) + "."}
            options={choices(
              saved.max_cost_micros,
              [100_000, 250_000, 500_000, 1_000_000, 2_000_000],
              costLabel,
              saved.cost_micros,
            )}
          />
          <SelectRow
            label="Chat timeout"
            value={timeout}
            onChange={setTimeout}
            disabled={pending}
            help={"Maximum per model attempt. Effective: " + saved.effective_timeout_secs + " s."}
            options={choices(
              saved.max_timeout_secs,
              [5, 10, 15, 30, 60, 120],
              (n) => n + " s",
              saved.timeout_secs,
            )}
          />
          {notice && <p role="status">{notice}</p>}
          <SaveBar
            dirty={dirty}
            pending={pending}
            onSave={() => void save()}
            onDiscard={() => {
              apply(saved);
              setNotice("");
            }}
            discardLabel="Discard changes"
          />
        </>
      )}
    </Section>
  );
}
