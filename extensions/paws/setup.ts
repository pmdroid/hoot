import { auth } from "@pmdroid/hoot/auth";
import { defineSetup } from "@pmdroid/hoot/setup";
import plugin from "./index.js";

export default defineSetup({
  plugin,
  displayName: "Paws",
  category: "agents",
  icon: {
    path: "M12 10.8c2.5 0 3.3 2.1 5.4 3.7 1.7 1.3 2.3 2.9 1.3 4.4-1.5 2.1-4.2.7-6.7.7s-5.2 1.4-6.7-.7c-1-1.5-.4-3.1 1.3-4.4 2.1-1.6 2.9-3.7 5.4-3.7zM5.7 8.1c.7 1.7.2 3.4-1 3.9-1.2.5-2.7-.4-3.4-2.1-.7-1.7-.2-3.4 1-3.9 1.2-.5 2.7.4 3.4 2.1zM10.7 5.8c.2 1.8-.6 3.3-1.9 3.4-1.3.2-2.5-1.1-2.7-2.9-.2-1.8.6-3.3 1.9-3.4 1.3-.2 2.5 1.1 2.7 2.9zM17.9 6.3c-.2 1.8-1.4 3.1-2.7 2.9-1.3-.1-2.1-1.6-1.9-3.4.2-1.8 1.4-3.1 2.7-2.9 1.3.1 2.1 1.6 1.9 3.4zM22.7 9.9c-.7 1.7-2.2 2.6-3.4 2.1-1.2-.5-1.7-2.2-1-3.9.7-1.7 2.2-2.6 3.4-2.1 1.2.5 1.7 2.2 1 3.9z",
    color: "#594cce",
  },
  summary: "Start implementation issues in an approved Paws project and check their status.",
  guide: [
    "The destination is the Paws server URL approved during plugin installation.",
    "Use a dedicated Paws integration token scoped to the intended Linear project.",
    "Test the token and save the connection. The test does not start work.",
    "Each requester links their own Paws account before their first write.",
    "Share it only with channels whose members may see that project. Grant write access only where members may delegate work.",
  ],
  auth: [
    auth.apiKey({
      provider: "paws",
      id: "paws",
      label: "Paws integration token",
      keyLabel: "Paws integration token",
      maxBytes: 256,
    }),
  ],
  sections: [],
  actions: { test: { operation: "connection" } },
  notificationSetup: {
    protocol: "paws_project_webhook_v1",
    originOperation: "connection",
    title: "Paws notifications",
    description:
      "Connect Paws updates for work Hoot links to a Slack requester. Questions and review-ready pull requests can reach that person privately.",
    instructions:
      "Create a setup code in Paws under Workspace → Webhooks, then paste it below. This doesn’t change what Hoot can do in a channel.",
    actionCredentialsLabel: "Issue actions",
  },
});
