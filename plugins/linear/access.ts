import { credential, defineAccess, http } from "../../packages/sdk/access";
import { documents } from "./documents";
import { mcpOrigin, mcpRoute, mcpTools } from "./mcp";

const api = "https://api.linear.app";
export default defineAccess({
  plugin: "linear",
  noteLinks: {
    "https://linear.app/{workspace}/issue/{id}": "Linear issue",
    "https://linear.app/{workspace}/issue/{id}/{slug}": "Linear issue",
  },
  origins: [api, mcpOrigin],
  credential: credential.hostAuthorization({ scope: "workspace" }, "access"),
  operations: {
    setup_teams: http.graphql(api, "/graphql", documents.setup_teams, {
      steps: { setup_teams: [0], Create: [0] },
    }),
    access: http.graphql(api, "/graphql", documents.access, { steps: { access: [0] } }),
    issue: http.mcp("read", mcpOrigin, mcpRoute, {
      mcpTool: mcpTools.issue,
      steps: { issue: [0] },
      lookup: { tool: "linear_get_issue", argument: "identifier" },
    }),
    issueCreate: http.graphql(api, "/graphql", documents.issueCreate, {
      successField: "success",
      steps: { Create: [0] },
    }),
    commentCreate: http.graphql(api, "/graphql", documents.commentCreate, {
      successField: "success",
      steps: { Comment: [0] },
    }),
    issueUpdate: http.graphql(api, "/graphql", documents.issueUpdate, {
      successField: "success",
      steps: { Status: [0] },
    }),
    team: http.graphql(api, "/graphql", documents.team, { steps: { Create: [0] } }),
    open_issues: http.graphql(api, "/graphql", documents.open_issues, {
      steps: { OpenIssues: [0] },
    }),
    search: http.graphql(api, "/graphql", documents.search, { steps: { Search: [0, 1] } }),
    target: http.graphql(api, "/graphql", documents.target, {
      steps: { Comment: [0], Status: [0], Follow: [0] },
    }),
    project: http.graphql(api, "/graphql", documents.project, {
      steps: { Create: [0], Search: [0] },
    }),
    project_detail: http.mcp("read", mcpOrigin, mcpRoute, {
      mcpTool: mcpTools.project_detail,
      steps: { GetProject: [0] },
    }),
    projects: http.mcp("read", mcpOrigin, mcpRoute, {
      mcpTool: mcpTools.projects,
      steps: { Projects: [0] },
    }),
    teams: http.mcp("read", mcpOrigin, mcpRoute, {
      mcpTool: mcpTools.teams,
      steps: { Teams: [0] },
    }),
  },
});
