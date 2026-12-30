import starters from "../../src/settings/mcp-starters.json" with { type: "json" };
import { connectionOf, type AppState } from "./setup";

export const GITHUB_CODE = "github_code";

const primaryMethod = { id: GITHUB_CODE, label: "Fine-grained GitHub token" };
const methods = [
  primaryMethod,
  { id: "github_code_app", label: "GitHub App installation" },
  { id: "github_code_oauth", label: "Admin OAuth" },
];

export function isGitHubCodeMethod(id: string) {
  return methods.some((method) => method.id === id);
}

export function connectionProviderId(id: string) {
  return isGitHubCodeMethod(id) ? primaryMethod.id : id;
}

export function githubCodeMethods(states: AppState[]) {
  return methods.flatMap(({ id, label }) => {
    const state = states.find((item) => item.setup.id === id);
    return state ? [{ id, label, state }] : [];
  });
}

export function defaultGitHubCodeMethod(choices: ReturnType<typeof githubCodeMethods>) {
  return (
    choices.find(({ state }) => state.active && connectionOf(state)) ??
    choices.find(({ state }) => state.active) ??
    choices[0]
  );
}

const githubStarter = starters.find((starter) => starter.id === "github");
export const GITHUB_ICON = githubStarter?.icon;

function endpointKey(value: string) {
  try {
    const url = new URL(value);
    if (url.protocol !== "https:" || url.port || url.username || url.password) return undefined;
    if (url.search || url.hash) return undefined;
    return url.hostname + url.pathname.replace(/\/+$/, "");
  } catch {
    return undefined;
  }
}

const officialMcp = new Set(githubStarter?.endpoints.map(({ url }) => endpointKey(url)));

export function isGitHubMcpEndpoint(endpoint: string) {
  const key = endpointKey(endpoint);
  return key !== undefined && officialMcp.has(key);
}
