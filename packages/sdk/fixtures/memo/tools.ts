// Model-facing tools of the memo fixture. Nothing in Rust names them: the
// host binds each one to its planner operation through the manifest only.
import { defineTools, tool, z } from "../../tools";
import plugin from "./index";

const text = (max: number, what: string) =>
  z.string().min(1).max(max).describe(`${what}, 1 to ${max} characters.`);

const count = z.strictObject({ text: text(500, "Text to count words in") });
const counted = z.strictObject({ words: z.number().int().min(0), longest: z.string().max(500) });

export default defineTools({
  plugin,
  displayName: "Memo fixture",
  description: "Word counts and saved memos from a fixture plugin without provider Rust.",
  instructions: "Count words with memo_fixture_count_words before quoting a length.",
  writeInstructions: "Save a memo only on an explicit request. Hoot asks the requester to confirm.",
  tools: [
    tool({
      name: "count_words",
      operation: "count",
      access: "read",
      capabilities: ["memo"],
      description: "Count the words in a short text and return the longest word.",
      input: count,
      output: counted,
      example: { text: "checkout latency rose" },
    }),
    tool({
      name: "tally",
      operation: "count",
      access: "read",
      capabilities: ["memo", "memo_tally"],
      description:
        "Count words like memo_fixture_count_words, offered only when the grant names memo_tally.",
      input: count,
      output: counted,
      example: { text: "release notes" },
    }),
    tool({
      name: "save",
      operation: "save",
      access: "write",
      capabilities: ["memo"],
      description: "Draft a memo for the requester to confirm. Use only on an explicit request.",
      input: z.strictObject({
        title: text(80, "Memo title"),
        body: text(500, "Memo text"),
      }),
      output: z.strictObject({ saved: z.boolean(), title: z.string().max(80) }),
      example: { title: "Deploy", body: "Rolled back at 14:05." },
    }),
  ],
  legacy: { memo_fixture_store: "save" },
});
