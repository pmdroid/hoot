import { auth } from "../../packages/sdk/auth";
import { defineSetup } from "../../packages/sdk/setup";
import { githubIcon } from "./icon";
import plugin from "./index";

export default defineSetup({
  plugin,
  displayName: "GitHub Code",
  summary: "Let Hoot load and search read-only GitHub repository snapshots.",
  category: "code",
  icon: githubIcon,
  guide: [
    "Create a fine-grained GitHub token with repository Contents read access.",
    "Include only repositories you are willing to share in unrestricted Hoot channels.",
  ],
  auth: [
    auth.apiKey({
      id: "github_code",
      provider: "github_code",
      label: "Fine-grained GitHub token",
      keyLabel: "GitHub token",
      maxBytes: 1024,
    }),
  ],
  actions: { test: { operation: "setup_validate" }, rotate: {} },
});
