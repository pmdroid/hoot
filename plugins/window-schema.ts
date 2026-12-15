import { z } from "../packages/sdk/tools";
import { timestampPattern } from "./window";

const bound = z.string().regex(timestampPattern).optional();
export const windowFields = (max = 1440) => ({
  minutes: z
    .number()
    .int()
    .min(1)
    .max(max)
    .optional()
    .describe(`Live look-back ending now in minutes, 1 to ${max}. Omit when using start and end.`),
  start: bound.describe(
    `Inclusive event window start with timezone, e.g. 2026-03-10T12:00:00+02:00. Supply both start and end instead of minutes. Maximum width ${max} minutes.`,
  ),
  end: bound.describe(
    "Exclusive event window end, e.g. 2026-03-10T10:15:00Z. Must be after start and no later than now.",
  ),
});
const time = z.string().max(32);
export const coverageSchema = z.strictObject({
  mode: z.enum(["absolute", "relative"]),
  start: time,
  end: time,
  first_observed: time.nullable(),
  last_observed: time.nullable(),
  status: z.enum(["partial", "observed", "empty_result"]),
});
