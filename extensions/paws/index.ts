import { defineHttpPlugin } from "@pmdroid/hoot";

export const statuses = [
  "delegated",
  "not_started",
  "planning",
  "queued",
  "running",
  "paused",
  "awaiting_input",
  "recovering",
  "verifying",
  "failed",
  "merge_queue",
  "manual",
  "completed",
  "merged",
  "cancelled",
] as const;

function issueKey(value: unknown): string {
  const key = typeof value === "string" ? value : "";
  const digits = /^[A-Z][A-Z0-9_]{0,31}-([1-9][0-9]{0,9})$/.exec(key)?.[1];
  if (!digits || Number(digits) > 2147483647) throw new Error("Invalid issue key");
  return key;
}

export const linearLink =
  /^https:\/\/linear\.app\/[a-zA-Z0-9_-]{1,100}\/issue\/[A-Z][A-Z0-9_]{0,31}-[1-9][0-9]{0,9}$/;

function issue(data: unknown, expected?: string) {
  if (typeof data !== "object" || data === null) throw new Error("Invalid Paws issue");
  const { identifier, status, url } = data as Record<string, unknown>;
  const key = issueKey(identifier);
  if ((expected && key !== expected) || !statuses.some((s) => s === status)) {
    throw new Error("Unexpected Paws issue");
  }
  if (
    url !== null &&
    (typeof url !== "string" || !linearLink.test(url) || !url.endsWith("/" + key))
  ) {
    throw new Error("Invalid Paws issue link");
  }
  return { identifier: key, status, url };
}

const hostOnly = () => {
  throw new Error("Host-only account linking");
};

export default defineHttpPlugin("paws", {
  link_start: { plan: hostOnly, project: hostOnly },
  link_exchange: { plan: hostOnly, project: hostOnly },
  link_current: { plan: hostOnly, project: hostOnly },
  link_revoke: { plan: hostOnly, project: hostOnly },
  connection: {
    project: (data) => {
      if (data?.ok !== true) throw new Error("Paws rejected the integration token");
      return { valid: true };
    },
  },
  status: {
    // The HTTP broker fills the reviewed route from the model argument.
    project: (data, args) => issue(data, issueKey(args.identifier)),
  },
  create: {
    plan: (args) => {
      if (typeof args.title !== "string" || typeof args.description !== "string") {
        throw new Error("Invalid Paws implementation brief");
      }
      // The host adds the durable idempotency key after the write is approved.
      return { body: { title: args.title, description: args.description } };
    },
    project: (data) => issue(data),
  },
});
