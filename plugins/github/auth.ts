import { auth } from "../../packages/sdk/auth";

export const installation = auth.githubApp({
  id: "github_app",
  provider: "github",
  label: "GitHub App",
});

// GitHub App user grants inherit the permissions of the installation.
export const user = auth.oauth2({
  id: "github_oauth",
  provider: "github",
  label: "GitHub user OAuth",
  authorizationUrl: "https://github.com/login/oauth/authorize",
  tokenUrl: "https://github.com/login/oauth/access_token",
  scopes: [],
  pkce: true,
});

// Discovered by packages/sdk/auth-build.ts. Order is the dashboard order.
export default [user, installation];
