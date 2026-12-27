import { defineHttpPlugin } from "@pmdroid/hoot";

function required(value: unknown): string {
  if (typeof value !== "string" || !value.trim()) throw Error("Missing PagerDuty field");
  return value;
}
function id(value: unknown) {
  const code = required(value);
  if (!/^[A-Z0-9]{5,32}$/.test(code)) throw Error("Invalid PagerDuty ID");
  return code;
}
const label = (v: unknown) => (typeof v === "string" ? v.slice(0, 120) : null);
function incident(row: any) {
  const title = required(row.title);
  if (!["triggered", "acknowledged", "resolved"].includes(row.status))
    throw Error("Unknown incident status");
  return {
    id: id(row.id),
    number: row.incident_number,
    title: title.slice(0, 180),
    title_truncated: title.length > 180,
    status: row.status,
    urgency: label(row.urgency),
    service: label(row.service?.summary),
    policy_id: row.escalation_policy ? id(row.escalation_policy.id) : null,
    created_at: required(row.created_at),
    updated_at: label(row.updated_at),
  };
}
function coverage(row: any) {
  return {
    policy_id: id(row.escalation_policy.id),
    policy: label(row.escalation_policy.summary),
    level: row.escalation_level,
    responder: label(row.user?.summary),
    schedule: label(row.schedule?.summary),
    start: label(row.start),
    end: label(row.end),
  };
}

const limit = 10;
function page(data: any, key: "incidents" | "oncalls", args: Record<string, unknown>) {
  const rows = data[key];
  const offset = args.offset ?? 0;
  if (
    !Array.isArray(rows) ||
    rows.length > limit ||
    typeof data.more !== "boolean" ||
    data.offset !== offset ||
    (data.more && rows.length === 0)
  )
    throw Error("Invalid PagerDuty page");
  const next = data.offset + rows.length;
  return {
    more: data.more,
    next_offset: data.more && next <= 9990 ? next : null,
  };
}
export default defineHttpPlugin("pagerduty", {
  incidents: {
    plan: (a) => ({
      query: {
        limit,
        offset: a.offset ?? 0,
        sort_by: "created_at:desc",
        ...(a.since && { since: a.since }),
        ...(a.until && { until: a.until }),
      },
    }),
    project: (d, a) => ({ ...page(d, "incidents", a), incidents: d.incidents.map(incident) }),
  },
  incident: {
    plan: (a) => ({ params: { incident_id: id(a.incident_id) } }),
    project: (d, a) => {
      const record = incident(d.incident);
      if (record.id !== a.incident_id) throw Error("Unexpected PagerDuty incident");
      return record;
    },
  },
  oncalls: {
    plan: (a) => ({
      query: {
        limit,
        offset: a.offset ?? 0,
        ...(a.at && { since: a.at, until: a.at }),
      },
    }),
    project: (d, a) => ({ ...page(d, "oncalls", a), oncalls: d.oncalls.map(coverage) }),
  },
});
