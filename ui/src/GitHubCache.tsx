import { useState } from "react";
import { client } from "./api";
import { SaveBar, Section } from "./controls";
import { useUnsavedChanges } from "./guard";
import { Notice } from "./shared";

export type GitHubCacheState = { repositories: string[] | null; revision: number };
type Mode = "any" | "selected" | "off";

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
  const originalMode =
    state.repositories === null ? "any" : state.repositories.length ? "selected" : "off";
  const originalRepositories = state.repositories?.join("\n") ?? "";
  const [mode, setMode] = useState<Mode>(originalMode);
  const [repositoryText, setRepositoryText] = useState(originalRepositories);
  const [pending, setPending] = useState(false);
  const [failure, setFailure] = useState<unknown>();
  const dirty =
    mode !== originalMode || (mode === "selected" && repositoryText !== originalRepositories);
  useUnsavedChanges(dirty);

  async function save() {
    if (pending || !dirty) return;
    setPending(true);
    setFailure(undefined);
    const repositories = mode === "selected" ? repositoryText.split(/[\s,]+/).filter(Boolean) : [];
    try {
      await client(new AbortController().signal, csrf)(
        "channels/" + encodeURIComponent(channel) + "/github-cache",
        { revision: state.revision, mode, repositories },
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
          <label className="field">
            <span>Repository access</span>
            <select
              value={mode}
              disabled={pending}
              onChange={(event) => setMode(event.target.value as Mode)}
            >
              <option value="any">Any accessible repository</option>
              <option value="selected">Only selected repositories</option>
              <option value="off">Off</option>
            </select>
          </label>
          {mode === "any" && (
            <p>
              Hoot can share source from any public repository or any private repository the server
              token can read.
            </p>
          )}
          {mode === "selected" && (
            <>
              <label className="field">
                <span>Allowed repositories</span>
                <textarea
                  value={repositoryText}
                  placeholder="owner/repo"
                  rows={3}
                  maxLength={4600}
                  disabled={pending}
                  onChange={(event) => setRepositoryText(event.target.value)}
                />
              </label>
              <p className="muted">
                Enter one owner/repo per line. Hoot can share their source with anyone in this
                channel.
              </p>
            </>
          )}
          {!!failure && <Notice error={failure} />}
          <SaveBar
            dirty={dirty}
            pending={pending}
            onSave={() => void save()}
            onDiscard={() => {
              setMode(originalMode);
              setRepositoryText(originalRepositories);
              setFailure(undefined);
            }}
            saveLabel="Save repository access"
          />
        </>
      ) : state.repositories?.length ? (
        <ul>
          {state.repositories.map((repository) => (
            <li key={repository}>{repository}</li>
          ))}
        </ul>
      ) : (
        <p>{state.repositories === null ? "Any accessible repository" : "Off"}</p>
      )}
    </Section>
  );
}
