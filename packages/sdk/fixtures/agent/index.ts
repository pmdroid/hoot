// A cloud agent planner used only by SDK and Rust host tests. Its "provider"
// is a local fixture API, so no test ever starts a paid run. It is bundled
// into the test build and registered as a provider only under cfg(test).
//
// The fixture covers the shapes real adapters need: a client-chosen task ID
// (the host's request ID), two remote IDs in nested status paths (a task and
// its run) and a second status read that lists the run's recent items.
import { defineAgentPlugin, type TaskStatus } from "../../agents";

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
      return item.text.trim() ? { summary: item.text.slice(0, 1500) } : {};
  }
  return {};
}

function link(data: any) {
  return typeof data?.web_url === "string" ? { link: data.web_url } : {};
}

export default defineAgentPlugin("agent_fixture", {
  start: {
    // The fixture API never opens pull requests on its own.
    plan: ({ prompt, target, request_id }) => ({
      client_task_id: request_id,
      instructions: prompt,
      repository: target,
      auto_pr: false,
    }),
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
