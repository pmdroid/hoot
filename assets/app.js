"use strict";

const root = document.querySelector("#hoot");
const names = { slack: "Slack", openrouter: "OpenRouter", sentry: "Sentry" };
let session, settings;
let screen = new AbortController();

// API and provider strings always become text nodes. No HTML parsing or browser storage.
function el(tag, attrs, ...children) {
  const node = document.createElement(tag);
  if (typeof attrs === "string") node.className = attrs;
  else for (const [key, value] of Object.entries(attrs)) node.setAttribute(key, value);
  node.append(...children.flat().filter(child => child != null));
  return node;
}
const div = (classes, ...children) => el("div", classes, ...children);
const p = text => el("p", "", text);
const small = text => el("small", "", text);
const strong = text => el("strong", "", text);
const code = text => el("code", "", text);
const title = text => el("h2", "", text);
const detail = (heading, text) => div("tight", strong(heading), p(text));
const stack = (...children) => div("stack", ...children);
const card = (...children) => el("section", "panel pad stack", ...children);
const badge = (text, on = false) => el("span", on ? "badge on" : "badge", text);
const mark = (name, size = 32) => el("img", { src: "/assets/" + name + ".png", alt: "", width: size, height: size });
const brand = () => div("row brand", mark("owl", 41), "Hoot");
const notice = () => el("div", { class: "notice", role: "status", "aria-live": "polite" });
const login = text => el("a", { href: "/auth/slack", class: "button primary" }, mark("slack", 21), text);
const input = (hint, value = "") => {
  const field = el("input", { placeholder: hint, autocomplete: "off", spellcheck: "false", required: "" });
  field.value = value;
  return field;
};
const field = (label, control, help) => el("label", "tight", label, control, help ? small(help) : null);

function button(text, action, classes = "button") {
  const b = el("button", { type: "button", class: classes }, text);
  b.addEventListener("click", action);
  return b;
}

function form(fields, submit, run, ...extra) {
  const node = el("form", { class: "stack", autocomplete: "off" }, fields, ...extra, submit);
  submit.type = "submit";
  node.addEventListener("submit", event => {
    event.preventDefault();
    if (!submit.disabled && !submit.hidden) run();
  });
  return node;
}

function status(node, text = "", kind = "") {
  node.className = "notice " + kind;
  node.replaceChildren(text);
}

function showError(node, error) {
  const text = error.status ? error.message : "Lost connection to Hoot. Reload to confirm the latest settings.";
  status(node, text, "error");
  if ([401, 403].includes(error.status)) {
    node.append(el("a", { href: "/auth/slack" }, "Sign in again"));
  } else if (error.status === 409 || !error.status) {
    node.append(" ", button("Reload workspace", () => start(), "link"));
  }
}

async function request(path, body) {
  const headers = { Accept: "application/json" };
  const post = body !== undefined;
  if (post) headers["X-CSRF-Token"] = session.csrf;
  if (body != null) headers["Content-Type"] = "application/json";
  const response = await fetch("/api/" + path, {
    method: post ? "POST" : "GET",
    headers,
    body: body == null ? undefined : JSON.stringify(body),
    cache: "no-store",
    credentials: "same-origin",
    mode: "same-origin",
    referrerPolicy: "same-origin",
    redirect: "error",
    signal: screen.signal,
  });
  if (response.status === 204) return;
  const data = await response.json().catch(() => null);
  if (!response.ok || !data) {
    const message = data?.error || "Hoot could not confirm the result. Reload the workspace and check its status.";
    throw Object.assign(new Error(message), { status: response.status });
  }
  return data;
}

// Block navigation during a write until we know whether the server committed it.
// Pausing stays available even if a provider is slow. Reads can always be abandoned.
async function run(node, waiting, controls, task, done, failed, writing = false) {
  const { signal } = screen;
  if (controls.some(c => c.disabled)) return;
  if (writing) {
    controls = [...new Set([...controls, ...root.querySelectorAll("button:enabled:not(.pause)")])];
  }
  controls.forEach(c => c.disabled = true);
  status(node, waiting);
  let result;
  try {
    result = await task();
  } catch (error) {
    if (signal.aborted) return;
    failed?.();
    showError(node, error);
    return;
  } finally {
    controls.forEach(c => c.disabled = false);
  }
  if (signal.aborted) return;
  status(node);
  done(result);
}

