import type { z as Zod } from "../../packages/sdk/tools";

export const COVERAGE_REASONS = [
  "more_pages",
  "row_cap",
  "unknown_total",
  "request_budget",
  "search_cap",
  "incomplete",
] as const;

export type CoverageReason = (typeof COVERAGE_REASONS)[number];
export type Coverage = {
  scope: string;
  pages: number;
  seen: number;
  total: number | null;
  reason: CoverageReason | null;
};

export const coverage = (c: Coverage) => ({ partial: c.reason !== null, coverage: { ...c } });
export const coverageSchema = (z: typeof Zod) =>
  z.strictObject({
    scope: z.string().max(300),
    pages: z.number().int().min(0),
    seen: z.number().int().min(0),
    total: z.number().int().min(0).nullable(),
    reason: z.enum(COVERAGE_REASONS).nullable(),
  });
export const coverageFields = (z: typeof Zod) => ({
  partial: z.boolean(),
  coverage: coverageSchema(z),
});
