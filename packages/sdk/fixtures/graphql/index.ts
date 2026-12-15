// A GraphQL planner used only by the SDK tests and the tool manifest fixture.
// It is never bundled or registered as a provider. Operation names match the
// host's Linear actions so Rust tests can validate the tool examples.
import { definePlugin } from "../../index";

const documents = {
  Search:
    "query FixtureSearch($title:String!){issues(first:10,filter:{title:{containsIgnoreCase:$title}}){nodes{identifier title}}}",
  Comment: "query FixtureTarget($id:String!){issue(id:$id){id identifier}}",
} as const;

export default definePlugin({
  id: "graphql_fixture",
  operations: ["Search", "Comment"],
  run({ operation, args, results }) {
    if (operation !== "Search" && operation !== "Comment") throw new Error("Unsupported operation");
    if (results.length) return { done: { data: results[0], link: "" } };
    const variables = operation === "Search" ? { title: args.query } : { id: args.identifier };
    return { request: { operation, query: documents[operation], variables } };
  },
});
