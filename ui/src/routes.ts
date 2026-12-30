import { PLUGIN_ID } from "./setup";
import type { Page } from "./types";

/**
 * Workspace destinations are addressable in the unified shell. Legacy query
 * parameters keep working so old bookmarks and OAuth returns still land.
 */
export function workspacePageFromSearch(search: string): Page {
  const query = new URLSearchParams(search);
  if (query.has("usage")) return "usage";
  if (query.has("activity")) return "activity";
  if (query.has("connections"))
    return query.get("provider") === "openrouter" ? "openrouter" : "apps";
  if (query.has("activation")) return "activation";
  const settings = query.get("settings");
  if (settings === "intelligence") return "intelligence";
  if (settings === "costs") return "costs";
  if (settings === "administrators") return "administrators";
  if (settings === "security") return "security";
  if (settings === "sandboxes") return "sandboxes";
  if (settings === "advanced") return "advanced";
  if (settings) return "settings";
  if (query.has("memory")) return "memory";
  const app = query.get("app");
  if (app && PLUGIN_ID.test(app)) return ("app:" + app) as Page;
  return "home";
}

/** Canonical workspace URL for a page. Memory keeps its own. */
export function workspaceUrl(page: Page): string | undefined {
  if (page === "usage") return "/?usage";
  if (page === "activity") return "/?activity";
  if (page === "memory") return "/?memory";
  if (page.startsWith("app:")) return "/?app=" + encodeURIComponent(page.slice(4));
  if (page === "apps" || page === "plugins") return "/?connections";
  if (page === "activation") return "/?activation";
  if (page === "settings") return "/?settings=general";
  if (page === "openrouter") return "/?connections&provider=openrouter";
  if (page === "intelligence") return "/?settings=intelligence";
  if (page === "costs") return "/?settings=costs";
  if (page === "administrators" || page === "admins") return "/?settings=administrators";
  if (page === "security") return "/?settings=security";
  if (page === "sandboxes") return "/?settings=sandboxes";
  if (page === "advanced") return "/?settings=advanced";
  return "/";
}
