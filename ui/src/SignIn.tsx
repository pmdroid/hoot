import { Preferences } from "./Preferences";
import { Projects, projectDescription } from "./Projects";
import { useState } from "react";
import { Memory, description } from "./Memory";
import { Brand, Guide, Heading, Mark, Notice, Person } from "./shared";
import type { Request, LoginSession } from "./types";

type Props = {
  current?: LoginSession;
  failedLogin: boolean;
  message?: string;
  loadError?: unknown;
  request: Request;
  reload: (message?: string) => void;
};
export function SignIn({ current, failedLogin, message, loadError, request, reload }: Props) {
  const [pending, setPending] = useState("");
  const [error, setError] = useState<unknown>();
  const signed = current?.role !== "anonymous" ? current : undefined;
  async function change(path: "logout" | "claim") {
    if (pending) return;
    setPending(path === "claim" ? "Confirming ownership…" : "Signing out…");
    setError(undefined);
    try {
      await request(path, null);
      reload(path === "logout" ? "You’ve signed out." : "");
    } catch (e) {
      setPending("");
      setError(e);
    }
  }

  const notice = <Notice error={error} message={pending || message} />;
  const login = (text = "Sign in with Slack") => (
    <a href="/auth/slack" className="button primary">
      <Mark name="slack" size={21} />
      {text}
    </a>
  );
  const logout = (
    <button disabled={!!pending} className="link" onClick={() => change("logout")}>
      Sign out
    </button>
  );
  const info = signed && <Person user={signed} caption={signed.team + " · " + signed.slack_role} />;
  const projects = new URLSearchParams(location.search).has("projects");
  if (signed && !failedLogin && (projects || new URLSearchParams(location.search).has("memory"))) {
    return (
      <>
        <header className="member-memory">
          <Brand />
          <a href="/">Workspace</a>
          <div className="row account">
            {info}
            {logout}
          </div>
        </header>
        <main>
          <div className="banner">
            <Heading>{projects ? "Projects" : "Memory"}</Heading>
            <p>{projects ? projectDescription : description}</p>
          </div>
          <div className="content stack">
            {notice}
            {projects ? (
              <Projects request={request} />
            ) : (
              <>
                <Preferences request={request} />
                <Memory request={request} />
              </>
            )}
          </div>
        </main>
      </>
    );
  }
  const memory = <a href="/?memory">Memory</a>;
  function content() {
    if (!current)
      return (
        <>
          <Heading>Workspace unavailable</Heading>
          <Notice error={loadError} />
          <button className="button" onClick={() => reload()}>
            Try again
          </button>
          {login()}
        </>
      );
    if (failedLogin)
      return (
        <>
          <Heading>Slack sign-in failed</Heading>
          <p>
            Use an active account in the installed Slack workspace. If the link expired, start
            sign-in again.
          </p>
          {signed ? (
            <Person user={signed} caption={signed.team + " · Previous session"} />
          ) : (
            <code>{current.team_id}</code>
          )}
          {notice}
          {login()}
          {signed && logout}
        </>
      );
    if (current.role === "claim")
      return (
        <>
          <Heading>Become Hoot owner</Heading>
          <p>Slack verified your workspace role.</p>
          {info}
          <div className="tight divider">
            <strong>What you’ll manage</strong>
            <p>
              Connect shared apps, choose the Slack channel and appoint Hoot admins. Only the owner
              can transfer ownership.
            </p>
          </div>
          {notice}
          <button className="button primary" disabled={!!pending} onClick={() => change("claim")}>
            Claim ownership →
          </button>
          {memory}
          <a href="/?projects">Projects</a>
          {logout}
        </>
      );
    if (signed)
      return (
        <>
          <Heading>Dashboard access required</Heading>
          {info}
          <p>
            Ask your Hoot owner to add you as an admin. A Slack workspace owner or admin must claim
            Hoot first.
          </p>
          <p>You can still ask @Hoot in the active channel.</p>
          {notice}
          {login("Use another Slack account")}
          {memory}
          <a href="/?projects">Projects</a>
          {logout}
        </>
      );
    return (
      <>
        <Heading>Welcome to Hoot</Heading>
        <p>Sign in to manage your team’s apps, AI model and Slack channel.</p>
        {notice}
        <div className="row">
          <Mark name="slack" size={30} />
          <div className="tight">
            <strong>Slack workspace</strong>
            <code>{current.team_id}</code>
          </div>
        </div>
        {login()}
        <div className="tight divider">
          <strong>First-time setup</strong>
          <p>
            The first verified workspace owner or admin to confirm ownership becomes the Hoot owner.
          </p>
        </div>
        <small>Your teammates can ask @Hoot in Slack without signing in here.</small>
      </>
    );
  }
  return (
    <main className="signin">
      <div className="portrait">
        <Brand />
      </div>
      <div className="auth">
        <div className="stack">
          {content()}
          <Guide provider="slack" />
        </div>
      </div>
    </main>
  );
}
