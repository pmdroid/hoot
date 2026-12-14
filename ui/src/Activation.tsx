import { useEffect, useState, type FormEvent } from "react";
import { names, Badge, Guide, Mark, Notice, Preview, sourceName, useDashboard } from "./shared";
import type { Channel, Provider, Settings } from "./types";

function ConnectionSummary({ provider, value }: { provider: Provider; value: string | undefined }) {
  const { navigate, busy } = useDashboard();
  return (
    <div className="row selection">
      <Mark name={provider} />
      <div className="tight grow">
        <strong>{names[provider]}</strong>
        <small>{value || "Setup required"}</small>
      </div>
      <button type="button" className="link" disabled={busy} onClick={() => navigate(provider)}>
        {value ? "Edit" : "Set up"}
      </button>
    </div>
  );
}

export function Activation() {
  const { settings, busy } = useDashboard();
  const channels = settings.channels ?? [];
  const [id, setId] = useState(
    () => sessionStorage.getItem("hoot-channel") ?? settings.channel ?? "",
  );
  useEffect(() => {
    sessionStorage.removeItem("hoot-channel");
  }, []);
  return (
    <div className="stack">
      {(channels.length > 0 || id) && (
        <section className="panel pad stack">
          <div className="between">
            <h2>Slack channels</h2>
            <button className="button" disabled={busy} onClick={() => setId("")}>
              Add channel
            </button>
          </div>
          {channels.map((c) => (
            <div className="row selection" key={c.id}>
              <div className="grow tight">
                <strong>#{c.name}</strong>
                <small>
                  {c.id} · {c.active ? c.reply_mode : "Paused"}
                  {c.active && c.pending_sources.length
                    ? " · " + c.pending_sources.length + " unshared"
                    : ""}
                </small>
              </div>
              <button className="link" disabled={busy || id === c.id} onClick={() => setId(c.id)}>
                {id === c.id ? "Selected" : "Review"}
              </button>
            </div>
          ))}
        </section>
      )}
      <ChannelEditor key={id} channel={id} />
    </div>
  );
}

