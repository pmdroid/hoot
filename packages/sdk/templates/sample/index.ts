import { defineToolPlugin } from "@pmdroid/hoot";
export default defineToolPlugin("sample", {
  count: {
    read: (args) => ({ words: String(args.text).trim().split(/\s+/).filter(Boolean).length }),
  },
});
