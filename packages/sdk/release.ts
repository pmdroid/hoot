export type ReleaseInput = { name: string; version: string; metadata?: unknown };
export type ReleaseSource = {
  label: string;
  placeholder: string;
  origins: string[];
  resolve: (input: ReleaseInput) => {
    url: string;
    version?: string;
    reference?: string;
    digest?: string;
    notes?: string;
  };
};

// Only reviewed, build-time sources may register a transport planner.
export function defineReleaseSource(source: ReleaseSource) {
  Object.assign(globalThis, { hootRun: source.resolve });
  return source;
}