function ChannelEditor({ channel }: { channel: string }) {
  const { settings, request, signal, write, navigate, pause, busy } = useDashboard();
  const { revision, sentry, openrouter } = settings;
  const [verified, setVerified] = useState<Channel | null>(null);
  const selected = settings.channels?.find((c) => c.id === (verified?.id ?? channel));
  const active = selected?.active ?? (settings.active && channel === settings.channel);
  const sources = (["sentry", "linear", "github", "datadog"] as const).filter((p) => settings[p]);
  const [excluded, setExcluded] = useState<Provider[]>(selected?.pending_sources ?? []);
  const [channels, setChannels] = useState<Channel[]>([]);
  const [choice, setChoice] = useState("");
  const [channelId, setChannelId] = useState(channel || "");
  const responseMode =
    selected?.reply_mode ??
    (channel && channel === settings.channel ? settings.reply_mode : "mentions");
  const [loading, setLoading] = useState(true);
  const [verifying, setVerifying] = useState(false);
  const [activating, setActivating] = useState(false);
  const [listError, setListError] = useState<unknown>();
  const [error, setError] = useState<unknown>();

  useEffect(() => {
    let current = true;
    async function loadChannels() {
      try {
        if (channel) {
          const item = await request<Channel>("channel", { channel });
          if (current) setVerified(item);
        } else {
          const data = await request<{ channels: Channel[] }>("channels");
          if (!current) return;
          setChannels(
            data.channels.filter(
              (item) => !settings.channels?.some((c) => c.active && c.id === item.id),
            ),
          );
          const present = data.channels.some((item) => item.id === channel);
          setChoice(!channel ? "choose" : present ? channel : "");
        }
      } catch (reason) {
        if (current && !signal.aborted) setListError(reason);
      } finally {
        if (current) setLoading(false);
      }
    }
    void loadChannels();
    return () => {
      current = false;
    };
  }, [request, signal, settings.channels, channel]);

  function change(id: string) {
    setChannelId(id);
    setVerified(null);
    setError(undefined);
  }

  async function verify(id: string) {
    setVerifying(true);
    setError(undefined);
    try {
      const item = await request<Channel>("channel", { channel: id });
      if (!signal.aborted) {
        setVerified(item);
        setExcluded(settings.channels?.find((c) => c.id === item.id)?.pending_sources ?? []);
      }
    } catch (reason) {
      if (!signal.aborted) setError(reason);
    } finally {
      setVerifying(false);
    }
  }

  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (!busy && !loading && !verifying && !verified && channelId) void verify(channelId.trim());
  }

  function select(id: string) {
    setChoice(id);
    change(id);
    if (id) void verify(id);
  }

  async function activate(addSource?: Provider) {
    if (!verified || busy || activating) return;
    setActivating(true);
    setError(undefined);
    try {
      const data = await write(() =>
        request<Settings>("settings/activate", {
          revision,
          channel: verified.id,
          add_source: addSource,
          sources:
            !addSource && excluded.length
              ? sources.filter((p) => !excluded.includes(p))
              : undefined,
        }),
      );
      if (!signal.aborted) {
        if (addSource)
          navigate("activation", names[addSource] + " added to #" + verified.name + ".", data);
        else navigate("home", "Hoot is active. Mention @Hoot in the selected Slack channel.", data);
      }
    } catch (reason) {
      if (!signal.aborted) setError(reason);
    } finally {
      setActivating(false);
    }
  }

  async function pauseChannel() {
    try {
      const data = await write(() =>
        request<Settings>("settings/pause-channel", { channel: verified?.id ?? channel, revision }),
      );
      navigate("home", "Hoot paused in " + (verified?.id ?? channel) + ".", data);
    } catch (reason) {
      if (!signal.aborted) setError(reason);
    }
  }

  const manual = !channels.length || !choice;
  const pending = active ? (selected?.pending_sources ?? settings.pending_sources ?? []) : [];
  const hasSource = settings.github || sentry || settings.linear || settings.datadog;
  const ready = sources.some((p) => !excluded.includes(p)) && openrouter;
  return (
    <div className="grid">
      <section className="panel pad stack">
        <div className="between">
          <h2>Team replies</h2>
          <Badge on={active}>{active ? "Active" : "Paused"}</Badge>
        </div>
        {active ? (
          <div className="tight">
            <strong>{verified ? "#" + verified.name : "Internal public channel"}</strong>
            <code>{verified?.id ?? channel}</code>
          </div>
        ) : (
          <small>Invite @Hoot to an internal public Slack channel first.</small>
        )}
        <Guide provider="slack" />
        <Notice
          error={listError}
          message={
            loading
              ? active
                ? "Checking the current channel…"
                : "Loading internal channels…"
              : !channel && !channels.length
                ? "No channels found. Invite @Hoot in Slack and enter the channel ID."
                : ""
          }
        />
        {!active && !loading && (!channel || !verified) && (
          <form className="stack" autoComplete="off" onSubmit={submit}>
            <fieldset className="stack" disabled={busy || verifying}>
              {!!channels.length && (
                <label className="tight">
                  Internal public channel
                  <select
                    aria-label="Internal public channel"
                    value={choice}
                    onChange={(e) => select(e.target.value)}
                  >
                    <option value="choose" disabled>
                      Choose a channel…
                    </option>
                    {channels.map((item) => (
                      <option key={item.id} value={item.id}>
                        #{item.name} · {item.id}
                      </option>
                    ))}
                    <option value="">Enter a channel ID…</option>
                  </select>
                </label>
              )}
              {manual && (
                <label className="tight">
                  Slack channel ID
                  <input
                    autoFocus={!!channels.length}
                    required
                    autoComplete="off"
                    spellCheck={false}
                    placeholder="Slack channel ID"
                    pattern="C[A-Z0-9]+"
                    maxLength={64}
                    title="Use the channel ID from Slack, beginning with C."
                    value={channelId}
                    onChange={(e) => change(e.target.value)}
                  />
                  <small>In Slack, open the channel details and copy its ID.</small>
                </label>
              )}
            </fieldset>
            {!verified && (manual || choice !== "choose") && (
              <button type="submit" className="button" disabled={busy || verifying}>
                Verify channel
              </button>
            )}
          </form>
        )}
        <div className="tight">
          {verified && !active && (
            <code>
              #{verified.name} · {verified.id}
            </code>
          )}
          <strong>
            Full members in {verified ? "#" + verified.name : "the selected channel"} can ask @Hoot
          </strong>
          <p>
            Answers stay in the shared Slack thread. Everyone who can read the channel history,
            including future members, can see answers from shared apps.{" "}
            {!active && "Choose which sources to share below."}
          </p>
        </div>
        {responseMode && <small>Channel response mode · {responseMode}</small>}
        {responseMode === "mentions" && (
          <p>
            Hoot replies only when mentioned. To enable Smart mode, a Hoot admin can say “@Hoot
            follow this channel” and confirm in Slack.
          </p>
        )}
        {responseMode === "smart" && (
          <p>
            Smart mode sends eligible human messages and replies to OpenRouter, even without a
            mention. Hoot replies only when useful. This can increase costs. Anyone in the shared
            audience can say “stop reading this channel” to switch to mentions only.
          </p>
        )}
        {!active && sources.length > 0 && (
          <fieldset className="stack" disabled={busy}>
            <legend>Share with this channel</legend>
            {sources.map((p) => (
              <label key={p} className="row">
                <input
                  type="checkbox"
                  style={{ width: "auto" }}
                  checked={!excluded.includes(p)}
                  onChange={(e) =>
                    setExcluded(
                      e.target.checked ? excluded.filter((x) => x !== p) : [...excluded, p],
                    )
                  }
                />{" "}
                {names[p]}
              </label>
            ))}
          </fieldset>
        )}
        {settings.linear_writes && !(active ? pending : excluded).includes("linear") && (
          <strong>Any eligible participant can confirm Linear writes in this channel.</strong>
        )}
        {sentry && !pending.includes("sentry") && (
          <ConnectionSummary provider="sentry" value={sourceName(sentry)} />
        )}
        {!hasSource && (
          <button type="button" className="button" onClick={() => navigate("apps")}>
            Choose a data source
          </button>
        )}
        <ConnectionSummary provider="openrouter" value={openrouter?.model} />
        {settings.github && !pending.includes("github") && (
          <ConnectionSummary provider="github" value={settings.github} />
        )}
        {settings.github && !openrouter?.tools && (
          <small>Choose a tool-capable OpenRouter model for GitHub questions.</small>
        )}
        {settings.linear && !pending.includes("linear") && (
          <ConnectionSummary provider="linear" value={settings.linear} />
        )}
        {settings.datadog && !pending.includes("datadog") && (
          <ConnectionSummary provider="datadog" value={settings.datadog} />
        )}
        {(settings.linear || settings.datadog) && !openrouter?.tools && (
          <small>
            For text-only models use @Hoot linear ENG-42 or @Hoot datadog with a connected app.
          </small>
        )}
        {pending.map((provider) => (
          <div key={provider} className="stack selection">
            <strong>{names[provider]} · Not shared</strong>
            <small>
              {provider === "sentry" && sentry
                ? sourceName(sentry)
                : provider === "github"
                  ? settings.github
                  : provider === "linear"
                    ? settings.linear
                    : settings.datadog}
            </small>
            {provider === "linear" && settings.linear_writes && (
              <strong>Participants can confirm Linear changes.</strong>
            )}
            <small>
              Adding this source keeps the channel active and starts fresh thread context. Pending
              replies and proposals expire.
            </small>
            <button
              type="button"
              className="button primary"
              disabled={busy || !verified || activating}
              onClick={() => activate(provider)}
            >
              Add {names[provider]} to {verified ? "#" + verified.name : "channel"}
            </button>
          </div>
        ))}
        {active ? (
          <button className="button pause" disabled={busy} onClick={pauseChannel}>
            Pause this channel
          </button>
        ) : !hasSource || !openrouter ? (
          <small>Connect OpenRouter and at least one data source before activating.</small>
        ) : null}
        <Notice
          error={error}
          message={
            activating
              ? "Checking Slack and connected apps…"
              : verifying
                ? "Verifying channel membership…"
                : ""
          }
        />
        {!active && verified && (
          <button
            type="button"
            className="button primary"
            disabled={!ready || busy || activating}
            onClick={() => activate()}
          >
            Activate Hoot →
          </button>
        )}
        {activating && !active && (
          <button type="button" className="button pause" onClick={pause}>
            Cancel activation and pause Hoot
          </button>
        )}
      </section>
      <Preview />
    </div>
  );
}
