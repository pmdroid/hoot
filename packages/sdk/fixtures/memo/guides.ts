import { definePlugin, defineSkill } from "../../index";
import tools from "./tools";

export default definePlugin({
  id: "memo_fixture",
  name: "Memo",
  tools,
  skills: [
    defineSkill({
      name: "investigate_alert",
      description: "Measure the length of an alert summary.",
      instructions: "./SKILL.md",
      tools: ["memo_fixture_count_words"],
    }),
  ],
});
