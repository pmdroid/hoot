// Invocation.now is pinned by the broker for every replay of a planner.
export const timestampPattern =
  /^\d{4}-\d{2}-\d{2}T(?:[01]\d|2[0-3]):[0-5]\d:[0-5]\d(?:Z|[+-](?:0\d|1[0-3]):[0-5]\d|[+-]14:00)$/;

function invalid(): never {
  throw new Error("Invalid investigation window");
}

function instant(value: unknown) {
  if (typeof value !== "string" || !timestampPattern.test(value) || value.endsWith("-00:00"))
    invalid();
  // Date.parse can normalize a non-existent day into the next month.
  const day = value.slice(0, 10);
  const midnight = Date.parse(day + "T00:00:00Z");
  const ms = Date.parse(value);
  if (
    !Number.isFinite(midnight) ||
    new Date(midnight).toISOString().slice(0, 10) !== day ||
    !Number.isFinite(ms)
  )
    invalid();
  return ms;
}

export type Window = { start: number; end: number; mode: "absolute" | "relative" };

export function absoluteRange(start: unknown, end: unknown, maxMinutes = 1440) {
  const from = instant(start);
  const until = instant(end);
  if (from < 0 || until <= from || until - from > maxMinutes * 60000) invalid();
  return { start: from, end: until };
}

export function resolveWindow(
  args: Record<string, unknown>,
  now: number,
  maxMinutes = 1440,
): Window {
  if (!Number.isSafeInteger(now)) invalid();
  const { minutes, start, end } = args;
  if (minutes !== undefined) {
    if (
      start !== undefined ||
      end !== undefined ||
      typeof minutes !== "number" ||
      !Number.isInteger(minutes) ||
      minutes < 1 ||
      minutes > maxMinutes
    )
      invalid();
    const until = Math.floor(now / 1000) * 1000;
    return { start: until - minutes * 60000, end: until, mode: "relative" };
  }
  const { start: from, end: until } = absoluteRange(start, end, maxMinutes);
  if (until > now) invalid();
  return { start: from, end: until, mode: "absolute" };
}

export const iso = (ms: number) => new Date(ms).toISOString().replace(".000Z", "Z");

export function coverage(window: Window, timestamps: number[], partial = false) {
  let first = Infinity;
  let last = -Infinity;
  for (const ms of timestamps) {
    if (!Number.isFinite(ms) || ms < window.start || ms >= window.end) {
      partial = true;
      continue;
    }
    first = Math.min(first, ms);
    last = Math.max(last, ms);
  }
  return {
    mode: window.mode,
    start: iso(window.start),
    end: iso(window.end),
    first_observed: Number.isFinite(first) ? iso(first) : null,
    last_observed: Number.isFinite(last) ? iso(last) : null,
    status: partial ? "partial" : timestamps.length ? "observed" : "empty_result",
  };
}
