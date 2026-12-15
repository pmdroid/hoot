// Sentry's Apps card and setup screen. Organizations, projects and
// environments are discovered from the token; nobody types an ID.
import { auth } from "../../packages/sdk/auth";
import { defineSetup, field, section, source } from "../../packages/sdk/setup";
import plugin from "./index";

export const key = auth.apiKey({
  id: "sentry_token",
  provider: "sentry",
  label: "Sentry auth token",
  keyLabel: "Auth token",
  maxBytes: 512,
});

const SLUG = "[a-z0-9][a-z0-9_-]{0,99}";

export default defineSetup({
  plugin,
  displayName: "Sentry",
  summary: "Summarize Sentry issues, events and releases with verified links.",
  category: "observability",
  guide: [
    "In Sentry, create an internal integration or auth token with org:read, project:read and event:read.",
    "Paste the token and test it. Hoot discovers the organizations, projects and environments it can read.",
    "Share every accessible project, or pick one project and environment for the channel.",
    "Save, then approve Sentry for each channel in Activation.",
  ],
  auth: [{ form: key, description: "Hoot stores the token encrypted and never shows it again." }],
  sources: {
    organizations: source({
      operation: "setup_organizations",
      item: { value: "slug", label: "name" },
      valuePattern: SLUG,
    }),
    projects: source({
      operation: "setup_projects",
      inputs: ["organization"],
      search: true,
      item: { value: "slug", label: "name" },
      valuePattern: SLUG,
    }),
    environments: source({
      operation: "setup_environments",
      inputs: ["organization", "project"],
      item: { value: "name", label: "name" },
      valuePattern: "[^\\s/]{1,64}",
    }),
  },
  sections: [
    section({
      id: "scope",
      title: "What Hoot can read",
      description: "Share only projects and environments suitable for everyone in the channel.",
      fields: [
        field.select({
          id: "scope",
          label: "Projects",
          choices: [
            {
              value: "all",
              label: "All accessible projects",
              help: "Current and future projects and environments. Use a tool-capable model.",
            },
            { value: "one", label: "One project and environment" },
          ],
          default: "all",
          required: true,
        }),
        field.dynamicSelect({
          id: "organization",
          label: "Organization",
          help: "Choose the organization that owns this project.",
          source: "organizations",
          visibleWhen: { field: "scope", equals: "one" },
        }),
        field.dynamicSelect({
          id: "project",
          label: "Project",
          source: "projects",
          inputs: { organization: "organization" },
          required: true,
          visibleWhen: { field: "scope", equals: "one" },
        }),
        field.dynamicSelect({
          id: "environment",
          label: "Environment",
          source: "environments",
          inputs: { organization: "organization", project: "project" },
          required: true,
          visibleWhen: { field: "scope", equals: "one" },
        }),
      ],
    }),
  ],
  actions: {
    test: { operation: "setup_organizations" },
    rotate: { confirm: "Replace the saved Sentry token?" },
    disconnect: {
      confirm:
        "Disconnect Sentry? Hoot deletes the token and stops sharing Sentry with every channel.",
    },
  },
});
