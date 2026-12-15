import { tool, z, type ToolDeclaration } from "../packages/sdk/tools";
import { timestampPattern } from "./window";

const bound = z.string().regex(timestampPattern);
export const absoluteFields = (max = 1440) => ({
  start: bound.describe(
    `Inclusive event window start with timezone, e.g. 2026-03-10T12:00:00+02:00. Maximum width ${max} minutes.`,
  ),
  end: bound.describe(
    "Exclusive event window end, e.g. 2026-03-10T10:15:00Z. Must be after start and no later than now.",
  ),
});
export const exampleRange = { start: "2025-12-10T10:00:00Z", end: "2025-12-10T10:15:00Z" };

// Keep both schemas strict. The host can reject missing or mixed bounds before
// dispatch, while both tools reuse the same authorized planner operation.
export function historicalTool<T extends string>(
  live: ToolDeclaration<T>,
  description: string,
  output = live.output,
  max = 1440,
) {
  const filters = { ...live.input.shape };
  const example = { ...live.example };
  delete filters.minutes;
  delete example.minutes;
  return tool({
    ...live,
    name: live.name + "_range",
    description,
    output,
    input: z.strictObject({ ...filters, ...absoluteFields(max) }),
    example: { ...example, ...exampleRange },
  });
}
const time = z.string().max(32);
export const coverageSchema = z.strictObject({
  mode: z.enum(["absolute", "relative"]),
  start: time,
  end: time,
  first_observed: time.nullable(),
  last_observed: time.nullable(),
  status: z.enum(["partial", "observed", "empty_result"]),
});
