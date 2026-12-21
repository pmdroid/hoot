// Fixture only: a GitHub App form and a user OAuth form for the same
// provider, as auth.githubApp and auth.oauth2 declare them. The bundled GitHub
// plugin that used these forms is now a native MCP connection; the SDK tests
// keep covering both form kinds with this fixture. It lives outside plugins/,
// so auth discovery never publishes it to the host.
import { auth } from "../../auth";

export const installation = auth.githubApp({
  id: "github_app",
  provider: "github",
  label: "GitHub App",
});

export const user = auth.oauth2({
  id: "github_oauth",
  provider: "github",
  label: "GitHub user OAuth",
  authorizationUrl: "https://github.com/login/oauth/authorize",
  tokenUrl: "https://github.com/login/oauth/access_token",
  scopes: [],
  pkce: true,
});
