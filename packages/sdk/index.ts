export { mcp } from "./mcp.js";
import { declareSkills, type SkillPlugin, type SkilledProvider } from "./skills.js";
import type { ProviderTools } from "./tools.js";
export { defineSkill, type Skill, type SkilledProvider } from "./skills.js";
import { OPERATION, PLUGIN_ID } from "./identity.js";

/** REST option keys. */
const NAME = /^[a-z][a-z0-9_]{0,47}$/;

/** Plugins are deterministic planners. Only the Rust host holds credentials. */
export interface Invocation {
  operation: string;
  args: Record<string, any>;
  results: any[];
  /** Host-pinned inputs for a bounded, grant-scoped read. */
  resource?: Record<string, string>;
  now?: number;
  links?: string[];
  connection?: { resource: Record<string, string>; mode: "oauth" | "exchange" | "discovery" };
  /**
   * Set by the generic tool dispatcher only. `read` answers a read tool,
   * `preview` drafts a write for confirmation and `commit` applies the
   * confirmed draft passed as `target`. Provider hosts omit it.
   */
  phase?: Phase;
  target?: Record<string, unknown>;
}

export type Phase = "read" | "preview" | "commit";

/** Version of {@link HostInvocation}. Stored proposals carry it. */
export const INVOCATION_VERSION = 1;

/**
 * What the host records for one manifest tool call, in Rust
 * `crate::tools::Invocation`. Rig calls, stored proposals and confirmations
 * all carry it, so a replay is checked against the same build revision,
 * declared operation, capabilities and validated arguments.
 */
export interface HostInvocation {
  version: typeof INVOCATION_VERSION;
  plugin: string;
  /** Digest of the reviewed tool manifest compiled into the binary. */
  revision: string;
  /** Advertised tool name, or an approved legacy alias of it. */
  tool: string;
  operation: string;
  /** Connection of the approved channel grant the call runs through. The host sets it from the live grant and checks it again on replay and confirmation. */
  connection: string | null;
  args: Record<string, unknown>;
  /** Host capability references, sorted. */
  capabilities: string[];
}

/** Scalar values a REST plan may pass to the host. */
export type ReadOption = string | number | boolean;

export type Step =
  | { request: { operation: string; query: string; variables?: Record<string, unknown> } }
  | { read: { operation: string; options: Record<string, ReadOption> } }
  | { call: Call }
  | { done: { data: unknown; link: string } }
  /** A reviewed, billable cloud agent launch. Only the host sends it, after confirmation. */
  | { launch: { body: Record<string, unknown> } }
  | { propose: { summary: string; data: Record<string, unknown> } };

export interface Plugin<Operation extends string = string> {
  id: string;
  /**
   * Operations this planner handles. Optional for GraphQL plugins during
   * migration. Tool declarations can bind only to listed operations.
   */
  operations?: readonly Operation[];
  workflow?: {
    command(text: string, mode: string): WorkflowCall | null;
    replay(action: Record<string, unknown>): WorkflowCall | null;
  };
  run(input: Invocation): Step;
}

