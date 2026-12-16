/** Reviewed Linear hosted MCP endpoint and fixed remote tool names. */
export const mcpOrigin = "https://mcp.linear.app";
export const mcpRoute = "/mcp/readonly";
export const mcpTools = {
  issue: "get_issue",
  projects: "list_projects",
  teams: "list_teams",
  project_detail: "get_project",
} as const;
