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
  const github = new URLSearchParams(location.search).get("github");
  const linear = new URLSearchParams(location.search).get("linear");
  const [destination, setDestination] = useState<Destination>(() => {
    const query = new URLSearchParams(location.search);
    if (query.has("projects") && !query.has("auth"))
      return { page: "projects", failedLogin: false };
    if (query.has("memory") && !query.has("auth")) return { page: "memory", failedLogin: false };
    const app = appDestination();
    if (app) return { ...app, failedLogin: false };
    return {
      page:
        github === "connected"
          ? "apps"
          : github === "failed"
            ? "github"
            : linear === "connected"
              ? "apps"
              : linear === "failed"
                ? "linear"
                : "home",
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
      failedLogin: new URLSearchParams(location.search).get("auth") === "denied",
    };
  });
  const [channelDestination, setChannelDestination] = useState<ChannelDestination | undefined>(
    initialChannelDestination,
  );
  const [status, setStatus] = useState<State>();
  const [controller] = useState(() => new AbortController());
  useEffect(() => () => controller.abort(), [controller]);
  const { message, page, failedLogin } = destination;

  useEffect(() => {
    if (failedLogin || linear || github) history.replaceState(null, "", "/");
    else if (
      destination.page.startsWith("app:") &&
      new URLSearchParams(location.search).has("connect")
    )
      history.replaceState(null, "", location.pathname + "?app=" + destination.page.slice(4));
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

  function reload(message?: string, page: Page = "home") {
    setStatus(undefined);
    setDestination({ message, page, failedLogin: false });
  }

  if (!status)
    return (
      <main className="loading">
        <Mark name="owl" size={60} />
        <p role="status">Opening your workspace…</p>
      </main>
    );
  if ("session" in status && channelDestination && status.session.role !== "anonymous") {
    const signed = status.session as Session;
    return (
      <ChannelApp
        session={signed}
        initial={channelDestination}
        onGlobal={() => {
          clearSavedDestination();
          setChannelDestination(undefined);
          history.replaceState(null, "", "/");
          reload();
        }}
      />
    );
  }
  if ("session" in status && status.settings && status.session.role !== "anonymous") {
    const saved = sessionStorage.getItem("hoot-app");
    sessionStorage.removeItem("hoot-app");
    const safePage =
      page === "admins" && status.session.role !== "owner"
        ? "home"
        : page === "home" && saved && PLUGIN_ID.test(saved)
          ? (("app:" + saved) as Page)
          : page;
    return (
      <Dashboard
        initialMessage={message}
        initialPage={sessionStorage.getItem("hoot-channel") ? "activation" : safePage}
        session={status.session}
        initial={status.settings}
        reload={reload}
      />
    );
  }
  const current = "session" in status ? status.session : undefined;
  return (
    <SignIn
      current={current}
      failedLogin={failedLogin}
      loadError={"error" in status ? status.error : undefined}
      message={message}
      request={client(controller.signal, current?.role === "anonymous" ? undefined : current?.csrf)}
      reload={reload}
    />
  );
}

// Drop the entire React tree on navigation, including any typed credentials.
// Restoring a cached browser tab always checks the server session again.
const container = document.getElementById("hoot")!;
function mount() {
  const root = createRoot(container);
  root.render(<App />);
  window.addEventListener("pagehide", () => root.unmount(), { once: true });
}
mount();
window.addEventListener("pageshow", (event) => {
  if (event.persisted) mount();
});
