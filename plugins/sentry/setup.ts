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
  icon: {
    path: "M13.91 2.505c-.873-1.448-2.972-1.448-3.844 0L6.904 7.92a15.478 15.478 0 0 1 8.53 12.811h-2.221A13.301 13.301 0 0 0 5.784 9.814l-2.926 5.06a7.65 7.65 0 0 1 4.435 5.848H2.194a.365.365 0 0 1-.298-.534l1.413-2.402a5.16 5.16 0 0 0-1.614-.913L.296 19.275a2.182 2.182 0 0 0 .812 2.999 2.24 2.24 0 0 0 1.086.288h6.983a9.322 9.322 0 0 0-3.845-8.318l1.11-1.922a11.47 11.47 0 0 1 4.95 10.24h5.915a17.242 17.242 0 0 0-7.885-15.28l2.244-3.845a.37.37 0 0 1 .504-.13c.255.14 9.75 16.708 9.928 16.9a.365.365 0 0 1-.327.543h-2.287c.029.612.029 1.223 0 1.831h2.297a2.206 2.206 0 0 0 1.922-3.31z",
    color: "#362D59",
  },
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
