// Fixture only: a GitHub App and a user OAuth form offered as auth choices.
// It shows that auth.githubApp and auth.oauth2 forms carry over into the Apps
// manifest. GitHub itself is a native MCP connection now (docs/github.md), so
// this entry has a fixture planner with no operations of its own.
import { defineRestPlugin } from "../../index";
import { defineSetup, field, section } from "../../setup";
import { installation, user } from "./github-auth";

const plugin = defineRestPlugin("github", {});

export default defineSetup({
  plugin,
  displayName: "GitHub",
  summary: "Read repositories, pull requests, files and checks through a GitHub App.",
  category: "code",
  guide: [
    "Create a GitHub App owned by your organization with read access to contents, pull requests and checks.",
    "Upload its private key, then install the App on the repositories Hoot may read.",
  ],
  auth: [
    { form: installation, description: "Recommended. Reads use the installation's permissions." },
    user,
  ],
  sections: [
    section({
      id: "defaults",
      title: "Defaults",
      fields: [
        field.text({
          id: "defaultRepository",
          label: "Default repository",
          help: "Used when a question names no repository.",
          maxLength: 140,
          pattern: "[A-Za-z0-9_.-]{1,39}/[A-Za-z0-9_.-]{1,100}",
          visibleWhen: { auth: ["github_app"] },
        }),
        field.slackChannel({ id: "channels", label: "Channels", multiple: true }),
      ],
    }),
  ],
  actions: { rotate: {} },
});
