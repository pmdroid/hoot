import { definePlugin, mcp } from "../../packages/sdk/index";

// Host owns credentials, HTTP, retries, and authorizing each operation.
// Replaying results makes each step deterministic, including scoped searches.
import type { documents } from "./documents";

/**
 * @param {unknown} ok
 */
function check(ok) {
  if (!ok) throw new Error("Invalid Linear response or destination");
}

/**
 * @param {unknown} value
 */
function label(value) {
  // oxlint-disable-next-line no-control-regex -- Rejects control characters in labels.
  check(typeof value === "string" && value.trim() && !/[\x00-\x1f\x7f-\x9f]/.test(value));
  let bytes = 0;
  for (const ch of value) {
    const n = ch.codePointAt(0);
    bytes += n < 128 ? 1 : n < 2048 ? 2 : n < 65536 ? 3 : 4;
  }
  check(bytes <= 512);
  return value;
}

/**
 * @param {string} id
 */
function valid(id) {
  return (
    /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/.test(id) &&
    id !== "00000000-0000-0000-0000-000000000000"
  );
}

/**
 * @param {unknown} id
 */
function uuid(id) {
  check(valid(label(id)));
  return id;
}

/**
 * @param {Record<string, any>} conn
 */
function rows(conn) {
  check(Array.isArray(conn.nodes));
  return conn.nodes;
}

/**
 * @param {Record<string, any>} conn
 */
function more(conn) {
  check(typeof conn.pageInfo.hasNextPage === "boolean");
  return conn.pageInfo.hasNextPage;
}

/**
 * @param {Record<string, any>} conn
 */
function cursor(conn) {
  return more(conn) ? label(conn.pageInfo.endCursor) : null;
}

/**
 * @param {Record<string, any>} conn
 * @param {string} field
 * @param {string} value
 */
function matchingId(conn, field, value) {
  const matches = (Array.isArray(conn) ? conn : rows(conn)).filter(
    (row) => label(row[field]).toLowerCase() === value.toLowerCase(),
  );
  check(matches.length === 1);
  return uuid(matches[0].id);
}

/**
 * @param {Record<string, any>} p
 */
function project(p) {
  const teamRows = Array.isArray(p.teams) ? p.teams : rows(p.teams);
  return {
    id: uuid(p.uuid ?? p.id),
    name: label(p.name),
    status: label(p.status.name),
    teams: teamRows.map((t) => label(t.key)),
    more_teams: Array.isArray(p.teams) ? false : more(p.teams),
  };
}

/**
 * @param {unknown} value
 */
function issueKey(value) {
  const id = label(value);
  const match = /^([A-Z0-9]{1,32})-([1-9][0-9]{0,9})$/.exec(id);
  check(match && Number(match[2]) <= 2147483647);
  return id;
}

/**
 * @param {Record<string, any>} i
 * @param {string} id
 */
