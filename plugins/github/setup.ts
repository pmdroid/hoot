// GitHub's Apps card and setup screen. Both auth choices are the existing
// forms in auth.ts: the GitHub App (with its PEM private key) and the App's
// user OAuth. Installation bindings and saved grants carry over unchanged.
import { defineSetup, field, section } from "../../packages/sdk/setup";
import { installation, user } from "./auth";
import plugin from "./index";

export default defineSetup({
  plugin,
  displayName: "GitHub",
  icon: {
    path: "M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12",
    color: "#181717",
  },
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