interface WorkflowCall {
  operation: string;
  input: unknown;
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

export function definePlugin<const Id extends string, const Tools extends ProviderTools>(
  plugin: SkillPlugin<Id, Tools>,
): SkilledProvider;
export function definePlugin<const Operation extends string = string>(
  plugin: Plugin<Operation>,
): Plugin<Operation>;
export function definePlugin<Operation extends string>(
  plugin: Plugin<Operation> | SkillPlugin,
): Plugin<Operation> | SkilledProvider {
  if (plugin && typeof plugin === "object" && "skills" in plugin) return declareSkills(plugin);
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
    value: (input: Invocation & { workflow?: string }) => {
      if (input.workflow === "command")
        return plugin.workflow?.command(input.args.text, input.args.mode) ?? {};
      if (input.workflow === "replay") return plugin.workflow?.replay(input.args.action) ?? {};
      return plugin.run(input);
    },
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

/**
 * One request planned against an operation from the plugin's access
 * declaration (`access.ts`). The host fills `params` into the declared route,
 * accepts only declared `query` names, places the credential and performs
 * the request. For GraphQL operations `body` holds the variables only.
 */
export interface Call {
  operation: string;
  params: Record<string, string | number>;
  query: Record<string, ReadOption | string[]>;
  body: Record<string, unknown> | null;
}

/** One declared HTTP operation. Only reads may request additional pages. */
export interface HttpHandler {
  plan?: (args: Invocation["args"]) => Partial<Omit<Call, "operation">>;
  next?: (
    pages: readonly any[],
    args: Invocation["args"],
  ) => Partial<Omit<Call, "operation">> | null;
  project: (data: any, args: Invocation["args"], pages: readonly any[]) => Record<string, unknown>;
}

function call(operation: string, value: unknown): Call {
  if (!plain(value)) throw new Error("Invalid HTTP call");
  const { params = {}, query = {}, body = null, ...rest } = value as Record<string, unknown>;
  if (Object.keys(rest).length || !plain(params) || (body !== null && !plain(body)))
    throw new Error("Invalid HTTP call");
  for (const [key, param] of Object.entries(params)) {
    const ok =
      (typeof param === "string" && param.length > 0 && param.length <= 256) ||
      (typeof param === "number" && Number.isSafeInteger(param));
    if (!NAME.test(key) || !ok) throw new Error("Invalid HTTP call");
  }
  return {
    operation,
    params: params as Call["params"],
    query: options(query),
    body: body as Call["body"],
  };
}

/**
 * A plugin whose operations use declared HTTP calls followed by a
 * summary. Writes are confirmed and receipted by the host before they run.
 * Handler names must match the operations in the plugin's access declaration.
 */
export function defineHttpPlugin<Handlers extends Record<string, HttpHandler>>(
  id: string,
  handlers: Handlers,
): Plugin<Extract<keyof Handlers, string>> {
  if (!plain(handlers)) throw new Error("Invalid plugin registration");
  for (const [operation, handler] of Object.entries(handlers)) {
    if (
      !OPERATION.test(operation) ||
      !plain(handler) ||
      typeof handler.project !== "function" ||
      (handler.next !== undefined && typeof handler.next !== "function") ||
      (handler.plan !== undefined && typeof handler.plan !== "function")
    )
      throw new Error("Invalid plugin registration");
  }
  return definePlugin({
    id,
    operations: Object.keys(handlers) as Extract<keyof Handlers, string>[],
    run({ operation, args, results }) {
      if (typeof operation !== "string" || !has(handlers, operation))
        throw new Error("Unknown HTTP operation");
      if (!plain(args) || !Array.isArray(results) || results.length > 5)
        throw new Error("Invalid HTTP step");
      const handler = handlers[operation];
      if (!results.length) return { call: call(operation, handler.plan ? handler.plan(args) : {}) };
      if (handler.next) {
        const page = handler.next(results, args);
        if (page !== null) return { call: call(operation, page) };
      } else if (results.length !== 1) throw new Error("Unexpected HTTP page");
      const data = handler.project(results[0], args, results);
      if (!plain(data)) throw new Error("Invalid HTTP result");
      return { done: { data, link: "" } };
    },
  });
}

/** One operation run by the generic tool dispatcher. No network access yet. */
export type ToolHandler =
  | {
      /** Answer a read tool. The host checks the result against its output schema. */
      read: (args: Invocation["args"]) => Record<string, unknown>;
    }
  | {
      /**
       * Draft a change. `summary` is the exact text the requester confirms.
       * The host repeats this step on confirmation and refuses if it changed.
       */
      preview: (args: Invocation["args"]) => { summary: string; data: Record<string, unknown> };
      /** Apply the confirmed draft. Runs only after the requester confirms. */
      commit: (
        args: Invocation["args"],
        target: Record<string, unknown>,
      ) => Record<string, unknown>;
    };

/**
 * A plugin whose tools need no provider-specific Rust. Hoot validates the
 * arguments and the result, enforces read and write access from the manifest
 * and stages every write as a proposal that only the requester can confirm.
 */
export function defineToolPlugin<Handlers extends Record<string, ToolHandler>>(
  id: string,
  handlers: Handlers,
): Plugin<Extract<keyof Handlers, string>> {
  if (!plain(handlers)) throw new Error("Invalid plugin registration");
  for (const [operation, handler] of Object.entries(handlers)) {
    const read = plain(handler) && typeof (handler as any).read === "function";
    const write =
      plain(handler) &&
      typeof (handler as any).preview === "function" &&
      typeof (handler as any).commit === "function";
    if (!OPERATION.test(operation) || read === write)
      throw new Error("Invalid plugin registration");
  }
  return definePlugin({
    id,
    operations: Object.keys(handlers) as Extract<keyof Handlers, string>[],
    run({ operation, args, results, phase, target }) {
      if (typeof operation !== "string" || !has(handlers, operation))
        throw new Error("Unknown operation");
      if (!plain(args) || !Array.isArray(results) || results.length)
        throw new Error("Invalid tool step");
      const handler = handlers[operation] as any;
      if (phase === "read" && handler.read)
        return { done: { data: result(handler.read(args)), link: "" } };
      if (phase === "preview" && handler.preview) {
        const draft = handler.preview(args);
        if (!plain(draft) || typeof draft.summary !== "string")
          throw new Error("Invalid tool draft");
        return { propose: { summary: draft.summary, data: result(draft.data) } };
      }
      if (phase === "commit" && handler.commit && plain(target))
        return { done: { data: result(handler.commit(args, target)), link: "" } };
      throw new Error("Invalid tool phase");
    },
  });
}

function result(value: unknown): Record<string, unknown> {
  if (!plain(value)) throw new Error("Invalid tool result");
  return value;
}
