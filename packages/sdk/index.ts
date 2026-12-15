/** Plugins are deterministic planners. Only the Rust host holds credentials. */
export interface Invocation {
  operation: string;
  args: Record<string, any>;
  results: any[];
}

export type Step =
  | { request: { operation: string; query: string; variables?: Record<string, unknown> } }
  | { done: { data: unknown; link: string } };

export interface Plugin {
  id: string;
  run(input: Invocation): Step;
}

export function definePlugin(plugin: Plugin): Plugin {
  if (!/^[a-z][a-z0-9_]{0,47}$/.test(plugin.id) || typeof plugin.run !== "function") {
    throw new Error("Invalid plugin registration");
  }
  return Object.freeze(plugin);
}

export function register(plugin: Plugin, expectedId: string) {
  if (plugin.id !== expectedId) throw new Error("Wrong plugin");
  Object.defineProperty(globalThis, "hootRun", {
    value: (input: Invocation) => plugin.run(input),
    configurable: false,
    writable: false,
  });
}
