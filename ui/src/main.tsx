import { useBrowserTraversal } from "./navigation";
import { BrowserRouter, useNavigate } from "react-router";
import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { client } from "./api";
import { Dashboard } from "./Dashboard";
import {
  ChannelApp,
  clearSavedDestination,
  destinationFromSearch,
  destinationUrl,
  rememberDestination,
  savedDestination,
} from "./Channels";
import type { ChannelDestination } from "./Channels";
import { workspacePageFromSearch } from "./routes";
import { forgetChannels } from "./Shell";
import { SignIn } from "./SignIn";
import { Mark } from "./shared";
import { PLUGIN_ID } from "./setup";
import type { Page, Settings, LoginSession, Session } from "./types";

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
        ? "Connected. Saving did not share this app with any channel. Review channel access in Activation."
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
type State = { session: LoginSession; settings?: Settings } | { error: unknown };
function App() {
  const route = useNavigate();
  const [destination, setDestination] = useState<Destination>(() => {
    const query = new URLSearchParams(location.search);
    const github = query.get("github");
    const linear = query.get("linear");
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
    if (github || linear)
      return {
        page:
          github === "connected" || linear === "connected" ? "apps" : github ? "github" : "linear",
        message:
          github === "connected"
            ? "GitHub connected. Review channel access in Apps."
            : github === "failed"
              ? "GitHub connection failed. Check the setup URL, installation owner and repository access, then try again."
              : linear === "connected"
                ? "Linear app connected. Review channel access in Apps."
                : linear === "failed"
                  ? "Linear authorization failed. Check workspace access and try again."
                  : undefined,
        failedLogin: false,
      };
    return {
      page: workspacePageFromSearch(location.search),
      failedLogin: query.get("auth") === "denied",
    };
  });
  const [channelDestination, setChannelDestination] = useState<ChannelDestination | undefined>(
    destinationFromSearch,
  );
  const [status, setStatus] = useState<State>();
  const [controller] = useState(() => new AbortController());
  useEffect(() => () => controller.abort(), [controller]);
  const { message, page, failedLogin } = destination;

  useEffect(() => {
    const query = new URLSearchParams(location.search);
    if (failedLogin || query.has("github") || query.has("linear"))
      void route("/", { replace: true });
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
      const allowed =
        !channelDestination &&
        !failedLogin &&
        (session.role === "owner" || session.role === "admin");
      const settings = allowed ? await request<Settings>("settings") : undefined;
      if (!signal.aborted) setStatus({ session, settings });
    }
    load().catch((error) => {
      if (!signal.aborted) setStatus({ error });
    });
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Run once with the initial OAuth return parameters.
  }, [destination, controller, failedLogin, channelDestination]);

  useBrowserTraversal(() => {
    const channel = destinationFromSearch();
    setChannelDestination((previous) =>
      previous && channel && destinationUrl(previous) === destinationUrl(channel)
        ? previous
        : channel,
    );
    const next = workspacePageFromSearch(location.search);
    setDestination((value) =>
      value.page === next && !value.message ? value : { ...value, page: next, message: undefined },
    );
  });

  function reload(message?: string, page: Page = "home") {
    setStatus(undefined);
    setDestination({ message, page, failedLogin: false });
  }

  const current = status && "session" in status ? status.session : undefined;
  const signed = current && current.role !== "anonymous" ? current : undefined;
  const settings = status && "settings" in status ? status.settings : undefined;
  const privileged = signed?.role === "owner" || signed?.role === "admin";
  // Crossing from a channel to the workspace loads settings again; never show
  // the sign-in screen (or stale privileged content) while that request runs.
  const waitingForSettings =
    !!signed && !channelDestination && !failedLogin && privileged && !settings;

  async function signOut() {
    if (!signed) return;
    try {
      await client(controller.signal, signed.csrf)("logout", null);
    } catch {
      /* the session may already be gone */
    }
    clearSavedDestination();
    forgetChannels(signed);
    reload("You’ve signed out.");
  }

  function openWorkspace(href: string) {
    void route(href);
    clearSavedDestination();
    setChannelDestination(destinationFromSearch(new URL(href, location.origin).search));
    setDestination((value) => ({
      ...value,
      page: workspacePageFromSearch(new URL(href, location.origin).search),
      message: undefined,
    }));
  }

  if (!status || waitingForSettings)
    return (
      <main className="loading">
        <Mark name="owl" size={60} />
        <p role="status">Opening your workspace…</p>
      </main>
    );
  if (signed && channelDestination) {
    return (
      <ChannelApp
        session={signed as Session}
        initial={channelDestination}
        onGlobal={openWorkspace}
        onSignOut={signOut}
      />
    );
  }
  if (signed && settings) {
    const saved = sessionStorage.getItem("hoot-app");
    sessionStorage.removeItem("hoot-app");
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
        session={signed as Session}
        initial={settings}
        reload={reload}
        onChannel={setChannelDestination}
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
      navigate={openWorkspace}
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
