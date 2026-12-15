/** Plugins are deterministic planners. Only the Rust host holds credentials. */
export interface Invocation {
  operation: string;
  args: Record<string, any>;
  results: any[];
}

export type Step =
  | { read: { operation: string; options: Record<string, unknown> } }
  | {
      request: {
        operation: string;
        query: string;
        variables?: Record<string, unknown>;
      };
    }
  | { done: { data: unknown; link: string } };

export interface Plugin {
  id: string;
  run(input: Invocation): Step;
}

export function definePlugin(plugin: Plugin): Plugin {
  if (
    !/^[a-z][a-z0-9_]{0,47}$/.test(plugin.id) ||
    typeof plugin.run !== "function"
  ) {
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

/** One named read per invocation. The host owns routing, scope and credentials. */
export function defineRestPlugin(
  id: string,
  handlers: Record<
    string,
    {
      plan?: (args: Invocation["args"]) => Record<string, unknown>;
      project: (data: any, args: Invocation["args"]) => unknown;
    }
  >,
): Plugin {
  return definePlugin({
    id,
    run({ operation, args, results }) {
      if (
        !Object.prototype.hasOwnProperty.call(handlers, operation) ||
        results.length > 1
      )
        throw Error("Invalid REST step");
      const handler = handlers[operation];
      if (!results.length)
        return { read: { operation, options: handler.plan?.(args) ?? {} } };
      return { done: { data: handler.project(results[0], args), link: "" } };
    },
  });
}
