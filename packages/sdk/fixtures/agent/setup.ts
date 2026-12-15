// The fixture's Apps entry, drawn by the shared renderer with no custom
// React: a write-only API key, the repository every task runs in, an optional
// key expiry and the one approved Slack channel that may start tasks.
import { auth } from "../../auth";
import { defineSetup, field, section } from "../../setup";
import plugin from "./index";

export const key = auth.apiKey({
  id: "agent_fixture_key",
  provider: "agent_fixture",
  label: "Agent fixture API key",
  maxBytes: 512,
});

export default defineSetup({
  plugin,
  displayName: "Agent fixture",
  summary:
    "Start billable cloud agent tasks in one repository after the requester confirms in Slack.",
  category: "agents",
  guide: [
    "Create an API key limited to the repository Hoot may use.",
    "Paste the key, choose the repository and the Slack channel, then save.",
    "Only Hoot admins in that channel can start or check tasks.",
  ],
  auth: [{ form: key, description: "Stored encrypted. Hoot never shows it again." }],
  sections: [
    section({
      id: "target",
      title: "Target",
      description: "Every task runs here. Hoot checks it again before each launch.",
      fields: [
        field.text({
          id: "repository",
          label: "Repository",
          placeholder: "owner/name",
          required: true,
          maxLength: 140,
          pattern: "[A-Za-z0-9-]{1,39}/[A-Za-z0-9_.-]{1,100}",
        }),
        field.text({
          id: "expiresOn",
          label: "Key expires on",
          help: "Optional. Hoot refuses tasks after this day.",
          placeholder: "YYYY-MM-DD",
          maxLength: 10,
          pattern: "[0-9]{4}-[0-9]{2}-[0-9]{2}",
        }),
      ],
    }),
    section({
      id: "access",
      title: "Slack access",
      fields: [
        field.slackChannel({
          id: "channel",
          label: "Channel",
          help: "Only Hoot admins in this approved channel can start tasks.",
          required: true,
        }),
      ],
    }),
  ],
  actions: {
    rotate: { confirm: "Replace the saved API key? Earlier proposals stop working." },
    disconnect: { confirm: "Disconnect Agent fixture? Hoot deletes the key and these settings." },
  },
});
