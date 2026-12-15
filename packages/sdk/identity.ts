// Plugin identity and operation references shared by every manifest. The
// planner registry (index.ts), the tool manifest (tools.ts) and the Apps setup
// manifest (setup.ts) all validate ids and operations with these rules, so a
// reference written in one manifest means the same planner operation in the
// others and in the host's versioned invocation (PAS-3921).
//
// This module is pure: it is safe inside a QuickJS bundle.

/** A plugin id: the `plugins/<id>` directory, planner id and tool prefix. */
export const PLUGIN_ID = /^[a-z][a-z0-9_]{0,47}$/;

/** A planner operation name, unique within one plugin. */
export const OPERATION = /^[A-Za-z][A-Za-z0-9_]{0,47}$/;

/**
 * One approved planner operation of one plugin revision. Tool calls, dynamic
 * option reads and connection tests all reach a planner through this shape.
 * `revision` is the manifest revision the reference was read from. The host
 * refuses a reference whose revision is not the one it has loaded.
 */
export interface OperationRef {
  plugin: string;
  revision: string;
  operation: string;
}

/** Whether a value is a valid plugin id. */
export function isPluginId(value: unknown): value is string {
  return typeof value === "string" && PLUGIN_ID.test(value);
}

/** Whether a value is a valid operation name. */
export function isOperation(value: unknown): value is string {
  return typeof value === "string" && OPERATION.test(value);
}

/**
 * The `<plugin>/<operation>` key the Rust host uses for bindings and that
 * `fixtures/tool-cases.json` uses for host cases.
 */
export function operationKey(plugin: string, operation: string): string {
  if (!isPluginId(plugin) || !isOperation(operation))
    throw new Error("Invalid operation reference");
  return `${plugin}/${operation}`;
}

/** Split a `<plugin>/<operation>` key, rejecting anything else. */
export function parseOperationKey(key: unknown): { plugin: string; operation: string } {
  if (typeof key !== "string") throw new Error("Invalid operation reference");
  const parts = key.split("/");
  if (parts.length !== 2 || !isPluginId(parts[0]) || !isOperation(parts[1]))
    throw new Error("Invalid operation reference");
  return { plugin: parts[0], operation: parts[1] };
}
