import { credential, defineAccess, http } from "../../packages/sdk/access";
const origins = ["https://api.github.com"];
export default defineAccess({
  plugin: "github",
  origins,
  credential: credential.apiKey({
    fields: [{ name: "api_key", label: "Authorization", kind: "secret", max_bytes: 8192 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  operations: {
    setup_repositories: http.get(origins[0], "/installation/repositories", {
      query: ["page", "per_page"],
    }),
    setup_user_repositories: http.get(
      origins[0],
      "/user/installations/{installation}/repositories",
      { query: ["page", "per_page"] },
    ),
  },
});
