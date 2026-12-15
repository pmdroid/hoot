import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { client } from "./api";
import { Dashboard } from "./Dashboard";
import { SignIn } from "./SignIn";
import { Mark } from "./shared";
import type { Page, Settings, LoginSession } from "./types";

const invited = new URLSearchParams(location.search).get("setup_channel");
if (invited && /^C[A-Z0-9]{1,63}$/.test(invited)) {
  sessionStorage.setItem("hoot-channel", invited);
  history.replaceState(null, "", "/");
}

type Destination = { page: Page; message?: string; failedLogin: boolean };
type State = { session: LoginSession; settings?: Settings } | { error: unknown };
function App() {
  const github = new URLSearchParams(location.search).get("github");
  const linear = new URLSearchParams(location.search).get("linear");
  const [destination, setDestination] = useState<Destination>(() => ({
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
  }));
  const [status, setStatus] = useState<State>();
  const [controller] = useState(() => new AbortController());
  useEffect(() => () => controller.abort(), [controller]);
  const { message, page, failedLogin } = destination;

  useEffect(() => {
    if (failedLogin || linear || github) history.replaceState(null, "", "/");
    const { signal } = controller;
    const request = client(signal);
    async function load() {
      const session = await request<LoginSession>("session");
      const allowed = !failedLogin && (session.role === "owner" || session.role === "admin");
      const settings = allowed ? await request<Settings>("settings") : undefined;
      if (!signal.aborted) setStatus({ session, settings });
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

  if (!status)
    return (
      <main className="loading">
        <Mark name="owl" size={60} />
        <p role="status">Opening your workspace…</p>
      </main>
    );
  if ("session" in status && status.settings && status.session.role !== "anonymous") {
    const safePage = page === "admins" && status.session.role !== "owner" ? "home" : page;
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
