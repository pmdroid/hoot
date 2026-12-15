import { defineHttpPlugin } from "@pmdroid/hoot";
export default defineHttpPlugin("sample", {
  items: { project: (data) => ({ count: data.items.length }) },
  alerts: { project: (data) => ({ count: data.alerts.length }) },
});
