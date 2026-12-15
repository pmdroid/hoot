import { AGENT_LIMITS, defineAgentPlugin, type TaskStatus } from "../../agents";

const STATES: Record<string, TaskStatus> = {
  QUEUED: "queued",
  RUNNING: "running",
  NEEDS_INPUT: "waiting",
  DONE: "completed",
  ERROR: "failed",
  STOPPED: "cancelled",
};

function state(data: any): TaskStatus {
  const status = STATES[data?.state];
  if (!status) throw new Error("Unknown task state");
  return status;
}

/** The newest assistant message among the run's items, never tool output. */
function summary(items: any) {
  const list = Array.isArray(items?.data) ? items.data : [];
  for (let i = list.length - 1; i >= 0; i--) {
    const item = list[i];
    if (item?.type === "message" && item.role === "assistant" && typeof item.text === "string")
      return item.text.trim() ? { summary: item.text.slice(0, AGENT_LIMITS.summary) } : {};
  }
  return {};
}

function link(data: any) {
  return typeof data?.web_url === "string" ? { link: data.web_url } : {};
}

export default defineAgentPlugin("agent_fixture", {
  start: {
    plan: ({ prompt, target, request_id }) => {
      if (!/^(?!-)[a-zA-Z0-9-]{1,39}(?<!-)\/(?!\.{1,2}$)[a-zA-Z0-9_.-]{1,100}$/.test(target))
        throw new Error("Invalid repository");
      return {
        client_task_id: request_id,
        instructions: prompt,
        repository: target,
        auto_pr: false,
      };
    },
    project: (data, { request_id }) => {
      if (data?.id !== request_id || typeof data?.run?.id !== "string")
        throw new Error("Missing task or run ID");
      return { ids: { task: data.id, run: data.run.id }, status: state(data.run), ...link(data) };
    },
  },
  status: {
    project: ([run, items]) => ({ status: state(run), ...summary(items), ...link(run) }),
  },
});
