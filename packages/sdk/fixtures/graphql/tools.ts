// GraphQL example: a read and a write bound to planner operations. The
// constraints mirror src/tools.rs (Action::valid) for Search and Comment.
import { defineTools, tool, z } from "../../tools";
import plugin from "./index";

const text = (max: number, what: string) =>
  z
    .string()
    .max(max)
    // oxlint-disable-next-line no-control-regex -- Rejects control characters in names.
    .regex(/^(?=[\s\S]*\S)[^\u0000-\u0009\u000B-\u001F\u007F-\u009F]*$/)
    .describe(`${what}, up to ${max} characters. Not blank and no control characters.`);

export default defineTools({
  plugin,
  displayName: "GraphQL fixture",
  description: "Issue search and comment drafts from a fixture GraphQL tracker.",
  instructions: "Search before answering questions about tracked work.",
  writeInstructions:
    "Draft a comment only when the requester asks for one. Hoot shows the exact draft for confirmation.",
  tools: [
    tool({
      name: "search_issues",
      operation: "Search",
      access: "read",
      capabilities: ["fixture"],
      description:
        "Find up to ten issues by title words. Use the returned identifier with graphql_fixture_comment.",
      input: z.strictObject({
        query: text(100, "Title words to search for"),
        project: text(256, "Optional exact project name or discovered project ID").optional(),
      }),
      example: { query: "checkout timeout" },
    }),
    tool({
      name: "comment",
      operation: "Comment",
      access: "write",
      capabilities: ["fixture", "writer"],
      description:
        "Draft a comment on one issue for the requester to confirm. Use only on an explicit request to comment.",
      input: z.strictObject({
        identifier: z
          .string()
          .regex(/^[A-Z0-9]{1,32}-[1-9][0-9]{0,8}$/)
          .describe(
            "Issue identifier such as ENG-123: an uppercase team key, a hyphen and a positive number.",
          ),
        body: text(1500, "Comment text in Markdown"),
      }),
      example: { identifier: "ENG-123", body: "Seen again after the 14:05 deploy." },
    }),
  ],
  // Earlier advertised names, accepted from stored proposals but never advertised.
  legacy: { graphql_fixture_find_issues: "search_issues" },
});
