/** Reviewed GitHub hosted MCP endpoint and fixed remote tool names. */
export const mcpOrigin = "https://api.githubcopilot.com";
export const mcpRoute = "/mcp/readonly";

export const mcpTools = {
  search: "search_code",
  contents: "get_file_contents",
  pulls: "list_pull_requests",
  issues: "list_issues",
  pull: "pull_request_read",
  issue: "issue_read",
  files: "pull_request_read",
  comments: "issue_read",
  reviews: "pull_request_read",
  release_tag: "get_release_by_tag",
} as const;

export type McpOperation = keyof typeof mcpTools;

export const isMcpOperation = (operation: string): operation is McpOperation =>
  Object.hasOwn(mcpTools, operation);
