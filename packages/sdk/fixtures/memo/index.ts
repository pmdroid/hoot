// A plugin that no Rust code knows about. It proves the generic tool path:
// build.rs bundles it as `memo_fixture`, tools-build.ts advertises its tools,
// and the host validates, calls, denies and confirms them from the manifest
// alone. It never touches the network.
import { defineToolPlugin } from "../../index";

const words = (text: unknown) =>
  typeof text === "string" ? text.split(/\s+/).filter(Boolean) : [];

export default defineToolPlugin("memo_fixture", {
  count: {
    read: (args) => {
      const list = words(args.text);
      const longest = list.reduce((a, b) => (b.length > a.length ? b : a), "");
      return { words: list.length, longest };
    },
  },
  save: {
    preview: (args) => ({
      summary: `Save memo “${args.title}” with ${words(args.body).length} words`,
      data: { title: args.title, words: words(args.body).length },
    }),
    commit: (_args, target) => ({ saved: true, title: target.title }),
  },
});