const write = (node, waiting, controls, task, done, failed) =>
  run(node, waiting, controls, task, done, failed, true);

function mount(...children) {
  screen.abort();
  screen = new AbortController();
  root.replaceChildren(...children);
  const heading = root.querySelector("h1");
  if (heading) {
    heading.tabIndex = -1;
    heading.focus({ preventScroll: true });
    document.title = heading.textContent + " · Hoot";
  }
  window.scrollTo(0, 0);
}

function person(user, caption) {
  const initials = (user.name || user.actor).trim().split(/\s+/).slice(0, 2).map(s => s[0]).join("");
  return div("row grow", el("span", "initials", initials),
    div("tight grow", strong(user.name || user.actor), small(caption || user.actor)));
}

function welcome(heading, ...children) {
  mount(el("main", "signin", div("portrait", brand()),
    div("auth", stack(el("h1", "", heading), children))));
}

async function start(message = "") {
  mount(div("loading", mark("owl", 60), p("Opening your workspace…")));
  const { signal } = screen;
  session = settings = undefined;
  try {
    const current = await request("session");
    if (signal.aborted) return;
    session = current;
    if (new URLSearchParams(location.search).get("auth") === "denied") {
      history.replaceState(null, "", "/");
      const note = notice();
      welcome("Slack sign-in failed",
        p("Use an active account in the installed Slack workspace. If the link expired, start sign-in again."),
        session.actor ? person(session, session.team + " · Previous session") : code(session.team_id),
        note, login("Sign in with Slack"), session.actor ? logout(note) : null);
    } else if (["admin", "owner"].includes(session.role)) {
      const data = await request("settings");
      if (!signal.aborted) {
        settings = data;
        home(message);
      }
    } else {
      signIn(message);
    }
  } catch (error) {
    if (signal.aborted) return;
    const note = notice();
    showError(note, error);
    welcome("Workspace unavailable", note, button("Try again", () => start()), login("Sign in with Slack"));
  }
}

function logout(node) {
  const b = button("Sign out", () => write(node, "Signing out…", [b],
    () => request("logout", null), () => start("You’ve signed out.")), "link");
  return b;
}

function signIn(message) {
  const note = notice();
  if (message) status(note, message);
  const account = session.actor ? person(session, session.team + " · " + session.slack_role) : null;
  if (session.role === "claim") {
    const claim = button("Claim ownership →", () => write(note, "Confirming ownership…", [claim],
      () => request("claim", null), () => start()), "button primary");
    welcome("Become Hoot owner", p("Slack verified your workspace role."), account,
      div("divider", detail("What you’ll manage", "Connect shared apps, choose the Slack channel and appoint Hoot admins. Only the owner can transfer ownership.")),
      note, claim, logout(note));
  } else if (session.role === "denied") {
    welcome("Dashboard access required", account,
      p("Ask your Hoot owner to add you as an admin. For initial setup, a Slack workspace owner or admin must claim Hoot first."),
      p("You can still ask @Hoot in the active channel."), note, login("Use another Slack account"), logout(note));
  } else {
    welcome("Welcome to Hoot", p("Sign in to manage your team’s apps, AI model and Slack channel."), note,
      div("row", mark("slack", 30), div("tight", strong("Slack workspace"), code(session.team_id))),
      login("Sign in with Slack"),
      div("divider", detail("First-time setup", "The first verified workspace owner or admin to confirm ownership becomes the Hoot owner.")),
      small("Your teammates can ask @Hoot in Slack without signing in here."));
  }
}

function pauseHoot() {
  // Replacing the screen cancels pending reads and ignores stale write responses.
  // The server also increments the scope revision if activation is still in flight.
  const note = notice();
  const retry = button("Retry pause", pauseHoot, "button primary");
  const refresh = button("Reload workspace", () => start());
  const controls = div("actions", retry, refresh);
  controls.hidden = true;
  mount(el("main", "loading", mark("owl", 60), note, controls));
  run(note, "Pausing replies…", [], () => request("settings/pause", {}), data => {
    settings = data;
    home("Hoot is paused. Pending replies have stopped.");
  }, () => controls.hidden = false);
}

