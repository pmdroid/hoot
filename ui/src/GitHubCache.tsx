import { useState } from "react";
import { client } from "./api";
import { SaveBar, Section } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice } from "./shared";

export type GitHubCacheState = { repository: string | null; revision: number };

export function GitHubCache({
  csrf,
  channel,
  state,
  admin,
  onChanged,
}: {
  csrf: string;
  channel: string;
  state: GitHubCacheState;
  admin: boolean;
  onChanged: () => void;
}) {
  const original = state.repository ?? "";
  const [repository, setRepository] = useState(original);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<unknown>();
  const dirty = repository.trim().toLowerCase() !== original;
  useUnsavedChanges(dirty);

  async function save() {
    if (pending || !dirty) return;
    setPending(true);
    setFailure(undefined);
    try {
      await client(new AbortController().signal, csrf)(
        "channels/" + encodeURIComponent(channel) + "/github-cache",
        { revision: state.revision, repository: repository.trim() || null },
      );
      onChanged();
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  return (
    <Section title="GitHub code cache">
      {admin ? (
        <>
          <p>Hoot can read and quote source from this repository to anyone in this channel.</p>
          <label className="field">
            <span>GitHub repository</span>
            <input
              value={repository}
              placeholder="owner/repo"
              maxLength={140}
              disabled={pending}
              autoComplete="off"
              onChange={(event) => setRepository(event.target.value)}
            />
          </label>
          <p className="muted">Clear the repository and save to remove access.</p>
          {!!failure && <Notice error={failure} />}
          <SaveBar
            dirty={dirty}
            pending={pending}
            onSave={() => void save()}
            onDiscard={() => {
              setRepository(original);
              setFailure(undefined);
            }}
            saveLabel="Save repository"
          />
        </>
      ) : (
        <p>{state.repository ?? "No repository assigned."}</p>
      )}
    </Section>
  );
}
