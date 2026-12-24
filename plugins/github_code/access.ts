import { credential, defineAccess, http } from "../../packages/sdk/access";

const api = "https://api.github.com";
const downloads = "https://codeload.github.com";

export default defineAccess({
  plugin: "github_code",
  origins: [api, downloads],
  credential: credential.apiKey({
    fields: [{ name: "api_key", label: "GitHub token", kind: "secret", max_bytes: 1024 }],
    headers: [{ name: "Authorization", field: "api_key", prefix: "Bearer " }],
  }),
  repository: {
    origin: api,
    revisionRoute: "/repos/{owner}/{repo}/commits/HEAD",
    revisionAccept: "application/vnd.github.sha",
    archiveRoute: "/repos/{owner}/{repo}/tarball/{revision}",
    redirectOrigin: downloads,
  },
  operations: {
    setup_validate: http.get(api, "/user"),
  },
});