function dashboard(tab, heading, subtitle, body, app, message) {
  const note = notice();
  if (message) status(note, message, "good");
  const pages = [[settings.active ? "Overview" : "Setup", home], ["Apps", apps], ["Activation", activation]];
  if (session.role === "owner") pages.push(["Admins", admins]);
  const nav = el("nav", { "aria-label": "Dashboard" }, pages.map(([name, view]) => {
    const b = button(name, () => view(), "");
    if (view === tab) b.setAttribute("aria-current", "page");
    return b;
  }));
  const pause = button("Pause Hoot", pauseHoot, "button pause");
  const who = person(session, session.team + " · Hoot " + session.role);
  const banner = div("banner",
    div("row", app ? mark(app, 42) : null, el("h1", "", heading)),
    p(subtitle), settings.active ? pause : null);
  mount(el("header", "", brand(), nav, div("row account", who, logout(note))),
    el("main", "", banner, div("content stack", note, body)));
}

function preview() {
  const sentry = settings.sentry;
  const trigger = "@Hoot sentry 30m";
  const question = sentry ? " in " + sentry.project + " · " + sentry.environment : "";
  return el("aside", "panel preview stack",
    div("row", mark("slack", 21), strong("Shared Slack thread"), badge("Example")),
    div("row divider", el("span", "initials", "A"), div("tight", strong("Alex"), p(trigger))),
    div("row", div("app", mark("owl", 28)), div("tight", strong("Hoot"),
      p("Sentry saw a timeout" + question + " at 10:24."), small("Sentry · Example issue"))),
    div("row", el("span", "initials", "S"), div("tight", strong("Sam"), p("Is that timeout resolved?"))),
    div("row", div("app", mark("owl", 28)), div("tight", strong("Hoot"),
      p("It’s still open. Sentry last saw it at 10:28."))),
    div("divider", small("Anyone in the channel can follow up in the thread for 30 minutes. Mention @Hoot again after that.")));
}

const sourceName = source => source.org + " / " + source.project + " · " + source.environment;

function home(message) {
  const { openrouter, sentry, active, channel } = settings;
  const steps = [
    ["slack", "Slack workspace", session.team + " · " + session.team_id, true, apps],
    ["openrouter", "OpenRouter", openrouter?.model || "Choose and test a chat model.", !!openrouter, () => connection("openrouter")],
    ["sentry", "Sentry", sentry ? sourceName(sentry) : "Connect a project and environment.", !!sentry, () => connection("sentry")],
    ["owl", active ? "Team replies" : "Review and activate", channel || "Choose an internal public channel.", active, activation],
  ];
  const step = steps.findIndex(s => !s[3]);
  const checklist = stack(
    div("between", title(active ? "Workspace settings" : "Setup checklist"), badge(active ? "Active" : "Paused", active)),
    div("progress", steps.map(s => el("span", s[3] ? "done" : ""))),
    div("steps", steps.map(([icon, name, description, done, action], i) => button([
      mark(icon), div("grow tight", strong(name), small(description)),
      i === step ? badge("Set up →", true) : el("span", "link", done ? "✓" : "→"),
    ], () => action(), "step"))));
  dashboard(home, active ? "Hoot is live" : "Welcome, " + session.name.split(" ")[0],
    active ? "Your team can ask @Hoot in Slack." : "Set up Hoot for " + session.team + ".",
    div("grid", checklist, preview()), null, message);
}

function apps(message) {
  const { openrouter, sentry } = settings;
  const cards = Object.keys(names).map(id => {
    const connected = id === "slack" || !!settings[id];
    const desc = {
      slack: session.team + " · " + session.team_id,
      openrouter: openrouter?.model || "Choose a model from your account catalog.",
      sentry: sentry ? sourceName(sentry) : "Connect one project and environment.",
    };
    return card(div("between", mark(id), badge(connected ? "Connected" : "Set up", connected)),
      title(names[id]), p(desc[id]), id === "slack" ? button("Choose channel", () => activation())
        : button(connected ? "Manage" : "Connect", () => connection(id)));
  });
  dashboard(apps, "Apps", session.team + " · Shared workspace connections",
    stack(div("cards", cards),
      div("between divider", p(settings.active ? "Hoot is active." : "Saving credentials leaves Hoot paused."),
        button("Review activation →", () => activation(), "button primary"))), null, message);
}

