import { useEffect, useState } from "react";
import { SelectRow } from "./controls";
import { Notice, useDashboard } from "./shared";
import type { Channel } from "./types";

export type Writes = "off" | "ask" | "allow";
export const writeOptions: { value: Writes; label: string }[] = [
  { value: "off", label: "Off" },
  { value: "ask", label: "Ask first" },
  { value: "allow", label: "Allow" },
];
export const writeHelp: Record<Writes, string> = {
  off: "Hoot only reads.",
  ask: "The person who asked confirms every change.",
  allow:
    "Changes run without a question, also after Hoot has read something. Destructive, paid and handed-over work still asks.",
};

export function ChannelActions({ channel }: { channel: Channel }) {
  const { request, busy } = useDashboard();
  const [writes, setWrites] = useState<Writes>();
  const [saving, setSaving] = useState(false);
  const [saved, setSaved] = useState(false);
  const [error, setError] = useState<unknown>();
  useEffect(() => {
    let live = true;
    request<{ writes: Writes }>("channel/actions", { channel: channel.id })
      .then((value) => live && setWrites(value.writes))
      .catch((failure) => live && setError(failure));
    return () => {
      live = false;
    };
  }, [request, channel.id]);
  async function save(next: Writes) {
    setSaving(true);
    setSaved(false);
    setError(undefined);
    try {
      const value = await request<{ writes: Writes }>("channel/actions", {
        channel: channel.id,
        writes: next,
      });
      setWrites(value.writes);
      setSaved(true);
    } catch (failure) {
      setError(failure);
    } finally {
      setSaving(false);
    }
  }
  if (!writes) return <Notice error={error} message={error ? "" : "Loading the write setting…"} />;
  return (
    <div className="stack">
      <SelectRow
        label="Writes"
        help={writeHelp[writes]}
        value={writes}
        options={writeOptions}
        disabled={busy || saving}
        onChange={(value) => void save(value as Writes)}
      />
      <Notice error={error} message={saved ? "Write setting saved." : ""} />
    </div>
  );
}
