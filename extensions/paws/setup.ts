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
  summary: "Send review-ready pull requests and questions from Paws to the original requester.",
  guide: [
    "Review the Paws server URL during installation.",
    "Connect with a one-time setup code from Paws. No integration token is needed.",
    "Use Linear with your linked account to create and delegate issues.",
  ],
  auth: [],
  sections: [],
  notificationSetup: {
    protocol: "paws_project_webhook_v1",
    title: "Paws notifications",
    description:
      "Connect Paws updates for work Hoot links to a Slack requester. Questions and review-ready pull requests can reach that person privately.",
    instructions:
      "Create a setup code in Paws under Workspace → Webhooks, then paste it below. This doesn’t change what Hoot can do in a channel.",
  },
});