const mode = tools => tools ? "Tool calls" : "Text only";

// The catalog belongs to the current credential and is discarded on key edits.
function modelPicker(fields, keyPayload, saved) {
  let models = [], selected;
  const message = notice();
  const options = div("options");
  const count = el("small", { role: "status" });
  const search = input("Search by provider, model name or ID");
  search.setAttribute("aria-label", "Search models");
  search.required = false;
  search.type = "search";
  const picker = button("", () => toggle(menu.hidden), "button picker");
  const menu = div("menu", search, options, count);
  const refresh = button("Load models", load, "link");
  const context = div("tight");
  const node = stack(div("tight", div("between", strong("Model"), refresh), picker, menu), context, message);

  function toggle(open) {
    menu.hidden = !open;
    picker.setAttribute("aria-expanded", String(open));
    if (open) {
      search.value = "";
      filter();
      search.focus();
    }
  }

  function select(item) {
    selected = item;
    toggle(false);
    picker.replaceChildren(item
      ? div("tight", strong(item.name), code(item.id))
      : strong("Choose a chat model"), el("span", { "aria-hidden": "true" }, "⌄"));
    context.replaceChildren();
    if (item) {
      context.append(detail(mode(item.tools), item.tools
        ? "This model can request a Sentry lookup."
        : "Ask @Hoot sentry 30m for a fixed lookup. This model cannot initiate reads."));
    }
  }

  function filter() {
    const tokens = search.value.toLowerCase().trim().split(/\s+/);
    const matches = models.filter(item => {
      const text = (item.id + " " + item.name).toLowerCase();
      return tokens.every(t => text.includes(t));
    });
    const entries = matches.map(item => {
      const label = item.chat ? mode(item.tools) : "No text chat";
      const b = button([div("tight grow", strong(item.name), code(item.id),
        item.chat ? null : small("Requires text input and output.")), badge(label, item.chat && item.tools)],
      () => { select(item); picker.focus(); }, "option");
      b.disabled = !item.chat;
      b.setAttribute("aria-pressed", String(item.id === selected?.id));
      return b;
    });
    options.replaceChildren(...entries);
    if (!matches.length) options.append(p("No matches. Try a provider name or exact model ID."));
    count.textContent = matches.length + " of " + models.length + " account models";
    options.scrollTop = 0;
  }

  search.addEventListener("input", filter);
  menu.addEventListener("keydown", event => {
    if (event.key === "Escape") {
      toggle(false);
      picker.focus();
    } else if (event.key === "Enter" && event.target === search) {
      event.preventDefault();
      options.querySelector("button:enabled")?.click();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const items = [search, ...options.querySelectorAll("button:enabled")];
      items[items.indexOf(event.target) + (event.key === "ArrowDown" ? 1 : -1)]?.focus();
    }
  });

  function reset() {
    models = [];
    select(null);
    picker.disabled = true;
    options.replaceChildren();
    refresh.textContent = "Load models";
    status(message);
  }

  function load() {
    const key = keyPayload();
    if (key === null) return;
    const preferred = selected?.id || saved?.model;
    toggle(false);
    run(message, "Loading the account catalog…", [fields], () => request("models", key), data => {
      models = data.models;
      refresh.textContent = "Refresh";
      picker.disabled = !models.length;
      const choice = models.find(m => m.id === preferred && m.chat);
      select(choice);
      if (!models.length) {
        status(message, "No models available. Check account routes and privacy settings, then refresh.", "error");
      } else if (preferred && !choice) {
        status(message, preferred + " is unavailable for text chat. Check your route or test another model. Saved settings are unchanged.", "error");
      }
      if (models.length && !choice) toggle(true);
    }, () => { refresh.textContent = "Retry"; });
  }
  reset();
  return { node, load, reset, selected: () => selected, close: () => toggle(false) };
}

