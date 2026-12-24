import { auth } from "../../packages/sdk/auth";
import { defineSetup } from "../../packages/sdk/setup";
import { oauth } from "./access";
import { githubIcon } from "../github_code/icon";
import plugin from "./index";

export default defineSetup({
  plugin,
  displayName: "GitHub Code · Admin OAuth",
  summary:
    "Share repositories that both your GitHub App and the authorizing GitHub account can read.",
  category: "code",
  icon: githubIcon,
  guide: [
    "Install a GitHub App with repository Contents read access on the repositories you want to share.",
    "Add the callback URL shown here to the GitHub App settings.",
    "Enter the GitHub App client ID and secret, then authorize the app with the GitHub account you want Hoot to use.",
  ],
  auth: [
    auth.oauth2({
      ...oauth,
      id: "github_code_oauth",
      provider: "github_code_oauth",
      label: "GitHub App user authorization",
    }),
  ],
  actions: {
    connect: { label: "Authorize on GitHub" },
    test: { operation: "setup_validate" },
    rotate: {},
  },
});
