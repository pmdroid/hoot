// GitHub's Apps card and setup screen. Both auth choices are the existing
// forms in auth.ts: the GitHub App (with its PEM private key) and the App's
// user OAuth. Installation bindings and saved grants carry over unchanged.
import { defineSetup, field, section } from "../../packages/sdk/setup";
import { installation, user } from "./auth";
import plugin from "./index";

export default defineSetup({
  plugin,
  displayName: "GitHub",
  summary: "Explore repositories, code, pull requests and checks with read-only access.",
  category: "code",
  guide: [
    "Create a GitHub App owned by your organization with read-only access to contents, metadata, issues, pull requests and checks. Add read-only actions for workflow history (supported on user OAuth connections today; GitHub App tokens do not request it yet).",
    "Enter its App ID, slug and owner, and upload the private key file GitHub generated.",
    "Install the App on the repositories Hoot may read. Hoot verifies the installation when you return.",
    "Save, then approve GitHub for each channel in Activation.",
  ],
  auth: [
    {
      form: installation,
      description:
        "Recommended. Reads use the installation's permissions and only the repositories you choose on GitHub.",
    },
    {
      form: user,
      description: "Reads use the App's permissions limited to what the authorizing user can see.",
    },
  ],
  sections: [
    section({
      id: "account",
      title: "Account",
      fields: [
        field.text({
          id: "owner",
          label: "Organization or user login",
          help: "The account whose repositories Hoot reads.",
          maxLength: 39,
          pattern: "[A-Za-z0-9][A-Za-z0-9-]{0,38}",
          required: true,
          visibleWhen: { auth: ["github_oauth"] },
        }),
      ],
    }),
  ],
  actions: {
    connect: { label: "Install on GitHub" },
    test: { operation: "setup_repositories", label: "List repositories" },
    rotate: {
      confirm:
        "Replace the saved GitHub App credentials? To switch App identities, disconnect first.",
    },
    disconnect: {
      confirm:
        "Disconnect GitHub? Hoot removes its connection and stops sharing GitHub with every channel.",
    },
  },
});