function connection(provider) {
  const ai = provider === "openrouter";
  const saved = settings[provider];
  const credential = ai ? "API key" : "Integration token";
  const placeholder = "Paste a dedicated " + (ai ? "OpenRouter key" : "Sentry token");
  const secret = input(placeholder);
  secret.type = "password";
  secret.maxLength = 8192;
  const keyField = field(credential, secret, "Encrypted in PostgreSQL. Saved values cannot be viewed.");
  const keyLabel = strong("Saved credential");
  const toggle = button("Replace", () => {
    changeKey(keyField.hidden);
    if (keyField.hidden) models?.load();
    else secret.focus();
  }, "link");
  const fields = el("fieldset", "stack");
  const keyPayload = () => {
    if (keyField.hidden) return {};
    if (!secret.reportValidity()) return null;
    return { key: secret.value };
  };
  const models = ai ? modelPicker(fields, keyPayload, saved) : null;
  const org = input("Organization slug", saved?.org);
  const project = input("Project slug", saved?.project);
  const environment = input("Environment name", saved?.environment);
  const scope = () => ({
    org: org.value.trim(), project: project.value.trim(), environment: environment.value.trim(),
  });
  const note = notice();
  const test = el("button", { class: "button primary" }, ai ? "Test model →" : "Test connection →");
  const save = button(ai ? "Save model" : "Save connection", commit, "button primary");
  const edit = button("Change", reset);
  const review = div("actions", edit, save);
  const heading = ai ? "OpenRouter" : "Sentry";
  const warning = ai
    ? "A model change applies to new questions. Replacing the API key pauses Hoot until you activate it again."
    : "Saving a token or source pauses Hoot until you review the channel and activate it again.";
  let testId, expiry;
  fields.append(...[
    saved ? div("between", keyLabel, toggle) : null,
    keyField,
    ai ? models.node : stack(field("Organization", org), field("Project", project), field("Environment", environment)),
  ].filter(Boolean));
  secret.pattern = "[!-~]+";
  secret.addEventListener("input", () => { models?.reset(); status(note); });
  secret.addEventListener("keydown", event => {
    if (ai && event.key === "Enter") {
      event.preventDefault();
      models.load();
    }
  });

  function changeKey(replace) {
    secret.value = "";
    secret.disabled = keyField.hidden = !replace;
    keyLabel.textContent = replace ? "Replacement credential" : "Using saved credential";
    toggle.textContent = replace ? "Use saved" : "Replace";
    models?.reset();
    status(note);
  }

  function reset() {
    clearTimeout(expiry);
    testId = undefined;
    fields.disabled = false;
    review.hidden = true;
    test.hidden = false;
    secret.placeholder = placeholder;
    if (!keyField.hidden) {
      secret.value = "";
      models?.reset();
    }
    status(note);
  }

  function verify() {
    const key = keyPayload();
    if (!key) return;
    if (ai && !models.selected()) {
      status(note, "Load the catalog and choose an available chat model before testing.", "error");
      return;
    }
    const selection = ai ? { model: models.selected().id } : scope();
    const payload = { revision: settings.revision, provider, ...key, ...selection };
    models?.close();
    run(note, "Checking " + heading + "…", [fields, test], () => request("settings/test", payload), result => {
      testId = result.test_id;
      secret.value = "";
      review.hidden = false;
      test.hidden = true;
      // The proof is single-use and names exactly this candidate. Editing starts over.
      fields.disabled = true;
      secret.placeholder = "Verified for this connection";
      const summary = ai ? selection.model + " · " + mode(result.tools) : sourceName(selection);
      const action = keyField.hidden ? "Saved credential verified" : "New credential verified";
      status(note, action + " for " + summary + ". Save within " + Math.ceil(result.expires_in / 60) + " minutes.", "good");
      expiry = setTimeout(() => {
        reset();
        status(note, "This test expired. Test again before saving.", "error");
      }, result.expires_in * 1000);
    });
  }

  function commit() {
    if (!testId) return;
    clearTimeout(expiry);
    write(note, "Retesting and saving…", [save, edit], () => request("settings/save", { test_id: testId }), data => {
      const paused = settings.active && !data.active;
      settings = data;
      apps(heading + " saved." + (paused ? " Hoot paused. Review activation to resume." : ""));
    }, reset);
  }

  const details = ai ? [
    detail("Tool calls", "Hoot can ask Sentry for a summary when the model requests it."),
    detail("Text only", "Use @Hoot sentry 30m to ask Hoot for an explicit lookup. The model only sees the approved fields."),
    detail("One saved model", "Hoot does not switch models automatically. Refresh the catalog and test a new choice if the route is unavailable."),
    small("Testing uses synthetic prompts. OpenRouter may charge for test calls."),
  ] : [
    detail("Read only", "Use a dedicated internal integration with read access to the project and its issues."),
    detail("Shared answers", "Choose a project and environment that everyone in the channel can see."),
    detail("Issue summaries", "Hoot reads issue IDs, approved titles, counts and times. Raw events and stack traces stay in Sentry."),
  ];
  const current = saved ? div("selection tight", strong("Currently saved"),
    code(ai ? saved.model : sourceName(saved)), ai ? small(mode(saved.tools)) : null) : null;
  const body = div("grid wide",
    card(div("between", title("Connection"), button("Back to apps", () => apps(), "link")),
      form(fields, test, verify, settings.active ? small(warning) : null, note, review)),
    card(title(ai ? "Model behavior" : "Connection details"), current, details,
      small("A failed test leaves the saved connection unchanged.")));
  dashboard(apps, heading, session.team + " · " + (ai ? "Chat model" : "Issue summaries"), body, provider);
  changeKey(!saved);
  reset();
  screen.signal.addEventListener("abort", () => { clearTimeout(expiry); secret.value = ""; }, { once: true });
  if (ai && saved) models.load();
}

