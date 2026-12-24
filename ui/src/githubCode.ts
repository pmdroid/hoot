import { connectionOf, type AppState } from "./setup";

export const GITHUB_CODE = "github_code";

const methods = [
  { id: GITHUB_CODE, label: "Fine-grained GitHub token" },
  { id: "github_code_app", label: "GitHub App installation" },
  { id: "github_code_oauth", label: "Admin OAuth" },
];

export function isGitHubCodeMethod(id: string) {
  return methods.some((method) => method.id === id);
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
