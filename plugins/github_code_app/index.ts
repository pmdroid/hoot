import { defineHttpPlugin } from "../../packages/sdk/index";

export default defineHttpPlugin("github_code_app", {
  setup_validate: {
    plan: () => ({ query: { per_page: 1 } }),
    project: (data) => ({
      items: Array.isArray(data.repositories) ? data.repositories.slice(0, 1).map(() => ({})) : [],
    }),
  },
});
