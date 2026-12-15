import { expect, test } from "bun:test";
import {
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";

type Counts = Record<string, number>;
const root = join(import.meta.dir, "..");

function providerIds(directory: string): string[] {
  return readdirSync(directory, { withFileTypes: true })
    .filter(
      (entry) =>
        entry.isDirectory() &&
        statSync(join(directory, entry.name, "index.ts"), { throwIfNoEntry: false })?.isFile(),
    )
    .map((entry) => entry.name)
    .sort();
}

function matcher(ids: string[]) {
  return ids.length
    ? new RegExp(`(?<![A-Za-z0-9])(${ids.map(RegExp.escape).join("|")})`, "gi")
    : /(?!)/g;
}

function count(source: string, pattern: RegExp, rust: boolean) {
  if (rust) {
    source = source.replace(
      /^[ \t]*#\[cfg\(test\)\][ \t]*\r?\n([ \t]*)mod \w+ \{[ \t]*\r?\n[\s\S]*?^\1\}[ \t]*\r?$/gm,
      "",
    );
  }
  return source.match(pattern)?.length ?? 0;
}

function* hostFiles(dir: string): Generator<string> {
  for (const entry of readdirSync(join(root, dir), { withFileTypes: true })) {
    const path = `${dir}/${entry.name}`;
    if (entry.isDirectory()) {
      if (entry.name !== "tests" && path !== "src/pilot") yield* hostFiles(path);
    } else if (entry.isFile()) {
      if (dir.startsWith("ui/")) {
        if (/\.tsx?$/.test(path) && !/\.test\.tsx?$/.test(path)) yield path;
      } else if (
        path.endsWith(".rs") &&
        path !== "src/pilot.rs" &&
        path !== "src/fixtures.rs" &&
        !/(^|_)tests\.rs$/.test(entry.name)
      ) {
        yield path;
      }
    }
  }
}

function scan(): Counts {
  const pattern = matcher(providerIds(import.meta.dir));
  const counts: Counts = {};
  for (const path of ["build.rs", ...hostFiles("src"), ...hostFiles("ui/src")].sort()) {
    const hits = count(readFileSync(join(root, path), "utf8"), pattern, path.endsWith(".rs"));
    if (hits) counts[path] = hits;
  }
  return counts;
}

function differences(baseline: Counts, actual: Counts) {
  const paths = new Set([...Object.keys(baseline), ...Object.keys(actual)]);
  const changes = [...paths]
    .sort()
    .filter((path) => baseline[path] !== actual[path])
    .map((path) => `${path}: baseline ${baseline[path] ?? 0}, actual ${actual[path] ?? 0}`);
  if (changes.length)
    return [
      ...changes,
      "Corrected plugins/host-boundary.json",
      JSON.stringify(actual, null, 2),
    ].join("\n");
}

test("host provider mentions match the per-file baseline", () => {
  const baseline = JSON.parse(readFileSync(join(import.meta.dir, "host-boundary.json"), "utf8"));
  const report = differences(baseline, scan());
  if (report) throw new Error(report);
});

const pattern = matcher(["github", "linear", "sentry"]);

test("provider-specific registration counts both the ID and the handler", () => {
  expect(count('match plugin { "sentry" => sentry::query(x) }', pattern, true)).toBe(2);
});

test("inline test modules end at the matching indentation", () => {
  const block = `    #[cfg(test)]
    mod tests {
        fn example() {
            "github"
        }
        // github
    }`;
  expect(count(block, pattern, true)).toBe(0);
  expect(count(block + '\n    "github"', pattern, true)).toBe(1);
  expect(count(block, pattern, false)).toBe(2);
});

test("only preceding ASCII letters and digits suppress matches", () => {
  expect(count("nonlinear", pattern, true)).toBe(0);
  expect(count("2github", pattern, true)).toBe(0);
  for (const text of ["GitHub", "github_owner", '"linear"', "// sentry_url"]) {
    expect(count(text, pattern, true)).toBe(1);
  }
});

test("report all changes and include unchanged counts in the corrected JSON", () => {
  const actual = { down: 1, new: 2, same: 3, up: 4 };
  expect(differences({ down: 2, removed: 1, same: 3, up: 3 }, actual)).toBe(
    [
      "down: baseline 2, actual 1",
      "new: baseline 0, actual 2",
      "removed: baseline 1, actual 0",
      "up: baseline 3, actual 4",
      "Corrected plugins/host-boundary.json",
      JSON.stringify(actual, null, 2),
    ].join("\n"),
  );
});

test("only plugin directories with index.ts supply IDs", () => {
  const dir = mkdtempSync(join(process.env.TMPDIR || "/tmp", "host-boundary-"));
  try {
    mkdirSync(join(dir, "support"));
    expect(providerIds(dir)).toEqual([]);
    mkdirSync(join(dir, "fresh"));
    writeFileSync(join(dir, "fresh", "index.ts"), "");
    expect(providerIds(dir)).toEqual(["fresh"]);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
