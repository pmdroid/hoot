import { defineHttpPlugin } from "../../packages/sdk/index";

export default defineHttpPlugin("github_code_oauth", {
  setup_validate: {
    project: (data) => ({
      account: typeof data.login === "string" ? data.login.slice(0, 100) : "",
    }),
  },
});
