import { useContext, useEffect, useState } from "react";
import { GitHubCache, type GitHubCacheState } from "./GitHubCache";
import { Section, SelectRow } from "./controls";
import { GuardContext } from "./guard";
import { Notice, useDashboard } from "./shared";

type RepositoryPage = { repositories: string[]; next_page: number | null };

export function GitHubRepositoryAccess({
  provider,
  connected,
}: {
  provider: string;
  connected: boolean;
}) {
  const { request, session, settings, signal } = useDashboard();
  const guard = useContext(GuardContext);
  const channels = settings.channels ?? [];
  const [channel, setChannel] = useState(channels[0]?.id ?? "");
  const [policy, setPolicy] = useState<{ channel: string; state: GitHubCacheState }>();
  const [policyError, setPolicyError] = useState<unknown>();
  const [notice, setNotice] = useState("");
  const [repos, setRepos] = useState<string[]>([]);
  const [page, setPage] = useState<number | null>(1);
  const [next, setNext] = useState<number | null>(null);
  const [attempt, setAttempt] = useState(0);
  const [error, setError] = useState<unknown>();

  useEffect(() => {
    if (!connected || page === null) return;
    const controller = new AbortController();
    request<RepositoryPage>("apps/setup/" + provider + "/repositories", { page }, controller.signal)
      .then((data) => {
        setRepos((current) => [...new Set([...current, ...data.repositories])]);
        setNext(data.next_page);
        setPage(null);
      })
      .catch((error) => {
        if (!controller.signal.aborted && !signal.aborted) setError(error);
      });
    return () => controller.abort();
  }, [attempt, connected, page, provider, request, signal]);

  useEffect(() => {
    if (!channel || !connected) return;
    const controller = new AbortController();
    request<GitHubCacheState>(
      "channels/" + encodeURIComponent(channel) + "/github-cache",
      undefined,
      controller.signal,
    )
      .then((state) => setPolicy({ channel, state }))
      .catch((error) => {
        if (!controller.signal.aborted && !signal.aborted) setPolicyError(error);
      });
    return () => controller.abort();
  }, [channel, connected, request, signal]);

  if (!connected)
    return (
      <Section title="Repositories">
        <p>Connect GitHub Code to browse repositories.</p>
      </Section>
    );

  const state = policy?.channel === channel ? policy.state : undefined;
  return (
    <Section title="Repositories">
      {channels.length > 0 && (
        <SelectRow
          label="Slack channel"
          value={channel}
          options={channels.map(({ id, name }) => ({ value: id, label: "#" + name }))}
          onChange={(value) => {
            if (guard?.dirty && !window.confirm("Discard unsaved repository access changes?"))
              return;
            setPolicyError(undefined);
            setNotice("");
            setChannel(value);
          }}
        />
      )}
      {state && session.csrf ? (
        <GitHubCache
          key={channel + ":" + state.revision}
          csrf={session.csrf}
          channel={channel}
          state={state}
          admin
          repositoryChoices={repos}
          onChanged={(state) => {
            setPolicy((current) => (current?.channel === channel ? { channel, state } : current));
            setNotice("Repository access saved.");
          }}
        />
      ) : (
        <>
          {channel &&
            (policyError ? (
              <Notice error={policyError} />
            ) : (
              <p role="status">Loading repository access…</p>
            ))}
          {!!repos.length && (
            <ul>
              {repos.map((name) => (
                <li key={name}>{name}</li>
              ))}
            </ul>
          )}
        </>
      )}
      {notice && <p role="status">{notice}</p>}
      {!!error && (
        <>
          <Notice error={error} />
          <button
            type="button"
            className="button"
            onClick={() => {
              setError(undefined);
              setAttempt((current) => current + 1);
            }}
          >
            Retry loading repositories
          </button>
        </>
      )}
      {page !== null && !error && <p role="status">Loading repositories…</p>}
      {page === null && repos.length === 0 && (
        <p>No repositories are available through this connection.</p>
      )}
      {next !== null && page === null && (
        <button type="button" className="button" onClick={() => setPage(next)}>
          Load more repositories
        </button>
      )}
    </Section>
  );
}
