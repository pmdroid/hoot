import { useEffect, useState } from "react";
import type { Request } from "./types";

type Project = {
  channel: string;
  root: string;
  version: string;
  state: "active" | "paused" | "ended";
  quiet: boolean;
  until: string | null;
  board: { goal: string; decisions: string[]; tasks: { text: string; done: boolean }[] };
};

export const projectDescription = "Shared Slack threads in channels you belong to.";

export function Projects({ request, channel }: { request: Request; channel?: string }) {
  const [items, setItems] = useState<Project[]>();
  const [failure, setFailure] = useState(false);
  const [revision, setRevision] = useState(0);
  const [pending, setPending] = useState(false);
  useEffect(() => {
    const controller = new AbortController();
    request<Project[]>("projects", undefined, controller.signal)
      .then(setItems)
      .catch(() => {
        if (!controller.signal.aborted) setFailure(true);
      });
    return () => controller.abort();
  }, [request, revision]);

  async function change(item: Project, action: "end" | "forget") {
    // A channel-scoped view can only act on that channel's project.
    if (channel && item.channel !== channel) return;
    const detail =
      action === "end"
        ? "End project participation and return to channel rules? The project remains available until expiry or forget."
        : "Permanently forget the project and Hoot’s thread history? Slack keeps its messages.";
    if (!window.confirm(item.board.goal + "\n" + detail)) return;
    setPending(true);
    setItems(undefined);
    try {
      await request("projects", { version: item.version, change: action });
      setRevision((n) => n + 1);
    } catch {
      setFailure(true);
    } finally {
      setPending(false);
    }
  }

  const visible = items?.filter((item) => !channel || item.channel === channel);
  return (
    <section className="stack" aria-label="Projects">
      <p>
        To start, mention Hoot in Slack and say “Keep this thread as our checkout migration
        project.” Ask there to update tasks, pause or resume. Hoot can only reply to messages Slack
        delivers.
      </p>
      {failure ? (
        <div role="alert">
          Could not verify the current projects.{" "}
          <button
            onClick={() => {
              setFailure(false);
              setRevision((n) => n + 1);
            }}
          >
            Reload projects
          </button>
        </div>
      ) : !items ? (
        <p role="status">{pending ? "Saving…" : "Loading projects…"}</p>
      ) : !visible?.length ? (
        <p>{channel ? "No projects visible in this channel." : "No projects visible."}</p>
      ) : (
        visible.map((item) => (
          <article key={item.version} className="panel stack">
            <h2>{item.board.goal}</h2>
            <p>
              <a
                href={
                  "https://slack.com/archives/" + item.channel + "/p" + item.root.replace(".", "")
                }
              >
                Open thread in {item.channel}
              </a>{" "}
              · {item.state}
              {item.quiet ? " · Quiet" : ""} ·{" "}
              {item.until
                ? "Retained until " + new Date(item.until).toLocaleString()
                : "Indefinite retention"}
            </p>
            {item.board.decisions.length > 0 && (
              <div>
                <h3>Decisions</h3>
                <ol>
                  {item.board.decisions.map((text, i) => (
                    <li key={i}>{text}</li>
                  ))}
                </ol>
              </div>
            )}
            {item.board.tasks.length > 0 && (
              <div>
                <h3>Tasks</h3>
                <ol>
                  {item.board.tasks.map((task, i) => (
                    <li key={i}>
                      {task.done ? "Done" : "Open"} · {task.text}
                    </li>
                  ))}
                </ol>
              </div>
            )}
            <div className="row">
              {item.state !== "ended" && (
                <button onClick={() => change(item, "end")}>End project</button>
              )}
              <button className="danger" onClick={() => change(item, "forget")}>
                Forget project
              </button>
            </div>
          </article>
        ))
      )}
    </section>
  );
}
