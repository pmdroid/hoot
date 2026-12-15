// A REST plugin used only by the SDK and Rust host tests. It is bundled into
// the test build and never registered as a provider.
import { defineRestPlugin } from "../../index";

function text(value: unknown) {
  if (typeof value !== "string" || value.length > 200) throw new Error("Invalid item");
  return value;
}

export default defineRestPlugin("rest_fixture", {
  // Lists open items. The host maps `limit` and `state` to query parameters.
  items: {
    plan: (args) => ({
      limit: Number.isSafeInteger(args.limit) ? args.limit : 5,
      state: "open",
    }),
    project: (data) => {
      if (!Array.isArray(data?.items)) throw new Error("Invalid items");
      return {
        items: data.items.map((item: any) => ({ id: text(item.id), title: text(item.title) })),
      };
    },
  },
  // Reads the account the credential belongs to without options.
  account: {
    project: (data) => ({ name: text(data?.name) }),
  },
});
