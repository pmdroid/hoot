// Fixture only: the existing GitHub App and user OAuth declarations offered
// as auth choices, unchanged. It shows that PAS-3869 forms carry over into the
// Apps manifest. The real GitHub entry belongs to its migration PR.
import plugin from "../../../../plugins/github/index";
import { installation, user } from "../../../../plugins/github/auth";
import { defineSetup, field, section } from "../../setup";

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
