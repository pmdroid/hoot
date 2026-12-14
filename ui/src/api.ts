import type { Request } from "./types";

export class ApiError extends Error {
  constructor(
    public readonly status: number,
    message: string,
  ) {
    super(message);
  }
}

// A request belongs to the current page, even if a picker has a shorter
// lifetime. A late response must never re-enable a channel after a pause.
export function client(page: AbortSignal, csrf?: string): Request {
  return async <T>(path: string, body?: object | null, extra?: AbortSignal) => {
    const headers = new Headers({ Accept: "application/json" });
    const post = body !== undefined;
    if (post) {
      if (!csrf) throw new ApiError(403, "Please sign in to continue.");
      headers.set("X-CSRF-Token", csrf);
    }
    if (body != null) headers.set("Content-Type", "application/json");
    const signal = extra ? AbortSignal.any([page, extra]) : page;
    const response = await fetch("/api/" + path, {
      headers,
      signal,
      method: post ? "POST" : "GET",
      body: body == null ? undefined : JSON.stringify(body),
      credentials: "same-origin",
      mode: "same-origin",
      redirect: "error",
      cache: "no-store",
      referrerPolicy: "same-origin",
    });
    const data = response.status === 204 ? undefined : await response.json().catch(() => null);
    signal.throwIfAborted();
    if (!response.ok || data === null) {
      const message =
        typeof data?.error === "string"
          ? data.error
          : "Hoot could not confirm the result. Reload to check the latest settings.";
      throw new ApiError(response.status, message);
    }
    return data as T;
  };
}
