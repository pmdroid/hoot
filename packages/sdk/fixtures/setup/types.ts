// Compile-time contract for the setup API. setup.test.ts runs `tsc --strict`
// on this file, so each @ts-expect-error must still be an error.
import { auth } from "../../auth.js";
import { defineSetup, field, source } from "../../setup.js";

const plugin = { id: "typed", operations: ["account", "items"] } as const;
const key = auth.apiKey({ id: "typed_key", provider: "typed", label: "Typed key" });
const guide = ["Paste a key."];

defineSetup({
  plugin,
  displayName: "Typed",
  summary: "Typed fixture.",
  guide,
  auth: [key, { form: key, description: "Same key." }],
  sources: { items: source({ operation: "items", item: { value: "id", label: "name" } }) },
  sections: [
    {
      id: "main",
      title: "Main",
      fields: [
        field.text({ id: "name", label: "Name", default: "x" }),
        field.number({ id: "n", label: "N", min: 1, max: 2 }),
        field.secret({ id: "s", label: "S" }),
        field.file({ id: "f", label: "F", accept: [".pem"], maxBytes: 10 }),
        field.boolean({ id: "autoCreatePR", label: "Auto", default: true }),
        field.select({ id: "c", label: "C", choices: [{ value: "a", label: "A" }] }),
        field.dynamicSelect({ id: "d", label: "D", source: "items" }),
        field.slackChannel({ id: "ch", label: "Channel" }),
      ],
    },
  ],
  actions: { test: { operation: "account" } },
});

defineSetup({
  plugin,
  displayName: "T",
  summary: "T",
  guide,
  // @ts-expect-error a source must bind one of the planner's operations
  sources: { x: { operation: "missing", item: { value: "id", label: "id" } } },
});
defineSetup({
  plugin,
  displayName: "T",
  summary: "T",
  guide,
  // @ts-expect-error the test action must bind one of the planner's operations
  actions: { test: { operation: "missing" } },
});
// @ts-expect-error the manifest has no place for code, components or URLs
defineSetup({ plugin, displayName: "T", summary: "T", guide, component: "Custom" });
// @ts-expect-error booleans are never required
field.boolean({ id: "b", label: "B", required: true });
// @ts-expect-error numbers need bounds
field.number({ id: "n", label: "N", min: 1 });
// @ts-expect-error a text default is a string
field.text({ id: "t", label: "T", default: 3 });
// @ts-expect-error files need allowed extensions
field.file({ id: "f", label: "F", maxBytes: 1 });
// @ts-expect-error a field has no render callback
field.text({ id: "t", label: "T", render: () => "x" });