function activation() {
  const { channel, active, openrouter, sentry, revision } = settings;
  const summary = (id, text) => div("row selection", mark(id),
    div("tight grow", strong(names[id]), small(text || "Setup required")),
    button(text ? "Edit" : "Set up", () => connection(id), "link"));
  const channelId = input("Slack channel ID", channel || "");
  channelId.pattern = "C[A-Z0-9]+";
  channelId.maxLength = 64;
  channelId.title = "Use the channel ID from Slack, beginning with C.";
  const picker = el("select", { "aria-label": "Internal public channel" });
  const manual = field("Slack channel ID", channelId, "In Slack, open the channel details and copy its ID.");
  const pickerLabel = field("Internal public channel", picker);
  pickerLabel.hidden = true;
  const audience = div("tight");
  const note = notice();
  const lookup = el("button", { class: "button", type: "submit" }, "Verify channel");
  const cancel = button("Cancel activation and pause Hoot", pauseHoot, "button pause");
  cancel.hidden = true;
  const activate = button("Activate Hoot →", () => {
    cancel.hidden = false;
    write(note, "Checking Slack, OpenRouter and Sentry…", [fields, activate],
      () => request("settings/activate", { revision, channel: verified }), data => {
        settings = data;
        home("Hoot is active. Mention @Hoot in the selected Slack channel.");
      }, () => cancel.hidden = true);
  }, "button primary");
  const fields = el("fieldset", "stack", pickerLabel, manual);
  const listNote = notice();
  const activeChannel = div("tight", strong("Internal public channel"), code(channel || ""));
  let verified;

  function review(item) {
    verified = item?.id;
    activate.hidden = !verified || active;
    activate.disabled = !openrouter || !sentry;
    lookup.hidden = !!verified || active;
    const label = item ? "#" + item.name : "the selected channel";
    audience.replaceChildren(
      ...(item ? [code("#" + item.name + " · " + item.id)] : []),
      strong("Everyone in " + label + " can ask @Hoot"),
      p("Answers stay in the shared Slack thread. Everyone who can read the channel history, including future members, can see the same Sentry details."));
  }

  function verify() {
    const selected = channelId.value.trim();
    run(note, "Verifying channel membership…", [fields, lookup],
      () => request("channel", { channel: selected }), item => review(item));
  }

  function change() {
    review();
    status(note);
  }
  channelId.addEventListener("input", change);
  picker.addEventListener("change", () => {
    channelId.value = picker.value;
    manual.hidden = !!picker.value;
    change();
    if (manual.hidden) verify();
    else channelId.focus();
  });
  const config = form(fields, lookup, verify);
  review();
  const body = card(div("between", title("Team replies"), badge(active ? "Active" : "Paused", active)),
    active ? activeChannel : stack(
      small("Invite @Hoot to an internal public Slack channel first."), listNote, config),
    audience,
    summary("sentry", sentry ? sourceName(sentry) : null),
    summary("openrouter", openrouter?.model),
    active ? small("Pause Hoot before changing the channel. Pausing also stops queued replies.")
      : !sentry || !openrouter ? small("Connect both apps before activating.") : null,
    note, activate, cancel);
  dashboard(activation, active ? "Team replies" : "Activate Hoot", session.team + " · One shared Slack channel",
    div("grid", body, preview()));
  if (active) {
    run(note, "Checking the current channel…", [], () => request("channel", { channel }), item => {
      activeChannel.replaceChildren(strong("#" + item.name), code(item.id));
      review(item);
    });
  } else {
    run(listNote, "Loading internal channels…", [fields, lookup], () => request("channels"), data => {
      if (!data.channels.length) {
        status(listNote, "No channels found. Invite @Hoot in Slack and enter the channel ID.");
        return;
      }
      picker.append(...data.channels.map(c => new Option("#" + c.name + " · " + c.id, c.id)),
        new Option("Enter a channel ID…", ""));
      pickerLabel.hidden = false;
      picker.value = data.channels.some(c => c.id === channel) ? channel : "";
      if (!channel) {
        const prompt = new Option("Choose a channel…", "choose", true, true);
        prompt.disabled = true;
        picker.prepend(prompt);
        picker.value = "choose";
        manual.hidden = true;
        lookup.hidden = true;
      } else if (picker.value) {
        manual.hidden = true;
      }
    });
  }
}

