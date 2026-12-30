import { BrowserRouter, useLocation, useNavigate } from "react-router";
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { client } from "./api";
import { Dashboard } from "./Dashboard";
import {
  clearSavedDestination,
  destinationFromSearch,
  destinationUrl,
  rememberDestination,
  savedDestination,
} from "./Channels";
import type { ChannelDestination } from "./Channels";
import { workspacePageFromSearch } from "./routes";
import { SignIn } from "./SignIn";
import { Mark } from "./shared";
import { PLUGIN_ID } from "./setup";
import { isGitHubCodeMethod } from "./githubCode";
import type { Page, LoginSession } from "./types";

const invited = new URLSearchParams(location.search).get("setup_channel");
if (invited && /^C[A-Z0-9]{1,63}$/.test(invited)) {
  sessionStorage.setItem("hoot-channel", invited);
  history.replaceState(null, "", "/");
}

// `/?app=<id>` opens a generated setup screen. The host returns to it from an
// OAuth redirect or App installation with `connect=connected|failed`.
function appDestination(): { page: Page; message?: string } | undefined {
  const query = new URLSearchParams(location.search);
  const id = query.get("app");
  if (!id || !PLUGIN_ID.test(id)) return undefined;
  // Keep the address through a Slack sign-in, which returns to the root.
  sessionStorage.setItem("hoot-app", id);
  const result = query.get("connect");
  return {
    page: ("app:" + id) as Page,
    message:
      result === "connected"
        ? isGitHubCodeMethod(id)
          ? "GitHub Code connected. Repository access follows each channel's policy."
          : "Connected. Saving did not share this app with any channel. Review channel access in Activation."
        : result === "failed"
          ? "The connection was not completed. Check the app's settings and try again."
          : undefined,
  };
}

function initialChannelDestination(): ChannelDestination | undefined {
  const current = destinationFromSearch();
  if (current) {
    rememberDestination(current);
    return current;
  }
  // Keep any setup, member or OAuth callback query intact; restore a saved
  // channel destination only after Slack returns to the bare root URL.
  if (location.pathname !== "/" || location.search !== "") return undefined;
  const saved = savedDestination();
  if (saved) {
    history.replaceState(null, "", destinationUrl(saved));
    return saved;
  }
  return undefined;
}

type Destination = { page: Page; message?: string; failedLogin: boolean };
type State = { session: LoginSession } | { error: unknown };
function App() {
  const route = useNavigate();
  const [destination, setDestination] = useState<Destination>(() => {
    const query = new URLSearchParams(location.search);
    const app = appDestination();
    const nativeOAuth = query.get("native_mcp_oauth");
    if (nativeOAuth === "connected" || nativeOAuth === "failed")
      return {
        page: "apps",
        failedLogin: false,
        message:
          nativeOAuth === "connected"
            ? "OAuth sign-in returned to Hoot. Review the server’s status below."
            : "OAuth sign-in did not complete. Review the registered app and try again.",
      };
    if (app) return { ...app, failedLogin: false };
    return {
      page: workspacePageFromSearch(location.search),
      failedLogin: query.get("auth") === "denied",
    };
  });
  const channel = destinationFromSearch(useLocation().search);
  const [status, setStatus] = useState<State>();
  const [controller] = useState(() => new AbortController());
  useEffect(() => () => controller.abort(), [controller]);
  const { message, page, failedLogin } = destination;

  useEffect(() => {
    if (failedLogin) void route("/", { replace: true });
    else if (
      destination.page.startsWith("app:") &&
      new URLSearchParams(location.search).has("connect")
    )
      void route(location.pathname + "?app=" + destination.page.slice(4), { replace: true });
    const { signal } = controller;
    const request = client(signal);
    async function load() {
      const session = await request<LoginSession>("session");
      if (session.role !== "anonymous") clearSavedDestination();
      if (!signal.aborted) setStatus({ session });
    }
    load().catch((error) => {
      if (!signal.aborted) setStatus({ error });
    });
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Run once with the initial OAuth return parameters.
  }, [destination, controller, failedLogin]);

  function reload(message?: string, page: Page = "home") {
    setStatus(undefined);
    setDestination({ message, page, failedLogin: false });
  }

  const current = status && "session" in status ? status.session : undefined;
  const signed = current && current.role !== "anonymous" ? current : undefined;
  const privileged = signed?.role === "owner" || signed?.role === "admin";

  if (!status)
    return (
      <main className="loading">
        <Mark name="owl" size={60} />
        <p role="status">Opening your workspace…</p>
      </main>
    );
  if (signed && !failedLogin && (privileged || channel)) {
    const saved = privileged && !channel && sessionStorage.getItem("hoot-app");
    if (saved) sessionStorage.removeItem("hoot-app");
    const safePage =
      page === "admins" && signed.role !== "owner"
        ? "home"
        : page === "home" && saved && PLUGIN_ID.test(saved)
          ? (("app:" + saved) as Page)
          : page;
    return (
      <Dashboard
        initialMessage={message}
        initialPage={sessionStorage.getItem("hoot-channel") ? "activation" : safePage}
        session={signed}
        channel={channel}
        reload={reload}
      />
    );
  }
  return (
    <SignIn
      current={current}
      failedLogin={failedLogin}
      loadError={"error" in status ? status.error : undefined}
      message={message}
      request={client(controller.signal, current?.role === "anonymous" ? undefined : current?.csrf)}
      reload={reload}
      navigate={(href) => void route(href)}
    />
  );
}

// Drop the entire React tree on navigation, including any typed credentials.
// Restoring a cached browser tab always checks the server session again.
const container = document.getElementById("hoot")!;
initialChannelDestination();

function mount() {
  const root = createRoot(container);
  root.render(
    <BrowserRouter>
      <App />
    </BrowserRouter>,
  );
  window.addEventListener("pagehide", () => root.unmount(), { once: true });
}
mount();
window.addEventListener("pageshow", (event) => {
  if (event.persisted) mount();
});
