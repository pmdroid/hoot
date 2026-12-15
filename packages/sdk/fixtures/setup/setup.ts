// The sample plugin's complete Apps entry: an API key, an organization →
// repository dropdown, an autoCreatePR toggle and the host's Slack channel
// picker. Host and renderer teams build against the JSON this produces.
import { auth } from "../../auth";
import { defineSetup, field, section, source } from "../../setup";
import plugin from "./index";

export const key = auth.apiKey({
  id: "sample_agent_key",
  provider: "sample_agent",
  label: "Sample Agent API key",
  maxBytes: 512,
});

export default defineSetup({
  plugin,
  displayName: "Sample Agent",
  summary:
    "Start cloud coding tasks in a chosen repository after a requester confirms them in Slack.",
  category: "agents",
  guide: [
    "In Sample Agent, open Settings, then API keys, and create a key limited to the repositories Hoot may use.",
    "Paste the key below and test the connection.",
    "Choose the organization, default repository and the Slack channel that may start tasks.",
  ],
  auth: [
    { form: key, description: "A scoped key. Hoot stores it encrypted and never shows it again." },
  ],
  sources: {
    organizations: source({
      operation: "organizations",
      item: { value: "id", label: "name" },
      valuePattern: "[a-z0-9-]{1,39}",
    }),
    repositories: source({
      operation: "repositories",
      inputs: ["organization"],
      search: true,
      pageSize: 25,
      item: { value: "full_name", label: "full_name", detail: "description" },
      valuePattern: "[A-Za-z0-9_.-]{1,39}/[A-Za-z0-9_.-]{1,100}",
    }),
  },
  sections: [
    section({
      id: "target",
      title: "Target",
      description: "Where tasks run. Hoot checks the target again before each launch.",
      fields: [
        field.dynamicSelect({
          id: "organization",
          label: "Organization",
          source: "organizations",
          required: true,
        }),
        field.dynamicSelect({
          id: "repository",
          label: "Repository",
          help: "Search repositories the key can reach.",
          source: "repositories",
          inputs: { organization: "organization" },
          required: true,
        }),
        field.text({
          id: "branch",
          label: "Base branch",
          placeholder: "main",
          default: "main",
          maxLength: 100,
          pattern: "[A-Za-z0-9._/-]+",
        }),
      ],
    }),
    section({
      id: "behavior",
      title: "Behavior",
      fields: [
        field.select({
          id: "model",
          label: "Model",
          choices: [
            { value: "default", label: "Provider default" },
            { value: "fast", label: "Fast" },
            { value: "thorough", label: "Thorough", help: "Slower and more expensive." },
          ],
          default: "default",
        }),
        field.boolean({
          id: "autoCreatePR",
          label: "Open a pull request when a task finishes",
          default: false,
        }),
        field.text({
          id: "prTitlePrefix",
          label: "Pull request title prefix",
          maxLength: 40,
          visibleWhen: { field: "autoCreatePR", equals: true },
        }),
        field.number({
          id: "maxMinutes",
          label: "Time limit in minutes",
          min: 5,
          max: 120,
          integer: true,
          default: 30,
        }),
        field.secret({
          id: "webhookSecret",
          label: "Webhook signing secret",
          help: "Optional. Hoot verifies status callbacks with it.",
          maxBytes: 256,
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
    test: { operation: "account" },
    rotate: { confirm: "Replace the saved API key? Running tasks keep their current key." },
    disconnect: { confirm: "Disconnect Sample Agent? Hoot deletes the key and these settings." },
  },
});