function admins(message) {
  const note = notice();
  const people = div("stack");
  const actions = div("stack");
  const id = input("Slack member ID");
  id.pattern = "[UW][A-Z0-9]+";
  id.maxLength = 64;
  const check = el("button", { class: "button" }, "Look up member");
  const fields = el("fieldset", "stack", field("Slack member ID", id, "Copy the member ID from the person’s Slack profile."));
  const add = form(fields, check, () => {
    actions.replaceChildren();
    run(note, "Verifying workspace membership…", [check, fields],
      () => request("member/" + encodeURIComponent(id.value.trim())), target => confirmRole("add", target));
  });
  function confirmRole(action, target) {
    const [label, explanation] = {
      add: ["Add admin", "This member can manage credentials, choose a model and activate or pause Hoot."],
      remove: ["Remove admin", "This ends their dashboard sessions immediately. Their Slack participation is unchanged."],
      transfer: ["Transfer ownership", "You’ll become an admin. Only the new owner can manage admins. You’ll both need to sign in again."],
    }[action];
    const cancel = button("Cancel", () => admins());
    const confirm = button(label, () => write(note, "Updating dashboard roles…", [confirm, cancel],
      async () => {
        await request("admins", { action, actor: target.actor });
        return request("session");
      }, current => {
        session = current;
        if (action === "transfer") signIn("Ownership transferred. Sign in again to continue.");
        else if (current.role === "owner") admins("Dashboard roles updated.");
        else start();
      }), action === "add" ? "button primary" : "button danger");
    people.hidden = add.hidden = true;
    status(note);
    actions.replaceChildren(person(target), detail(label + "?", explanation),
      ...(action === "transfer" ? [p("Transfer requires a Slack sign-in within five minutes."),
        login("Sign in again")] : []),
      div("actions", cancel, confirm));
    cancel.focus();
  }
  for (const member of session.admins) {
    const owner = member.role === "owner";
    people.append(stack(div("between", person(member), badge(owner ? "Owner" : "Admin", owner)),
      owner ? null : div("actions",
        button("Transfer ownership", () => confirmRole("transfer", member)),
        button("Remove admin", () => confirmRole("remove", member)))));
  }
  dashboard(admins, "Hoot admins", session.team + " · Dashboard roles",
    div("grid", card(people, actions, note, add),
      card(title("Who manages Hoot?"),
        detail("Owner", "Manage apps and replies, appoint admins and transfer ownership."),
        detail("Admin", "Manage credentials, model selection and activation."),
        detail("Team member", "Ask @Hoot questions in Slack without a dashboard login."))), null, message);
}

// A restored tab must check membership again before showing dashboard data.
window.addEventListener("pagehide", () => {
  screen.abort();
  session = settings = undefined;
  root.replaceChildren();
});
window.addEventListener("pageshow", event => { if (event.persisted) start(); });
start();
