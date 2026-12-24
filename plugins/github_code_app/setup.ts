import { auth } from "../../packages/sdk/auth";
import { defineSetup } from "../../packages/sdk/setup";
import { githubIcon } from "../github_code/icon";
import plugin from "./index";

export default defineSetup({
  plugin,
  displayName: "GitHub Code · App installation",
  summary: "Read GitHub repositories through an installation of your GitHub App.",
  category: "code",
  icon: githubIcon,
  guide: [
    "Create a GitHub App with repository Contents read access and install it on the repositories you want to share.",
    "Enter the App ID from the app settings and the installation ID from its installation settings URL.",
    "Generate a private key in the GitHub App settings and upload the PEM file.",
  ],
  auth: [
    auth.githubApp({
      id: "github_code_app",
      provider: "github_code_app",
      label: "GitHub App installation",
      installation: true,
    }),
  ],
  actions: {
    connect: { label: "Save connection" },
    test: { operation: "setup_validate" },
    rotate: {},
  },
});
