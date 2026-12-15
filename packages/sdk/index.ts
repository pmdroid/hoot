import { OPERATION, PLUGIN_ID } from "./identity.js";

/** REST option keys. */
const NAME = /^[a-z][a-z0-9_]{0,47}$/;

/** Plugins are deterministic planners. Only the Rust host holds credentials. */
export interface Invocation {
  operation: string;
  args: Record<string, any>;
  results: any[];
}

/** Scalar values a REST plan may pass to the host. */
export type ReadOption = string | number | boolean;

export type Step =
  | { request: { operation: string; query: string; variables?: Record<string, unknown> } }
  | { read: { operation: string; options: Record<string, ReadOption> } }
  | { done: { data: unknown; link: string } };

export interface Plugin<Operation extends string = string> {
  id: string;
  /**
   * Operations this planner handles. Optional for GraphQL plugins during
   * migration. Tool declarations can bind only to listed operations.
   */
  operations?: readonly Operation[];
  run(input: Invocation): Step;
}

const has = (value: object, key: string) => Object.prototype.hasOwnProperty.call(value, key);

function plain(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) return false;
  const proto = Object.getPrototypeOf(value);
  return proto === Object.prototype || proto === null;
}

function operationList(value: unknown): readonly string[] {
  if (
    !Array.isArray(value) ||
    value.some((op) => typeof op !== "string" || !OPERATION.test(op)) ||
    new Set(value).size !== value.length
  )
    throw new Error("Invalid plugin registration");
  return Object.freeze([...value]);
}

export function definePlugin<const Operation extends string = string>(
  plugin: Plugin<Operation>,
): Plugin<Operation> {
  if (!plain(plugin) || !PLUGIN_ID.test(plugin.id) || typeof plugin.run !== "function") {
    throw new Error("Invalid plugin registration");
  }
  if (plugin.operations === undefined) return Object.freeze({ ...plugin });
  return Object.freeze({
    ...plugin,
    operations: operationList(plugin.operations) as readonly Operation[],
  });
}

export function register(plugin: Plugin, expectedId: string) {
  if (plugin.id !== expectedId) throw new Error("Wrong plugin");
  Object.defineProperty(globalThis, "hootRun", {
    value: (input: Invocation) => plugin.run(input),
    configurable: false,
    writable: false,
  });
}

/** One named REST read. The host maps `operation` and `options` to a fixed endpoint. */
export interface RestHandler {
  /** Choose host-approved options such as `limit` from the arguments. Defaults to none. */
  plan?: (args: Invocation["args"]) => Record<string, ReadOption>;
  /** Reduce the host's response to the fields that may be shared. Return a plain object. */
  project: (data: any, args: Invocation["args"]) => Record<string, unknown>;
}

function options(value: unknown): Record<string, ReadOption> {
  if (!plain(value)) throw new Error("Invalid REST options");
  for (const [key, option] of Object.entries(value)) {
    const ok =
      typeof option === "boolean" ||
      (typeof option === "number" && Number.isSafeInteger(option)) ||
      (typeof option === "string" && option.length <= 256);
    if (!NAME.test(key) || !ok) throw new Error("Invalid REST options");
  }
  return value as Record<string, ReadOption>;
}

/**
 * A plugin whose every operation is exactly one read followed by a summary.
 * The host owns endpoints, credentials, retries, response limits and links,
 * and rejects any operation or option it has not approved.
 */
export function defineRestPlugin<Handlers extends Record<string, RestHandler>>(
  id: string,
  handlers: Handlers,
): Plugin<Extract<keyof Handlers, string>> {
  if (!plain(handlers)) throw new Error("Invalid plugin registration");
  for (const [operation, handler] of Object.entries(handlers)) {
    if (
      !OPERATION.test(operation) ||
      !plain(handler) ||
      typeof handler.project !== "function" ||
      (handler.plan !== undefined && typeof handler.plan !== "function")
    )
      throw new Error("Invalid plugin registration");
  }
  return definePlugin({
    id,
    operations: Object.keys(handlers) as Extract<keyof Handlers, string>[],
    run({ operation, args, results }) {
      if (typeof operation !== "string" || !has(handlers, operation))
        throw new Error("Unknown REST operation");
      if (!plain(args) || !Array.isArray(results) || results.length > 1)
        throw new Error("Invalid REST step");
      const handler = handlers[operation];
      if (!results.length)
        return { read: { operation, options: options(handler.plan ? handler.plan(args) : {}) } };
      const data = handler.project(results[0], args);
      if (!plain(data)) throw new Error("Invalid REST result");
      return { done: { data, link: "" } };
    },
  });
}