function issue(i, id) {
  check(i.identifier === issueKey(id) && i.team.key === id.split("-")[0]);
  uuid(i.id);
  check(Object.prototype.hasOwnProperty.call(i, "project"));
  if (i.project !== null) uuid(i.project.id);
  const url = /^https:\/\/linear\.app\/([A-Za-z0-9-]+)\/issue\/([^/?#]+)(?:[/?#]|$)/.exec(
    label(i.url),
  );
  check(url && url[2] === id);
  return {
    data: {
      source: "linear",
      project: i.project == null ? null : label(i.project.name),
      identifier: id,
      title: label(i.title),
      state: label(i.state.name),
    },
    link: "https://linear.app/" + url[1] + "/issue/" + id,
  };
}

/**
 * @param {unknown} url
 */
function pull(url) {
  if (typeof url !== "string") return false;
  const match =
    /^https:\/\/github\.com\/[a-zA-Z0-9_-][a-zA-Z0-9._-]*\/[a-zA-Z0-9_-][a-zA-Z0-9._-]*\/pull\/([1-9][0-9]{0,19})$/.exec(
      url,
    );
  return !!match && (match[1].length < 20 || match[1] <= "18446744073709551615");
}

/**
 * @param {keyof typeof documents} operation
 * @param {Record<string, any>} [variables]
 */
function request(operation: keyof typeof documents, variables?: Record<string, unknown>) {
  return { call: { operation, params: {}, query: {}, body: variables ?? {} } };
}

/**
 * @param {string} operation
 * @param {string} tool
 * @param {Record<string, unknown>} variables
 */
function mcpRequest(operation, tool, variables) {
  return { call: { operation, params: {}, query: {}, body: mcp.callTool(tool, variables).body } };
}

/**
 * @param {unknown} reply
 */
function mcpData(reply) {
  const result = mcp.result(reply);
  const content = Array.isArray(result.content) ? result.content : [];
  const block = content.find((item) => item?.type === "text");
  check(typeof block?.text === "string");
  try {
    return JSON.parse(block.text);
  } catch {
    throw new Error("Invalid Linear MCP response");
  }
}

/**
 * @param {Record<string, any>} row
 * @param {string} id
 */
function mcpIssue(row, id) {
  check(row && typeof row === "object" && !Array.isArray(row));
  check(row.id === id);
  check(Object.prototype.hasOwnProperty.call(row, "project"));
  check(row.project == null || typeof row.project === "string");
  const project =
    row.project == null ? null : { id: uuid(row.projectId), name: label(row.project) };
  const attachments = Array.isArray(row.attachments) ? row.attachments : [];
  return {
    id: uuid(row.uuid),
    identifier: label(row.id),
    title: label(row.title),
    url: label(row.url),
    state: { name: label(row.status), type: label(row.statusType) },
    team: { id: uuid(row.teamId), key: id.split("-")[0] },
    project,
    attachments,
  };
}

/**
 * @param {any} data
 * @param {string} [link]
 */
function done(data, link = "") {
  return { done: { data, link } };
}

/**
 * @param {string} clarification
 */
function clarify(clarification) {
  return done({ clarification });
}

/** Display-only text for a choice. The value remains the exact key or ID. */
function choiceName(value) {
  return Array.from(
    label(value)
      .replace(/\p{Cf}/gu, "")
      .replaceAll("<", "‹")
      .replaceAll(">", "›")
      .trim(),
  )
    .slice(0, 30)
    .join("");
}

function teamChoice(row) {
  const value = label(row.key);
  check(/^[A-Z0-9]{1,32}$/.test(value));
  const name = row.name == null ? "" : choiceName(row.name);
  return { label: name ? name + " (" + value + ")" : value, value };
}

function projectChoice(row) {
  const value = uuid(row.id);
  const name = choiceName(row.name);
  return { label: name ? name + " (" + value + ")" : value, value };
}

function clarifyChoices(question, choices, partial, narrow) {
  if (!choices.length) return clarify(question);
  const unique = [...new Map(choices.map((choice) => [choice.value, choice])).values()];
  if (!partial && unique.length <= 25) return done({ clarification: question, choices: unique });
  return clarify(
    question +
      " Visible matches: " +
      unique.map((choice) => choice.label).join(", ") +
      ". " +
      narrow,
  );
}

/**
 * @param {string} operation
 * @param {Record<string, any>} input
 * @param {Record<string, any>} target
 * @param {Record<string, any>} [response]
 */
function mutate(operation, input, target, response) {
  check(Object.prototype.hasOwnProperty.call(target, "project"));
  let step;
  if (operation === "Create") {
    // The reviewed host route is the only recipient of this intent. A shared
    // workflow must never silently turn it into an ordinary app-actor issue.
    check(input.delegate_to_paws !== true);
    check(input.team == null || input.team === target.team);
    const fields = {
      teamId: uuid(target.team_id),
      title: input.title,
      ...(input.description != null ? { description: input.description } : {}),
      ...(input.project != null ? { projectId: uuid(target.project) } : {}),
    };
    if (input.project == null) check(target.project == null);
    step = request("issueCreate", { input: fields });
  } else {
    check(input.identifier === target.identifier);
    const id = uuid(target.issue_id);
    if (operation === "Comment") {
      step = request("commentCreate", { input: { issueId: id, body: input.body } });
    } else {
      check(operation === "Status");
      step = request("issueUpdate", { id, input: { stateId: uuid(target.state_id) } });
    }
  }
  if (!response) return step;
  const result = response[step.call.operation];
  check(result.success === true);
  const i = operation === "Comment" ? result.comment.issue : result.issue;
  check((i.project?.id ?? null) === target.project);
  if (operation === "Create") {
    check(i.team.id === target.team_id && i.team.key === target.team);
  } else {
    check(i.id === target.issue_id && i.identifier === target.identifier);
  }
  return { done: issue(i, i.identifier) };
}

function presentation({ action, current, previous }) {
  if (action.Teams || action.Projects) {
    const field = action.Teams ? "teams" : "projects";
    const lines = current[field].map(
      (row) => "• " + row.name.slice(0, 220) + " · " + (row.key ?? row.status).slice(0, 80),
    );
    const title = `Linear ${field} visible to Hoot`;
    const more = current.next_cursor
      ? `\nShowing the first ${lines.length} matches. Narrow the list with linear ${field} <name>.`
      : "";
    return done({
      text: lines.length ? [title, ...lines].join("\n") + more : `No matching ${title}.`,
    });
  }
  if (action.Create) {
    const { title, description, project } = action.Create;
    const destination =
      project == null
        ? "for team " + label(current.team) + " without a project"
        : "in " +
          label(current.project_name) +
          " (" +
          label(current.project) +
          ") for team " +
          label(current.team);
    return done({
      receipt:
        action.Create.delegate_to_paws === true
          ? "Delegated to Paws (runner not confirmed)"
          : "Created Linear issue",
      text:
        "Create a Linear issue " +
        destination +
        (action.Create.delegate_to_paws === true
          ? " using your Linear account and delegate it to Paws"
          : "") +
        "\n" +
        title +
        "\n" +
        (description ?? ""),
    });
  }
  if (action.Comment || action.Status)
    return done({ text: "Linear\n" + JSON.stringify(action, null, 2) });
  const id = issueKey(action.Follow.identifier);
  if (!previous)
    return done({
      text:
        "Follow " +
        id +
        " in this thread for up to 24 hours, checking state and linked pull requests every five minutes. Use unfollow " +
        id +
        " to stop.",
    });
  check(
    current.identifier === id &&
      previous.identifier === id &&
      uuid(current.issue_id) === previous.issue_id,
  );
  check(
    Object.prototype.hasOwnProperty.call(current, "project") &&
      current.project === previous.project,
  );
  check(Array.isArray(current.prs) && current.prs.every(pull));
  const stop = ["completed", "canceled"].includes(label(current.type));
  const next = stop ? "Follow-up complete." : "Check review and merge status on GitHub.";
  return done({
    stop,
    text:
      id +
      " changed to " +
      label(current.state) +
      ". Linked pull requests " +
      JSON.stringify(current.prs) +
      ". " +
      next,
  });
}

export default definePlugin({
  id: "linear",
  workflow: {
    command(text, mode) {
      const [cmd, arg, ...rest] = text.trim().split(/\s+/);
      if (mode === "stop")
        return cmd === "unfollow" && arg && !rest.length
          ? { operation: "Follow", input: { identifier: issueKey(arg) } }
          : null;
      if (cmd.toLowerCase() !== "linear" || !arg) return null;
      if (mode === "lookup" && !rest.length && arg.includes("-"))
        return { operation: "issue", input: { identifier: issueKey(arg.toUpperCase()) } };
      if (mode !== "directory" || !/^(teams|projects)$/i.test(arg)) return null;
      return {
        operation: arg.toLowerCase() === "teams" ? "Teams" : "Projects",
        input: rest.length ? { query: rest.join(" ") } : {},
      };
    },
    replay(action) {
      const [operation, ...extra] = Object.keys(action);
      if (extra.length || !["Follow", "Comment", "Status", "Create"].includes(operation))
        return null;
      const input = action[operation] as Record<string, unknown>;
      if (!input || typeof input !== "object" || Array.isArray(input)) return null;
      if (operation === "Create")
        for (const key of ["project", "team", "description"])
          if (input[key] === null) delete input[key];
      return { operation, input };
    },
  },
  // Operations tools.ts may bind. The run() below also handles the `access`
  // connection probe, which the host calls directly and no tool may bind.
  operations: [
    "issue",
    "Projects",
    "Teams",
    "GetProject",
    "OpenIssues",
    "Search",
    "Create",
    "Comment",
    "Status",
    "Follow",
    "setup_teams",
  ],
  run({ operation, args, results }) {
    if (operation === "presentation") return presentation(args);
    const first = results[0];
    const q = args.input;
    if (args.target != null) return mutate(operation, q, args.target, first);

    switch (operation) {
      // Apps connection test (plugins/linear/setup.ts): one host read of the
      // teams the saved grant or key can see, as `{ items, cursor? }`.
      case "setup_teams": {
        const limit = Number.isSafeInteger(args.limit) ? Math.min(args.limit, 100) : 50;
        if (!first) {
          const options = /** @type {Record<string, string | number>} */ ({ limit });
          if (typeof args.cursor === "string") options.after = label(args.cursor);
          return { read: { operation, options } };
        }
        const items = rows(first.teams)
          .slice(0, limit)
          .map((row) => ({ id: uuid(row.id), name: label(row.name), key: label(row.key) }));
        const next = cursor(first.teams);
        return done(next === null ? { items } : { items, cursor: next });
      }
      case "access": {
        if (!first) return request("access");
        rows(first.projects);
        rows(first.teams);
        return done(uuid(first.organization.id));
      }
      case "issue": {
        const id = issueKey(q ? q.identifier : args.identifier);
        if (!first)
          return mcpRequest("issue", "get_issue", {
            id,
            fields: [
              "id",
              "uuid",
              "title",
              "status",
              "statusType",
              "team",
              "teamId",
              "project",
              "projectId",
              "url",
              "attachments",
            ],
          });
        return { done: issue(mcpIssue(mcpData(first), id), id) };
      }
      case "Projects":
      case "Teams": {
        const teams = operation === "Teams";
        const field = teams ? "teams" : "projects";
        const limit = teams ? 30 : 20;
        if (!first) {
          const input = /** @type {Record<string, unknown>} */ ({ limit });
          if (q.query != null) input.query = label(q.query);
          if (q.after != null) input.cursor = label(q.after);
          return mcpRequest(field, teams ? "list_teams" : "list_projects", input);
        }
        const data = mcpData(first);
        check(data && typeof data === "object" && Array.isArray(data[field]));
        check(typeof data.hasNextPage === "boolean");
        const next = data.hasNextPage ? label(data.cursor) : null;
        const records = data[field]
          .slice(0, limit)
          .map((row) =>
            teams ? { id: uuid(row.id), name: label(row.name), key: label(row.key) } : project(row),
          );
        return done({ [field]: records, next_cursor: next });
      }
      case "OpenIssues": {
        const open = ["triage", "backlog", "unstarted", "started"];
        const filter = {
          state: { type: { in: open } },
          ...(q.team != null ? { team: { key: { eq: q.team } } } : {}),
        };
        if (!first) return request("open_issues", { filter, after: q.after ?? null });
        const issues = rows(first.issues).map((i) => {
          check(open.includes(i.state.type) && (q.team == null || q.team === i.team.key));
          return issue(i, i.identifier).data;
        });
        return done({ issues, next_cursor: cursor(first.issues) });
      }
      case "Create":
      case "GetProject":
      case "Search": {
        if (operation === "GetProject") {
          const selector = label(q.project);
          if (!first) return mcpRequest("project_detail", "get_project", { query: selector });
          const row = mcpData(first);
          const details = project(row);
          check(
            valid(selector)
              ? details.id === selector || row.uuid === selector || row.id === selector
              : details.name.toLowerCase() === selector.toLowerCase(),
          );
          return done({
            ...details,
            start_date: typeof row.startDate === "string" ? row.startDate : null,
            target_date: typeof row.targetDate === "string" ? row.targetDate : null,
          });
        }
        if (operation === "Create" && q.project == null) {
          if (!first)
            return q.team == null
              ? request("setup_teams", { limit: 26, after: null })
              : request("team", { key: q.team });
          const visible = rows(first.teams);
          if (!visible.length)
            return clarify("I couldn't find a visible Linear team. Which team key should I use?");
          if (q.team == null && (visible.length !== 1 || more(first.teams)))
            return clarifyChoices(
              "Which team should own the issue? A project is optional.",
              visible.map(teamChoice),
              more(first.teams),
              "There may be more teams. List teams or give an exact team key.",
            );
          const team = q.team ?? teamChoice(visible[0]).value;
          return done({
            team,
            team_id: matchingId(visible, "key", team),
            project: null,
          });
        }

        let selected = "";
        if (q.project != null) {
          const selector = label(q.project);
          const exact = valid(selector)
            ? { id: { eq: selector } }
            : { name: { eqIgnoreCase: selector } };
          const team = operation === "Create" ? q.team : null;
          const filter = {
            ...exact,
            ...(team != null ? { accessibleTeams: { some: { key: { eq: team } } } } : {}),
          };
          if (!first) return request("project", { filter });
          const choices = rows(first.projects);
          for (const choice of choices) {
            check(
              valid(selector)
                ? uuid(choice.id) === selector
                : label(choice.name).toLowerCase() === selector.toLowerCase(),
            );
            if (team != null) {
              const teams = Array.isArray(choice.teams) ? choice.teams : rows(choice.teams);
              check(teams.some((t) => t.key === team));
            }
          }
          if (choices.length !== 1 || more(first.projects)) {
            if (!choices.length)
              return clarify(
                "I couldn't find a matching Linear project. Which accessible project should I use?",
              );
            return clarifyChoices(
              "Which Linear project should I use? Please specify a name or ID.",
              choices.map(projectChoice),
              more(first.projects),
              "There may be more projects. List projects or give an exact project ID.",
            );
          }
          const p = choices[0];
          const details = project(p);
          check(
            valid(selector)
              ? details.id === selector
              : details.name.toLowerCase() === selector.toLowerCase(),
          );
          selected = details.id;
          if (operation === "Create") {
            const onlyTeam = details.teams.length === 1 && !details.more_teams;
            const team = q.team ?? (onlyTeam ? details.teams[0] : null);
            if (!details.teams.includes(team)) {
              const teams = Array.isArray(p.teams) ? p.teams : rows(p.teams);
              return clarifyChoices(
                "Which team should own the issue in " + choiceName(details.name) + "?",
                teams.map(teamChoice),
                details.more_teams,
                "There may be more teams. List teams or give an exact team key.",
              );
            }
            return done({
              project: selected,
              project_name: details.name,
              team,
              team_id: matchingId(p.teams, "key", team),
            });
          }
        }
        check(operation === "Search");
        const filter = {
          title: { containsIgnoreCase: q.query },
          ...(selected ? { project: { id: { eq: selected } } } : {}),
        };
        const search = selected ? results[1] : first;
        if (!search) return request("search", { filter });
        const issues = rows(search.issues)
          .slice(0, 10)
          .map((i) => {
            check(!selected || i.project?.id === selected);
            return issue(i, i.identifier).data;
          });
        return done({ issues, more: more(search.issues) });
      }
      case "Comment":
      case "Status":
      case "Follow": {
        const id = issueKey(q.identifier);
        if (!first) return request("target", { id });
        const i = first.issue;
        const row = issue(i, id);
        const target = { project: i.project?.id ?? null, issue_id: i.id, identifier: id };
        if (operation === "Status") {
          return done(
            { ...target, state_id: matchingId(i.team.states, "name", q.status) },
            row.link,
          );
        }
        if (operation === "Follow") {
          const links = rows(i.attachments)
            .map((a) => a.url)
            .filter(pull);
          return done(
            {
              ...target,
              prs: [...new Set(links)].sort(),
              state: row.data.state,
              type: label(i.state.type),
            },
            row.link,
          );
        }
        return done(target, row.link);
      }
      default:
        throw new Error("Unsupported Linear operation");
    }
  },
});
