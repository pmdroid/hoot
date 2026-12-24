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
  repositoryChoices,
}: {
  csrf: string;
  channel: string;
  state: GitHubCacheState;
  admin: boolean;
  onChanged: (state: GitHubCacheState) => void;
  repositoryChoices?: string[];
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
  const selected = repositoryText.split(/[\s,]+/).filter(Boolean);
  const choices = repositoryChoices && [
    ...new Set([...repositoryChoices, ...(mode === "selected" ? selected : [])]),
  ];
  useUnsavedChanges(dirty);

  async function save() {
    if (pending || !dirty) return;
    setPending(true);
    setFailure(undefined);
    const repositories = mode === "selected" ? selected : [];
    try {
      const updated = await client(new AbortController().signal, csrf)<GitHubCacheState>(
        "channels/" + encodeURIComponent(channel) + "/github-cache",
        { revision: state.revision, mode, repositories },
      );
      onChanged(updated);
    } catch (error) {
      setFailure(error);
    } finally {
      setPending(false);
    }
  }

  const form = (
    <>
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
            <p>Hoot can share source from any repository its connected providers can read.</p>
          )}
          {choices &&
            choices.length > 0 &&
            (mode === "selected" ? (
              <fieldset className="stack" disabled={pending}>
                <legend>Choose repositories for this channel</legend>
                {choices.map((name) => (
                  <label key={name} className="choice">
                    <input
                      type="checkbox"
                      checked={selected.includes(name)}
                      disabled={selected.length >= 32 && !selected.includes(name)}
                      onChange={(event) =>
                        setRepositoryText(
                          (event.target.checked
                            ? [...selected, name]
                            : selected.filter((item) => item !== name)
                          )
                            .sort()
                            .join("\n"),
                        )
                      }
                    />
                    {name}
                  </label>
                ))}
              </fieldset>
            ) : (
              <ul>
                {choices.map((name) => (
                  <li key={name}>{name}</li>
                ))}
              </ul>
            ))}
          {mode === "selected" && !choices && (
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
            blocked={
              choices && mode === "selected" && !selected.length
                ? "Choose at least one repository."
                : undefined
            }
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
    </>
  );
  return repositoryChoices ? form : <Section title="Repository cache">{form}</Section>;
}
