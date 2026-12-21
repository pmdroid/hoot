// Reviewed form presets, not installed integrations or network authority.
// Endpoint, credentials, tool approval and channel grants are checked by the host.
export type McpHeaderField = Readonly<{
  label: string;
  name: string;
  prefix?: "Bearer " | "Sentry-Bearer ";
}>;

export type McpAuthPreset =
  | Readonly<{
      id: string;
      kind: "headers";
      label: string;
      fields: readonly McpHeaderField[];
      help?: string;
    }>
  | Readonly<{
      id: string;
      kind: "oauth" | "none";
      label: string;
      help?: string;
    }>;

export type McpStarter = Readonly<{
  id: string;
  name: string;
  summary: string;
  category?: string;
  docsUrl: string;
  icon?: Readonly<{ path: string; color: string }>;
  endpoints: readonly Readonly<{ label: string; url: string }>[];
  auth: readonly McpAuthPreset[];
}>;

const oauth = (help: string): McpAuthPreset => ({
  id: "oauth",
  kind: "oauth",
  label: "OAuth",
  help,
});

const bearer = (label: string, help?: string): McpAuthPreset => ({
  id: "token",
  kind: "headers",
  label,
  fields: [{ label, name: "Authorization", prefix: "Bearer " }],
  help,
});

const starters = [
  {
    id: "linear",
    name: "Linear",
    category: "Issue tracking",
    summary: "Work with issues, projects, and teams.",
    docsUrl: "https://linear.app/docs/mcp",
    icon: {
      path: "M2.886 4.18A11.982 11.982 0 0 1 11.99 0C18.624 0 24 5.376 24 12.009c0 3.64-1.62 6.903-4.18 9.105L2.887 4.18ZM1.817 5.626l16.556 16.556c-.524.33-1.075.62-1.65.866L.951 7.277c.247-.575.537-1.126.866-1.65ZM.322 9.163l14.515 14.515c-.71.172-1.443.282-2.195.322L0 11.358a12 12 0 0 1 .322-2.195Zm-.17 4.862 9.823 9.824a12.02 12.02 0 0 1-9.824-9.824Z",
      color: "#5E6AD2",
    },
    endpoints: [{ label: "Linear", url: "https://mcp.linear.app/mcp" }],
    auth: [
      bearer("Linear API key", "Use a key limited to the teams and actions you need."),
      oauth("Sign in to the intended Linear workspace when prompted."),
    ],
  },
  {
    id: "datadog",
    name: "Datadog",
    category: "Observability",
    summary: "Find monitors, metrics, traces, and logs.",
    docsUrl: "https://docs.datadoghq.com/mcp_server/setup/",
    icon: {
      path: "M19.57 17.04l-1.997-1.316-1.665 2.782-1.937-.567-1.706 2.604.087.82 9.274-1.71-.538-5.794zm-8.649-2.498l1.488-.204c.241.108.409.15.697.223.45.117.97.23 1.741-.16.18-.088.553-.43.704-.625l6.096-1.106.622 7.527-10.444 1.882zm11.325-2.712l-.602.115L20.488 0 .789 2.285l2.427 19.693 2.306-.334c-.184-.263-.471-.581-.96-.989-.68-.564-.44-1.522-.039-2.127.53-1.022 3.26-2.322 3.106-3.956-.056-.594-.15-1.368-.702-1.898-.02.22.017.432.017.432s-.227-.289-.34-.683c-.112-.15-.2-.199-.319-.4-.085.233-.073.503-.073.503s-.186-.437-.216-.807c-.11.166-.137.48-.137.48s-.241-.69-.186-1.062c-.11-.323-.436-.965-.343-2.424.6.421 1.924.321 2.44-.439.171-.251.288-.939-.086-2.293-.24-.868-.835-2.16-1.066-2.651l-.028.02c.122.395.374 1.223.47 1.625.293 1.218.372 1.642.234 2.204-.116.488-.397.808-1.107 1.165-.71.358-1.653-.514-1.713-.562-.69-.55-1.224-1.447-1.284-1.883-.062-.477.275-.763.445-1.153-.243.07-.514.192-.514.192s.323-.334.722-.624c.165-.109.262-.178.436-.323a9.762 9.762 0 0 0-.456.003s.42-.227.855-.392c-.318-.014-.623-.003-.623-.003s.937-.419 1.678-.727c.509-.208 1.006-.147 1.286.257.367.53.752.817 1.569.996.501-.223.653-.337 1.284-.509.554-.61.99-.688.99-.688s-.216.198-.274.51c.314-.249.66-.455.66-.455s-.134.164-.259.426l.03.043c.366-.22.797-.394.797-.394s-.123.156-.268.358c.277-.002.838.012 1.056.037 1.285.028 1.552-1.374 2.045-1.55.618-.22.894-.353 1.947.68.903.888 1.609 2.477 1.259 2.833-.294.295-.874-.115-1.516-.916a3.466 3.466 0 0 1-.716-1.562 1.533 1.533 0 0 0-.497-.85s.23.51.23.96c0 .246.03 1.165.424 1.68-.039.076-.057.374-.1.43-.458-.554-1.443-.95-1.604-1.067.544.445 1.793 1.468 2.273 2.449.453.927.186 1.777.416 1.997.065.063.976 1.197 1.15 1.767.306.994.019 2.038-.381 2.685l-1.117.174c-.163-.045-.273-.068-.42-.153.08-.143.241-.5.243-.572l-.063-.111c-.348.492-.93.97-1.414 1.245-.633.359-1.363.304-1.838.156-1.348-.415-2.623-1.327-2.93-1.566 0 0-.01.191.048.234.34.383 1.119 1.077 1.872 1.56l-1.605.177.759 5.908c-.337.048-.39.071-.757.124-.325-1.147-.946-1.895-1.624-2.332-.599-.384-1.424-.47-2.214-.314l-.05.059a2.851 2.851 0 0 1 1.863.444c.654.413 1.181 1.481 1.375 2.124.248.822.42 1.7-.248 2.632-.476.662-1.864 1.028-2.986.237.3.481.705.876 1.25.95.809.11 1.577-.03 2.106-.574.452-.464.69-1.434.628-2.456l.714-.104.258 1.834 11.827-1.424zM15.05 6.848c-.034.075-.085.125-.007.37l.004.014.013.032.032.073c.14.287.295.558.552.696.067-.011.136-.019.207-.023.242-.01.395.028.492.08.009-.048.01-.119.005-.222-.018-.364.072-.982-.626-1.308-.264-.122-.634-.084-.757.068a.302.302 0 0 1 .058.013c.186.066.06.13.027.207m1.958 3.392c-.092-.05-.52-.03-.821.005-.574.068-1.193.267-1.328.372-.247.191-.135.523.047.66.511.382.96.638 1.432.575.29-.038.546-.497.728-.914.124-.288.124-.598-.058-.698m-5.077-2.942c.162-.154-.805-.355-1.556.156-.554.378-.571 1.187-.041 1.646.053.046.096.078.137.104a4.77 4.77 0 0 1 1.396-.412c.113-.125.243-.345.21-.745-.044-.542-.455-.456-.146-.749",
      color: "#632CA6",
    },
    endpoints: [
      { label: "US1", url: "https://mcp.datadoghq.com/v1/mcp" },
      { label: "US3", url: "https://mcp.us3.datadoghq.com/v1/mcp" },
      { label: "US5", url: "https://mcp.us5.datadoghq.com/v1/mcp" },
      { label: "EU1", url: "https://mcp.datadoghq.eu/v1/mcp" },
      { label: "AP1", url: "https://mcp.ap1.datadoghq.com/v1/mcp" },
      { label: "AP2", url: "https://mcp.ap2.datadoghq.com/v1/mcp" },
      { label: "UK1", url: "https://mcp.uk1.datadoghq.com/v1/mcp" },
    ],
    auth: [
      bearer(
        "Personal or service access token",
        "Use a scoped token for the selected Datadog site.",
      ),
      oauth("Datadog recommends OAuth. An admin may need to allow-list the Hoot redirect URL."),
      {
        id: "legacy-keys",
        kind: "headers",
        label: "API and application keys (legacy)",
        fields: [
          { label: "Datadog API key", name: "dd-api-key" },
          { label: "Datadog application key", name: "dd-application-key" },
        ],
        help: "Prefer a scoped personal or service access token for new connections.",
      },
    ],
  },
  {
    id: "sentry",
    name: "Sentry",
    category: "Observability",
    summary: "Find errors and inspect projects.",
    docsUrl: "https://github.com/getsentry/toolkit#remote-with-an-explicit-sentry-token",
    icon: {
      path: "M13.91 2.505c-.873-1.448-2.972-1.448-3.844 0L6.904 7.92a15.478 15.478 0 0 1 8.53 12.811h-2.221A13.301 13.301 0 0 0 5.784 9.814l-2.926 5.06a7.65 7.65 0 0 1 4.435 5.848H2.194a.365.365 0 0 1-.298-.534l1.413-2.402a5.16 5.16 0 0 0-1.614-.913L.296 19.275a2.182 2.182 0 0 0 .812 2.999 2.24 2.24 0 0 0 1.086.288h6.983a9.322 9.322 0 0 0-3.845-8.318l1.11-1.922a11.47 11.47 0 0 1 4.95 10.24h5.915a17.242 17.242 0 0 0-7.885-15.28l2.244-3.845a.37.37 0 0 1 .504-.13c.255.14 9.75 16.708 9.928 16.9a.365.365 0 0 1-.327.543h-2.287c.029.612.029 1.223 0 1.831h2.297a2.206 2.206 0 0 0 1.922-3.31z",
      color: "#362D59",
    },
    endpoints: [{ label: "Sentry", url: "https://mcp.sentry.dev/mcp" }],
    auth: [
      {
        id: "token",
        kind: "headers",
        label: "Sentry API token",
        fields: [{ label: "Sentry API token", name: "Authorization", prefix: "Sentry-Bearer " }],
        help: "Use an upstream Sentry API token with only the permissions you need.",
      },
      oauth("Authorize the hosted Sentry MCP server for the intended organization."),
    ],
  },
  {
    id: "github",
    name: "GitHub",
    category: "Source control",
    summary: "Explore repositories, issues, and pull requests.",
    docsUrl: "https://github.com/github/github-mcp-server/blob/main/docs/server-configuration.md",
    icon: {
      path: "M12 .297c-6.63 0-12 5.373-12 12 0 5.303 3.438 9.8 8.205 11.385.6.113.82-.258.82-.577 0-.285-.01-1.04-.015-2.04-3.338.724-4.042-1.61-4.042-1.61C4.422 18.07 3.633 17.7 3.633 17.7c-1.087-.744.084-.729.084-.729 1.205.084 1.838 1.236 1.838 1.236 1.07 1.835 2.809 1.305 3.495.998.108-.776.417-1.305.76-1.605-2.665-.3-5.466-1.332-5.466-5.93 0-1.31.465-2.38 1.235-3.22-.135-.303-.54-1.523.105-3.176 0 0 1.005-.322 3.3 1.23.96-.267 1.98-.399 3-.405 1.02.006 2.04.138 3 .405 2.28-1.552 3.285-1.23 3.285-1.23.645 1.653.24 2.873.12 3.176.765.84 1.23 1.91 1.23 3.22 0 4.61-2.805 5.625-5.475 5.92.42.36.81 1.096.81 2.22 0 1.606-.015 2.896-.015 3.286 0 .315.21.69.825.57C20.565 22.092 24 17.592 24 12.297c0-6.627-5.373-12-12-12",
      color: "#181717",
    },
    endpoints: [{ label: "GitHub", url: "https://api.githubcopilot.com/mcp/" }],
    auth: [
      bearer(
        "GitHub personal access token",
        "Use a scoped token. Your organization may restrict PATs.",
      ),
      oauth("Your organization may need to approve the OAuth app used by this client."),
    ],
  },
  {
    id: "exa",
    name: "Exa",
    category: "Web search",
    summary: "Search and research information on the public web.",
    docsUrl: "https://exa.ai/mcp",
    icon: {
      path: "M13.7604 1.9842L13.7654 1.9808L22.3096 15.5317L22.3058 15.5368L23 16.6379L23.0008 16.6383L22.1282 19.1279L20.8031 19.5912V19.5937L12.697 22.4286L12.6962 22.4261L12.5272 22.4852H11.4736L11.3094 22.4279V22.4286L3.2032 19.5937V19.5929L1.8726 19.1274L1 16.6379L1.6964 15.533L1.6955 15.5317L9.6543 2.9096H9.6548L10.2401 1.9812L10.2413 1.9821L10.5364 1.514H13.464L13.7604 1.9842ZM12.1416 15.3293C12.0632 15.3301 11.9517 15.3335 11.8363 15.3382L5.2035 17.6588V18.179L11.8141 20.4913H12.1863L18.802 18.1774V17.6588L12.1416 15.3293ZM13.0005 5.3708V13.5148L19.5346 15.8008L19.856 15.3992L13.4513 5.2414L13.0005 5.3708ZM4.1462 15.3959L4.47 15.8003L10.9999 13.5166V5.3708L10.5491 5.2414L4.1462 15.3959Z",
      color: "#1018EB",
    },
    endpoints: [{ label: "Exa", url: "https://mcp.exa.ai/mcp" }],
    auth: [
      {
        id: "key",
        kind: "headers",
        label: "Exa API key",
        fields: [{ label: "Exa API key", name: "x-api-key" }],
        help: "Use public search terms only. Requests can use your Exa credits.",
      },
      {
        id: "anonymous",
        kind: "none",
        label: "No authentication",
        help: "Exa rate-limits keyless access.",
      },
      oauth("Sign in to Exa if your MCP client supports its OAuth flow."),
    ],
  },
];

/** Look up a local preset. Unknown IDs do not create a trusted entry. */
// Extending the seed directory is a data-only change. Filter malformed
// records and duplicate IDs before search or any href/icon rendering.
const record = (value: unknown): value is Record<string, unknown> =>
  !!value && typeof value === "object" && !Array.isArray(value);
const text = (value: unknown, max: number): value is string =>
  typeof value === "string" &&
  !!value.trim() &&
  value.length <= max &&
  !/[<>]/.test(value) &&
  [...value].every((char) => char.charCodeAt(0) >= 32 && char.charCodeAt(0) !== 127);
const slug = (value: unknown): value is string =>
  typeof value === "string" && /^[a-z][a-z0-9-]{0,47}$/.test(value);
const optionalText = (value: unknown, max: number) => value === undefined || text(value, max);

function https(value: unknown, anchor = false) {
  if (
    typeof value !== "string" ||
    !value.startsWith("https://") ||
    value.length > 2048 ||
    /[\s\\]/.test(value)
  )
    return false;
  try {
    const url = new URL(value);
    return (
      !!url.hostname &&
      !url.username &&
      !url.password &&
      !url.search &&
      (anchor || !url.hash) &&
      !url.port
    );
  } catch {
    return false;
  }
}

export function validateMcpDirectory(value: unknown): readonly McpStarter[] {
  if (!Array.isArray(value)) return [];
  const result: McpStarter[] = [];
  const seen = new Set<string>();
  for (const raw of value.slice(0, 4096)) {
    if (
      !record(raw) ||
      !slug(raw.id) ||
      seen.has(raw.id) ||
      !text(raw.name, 80) ||
      !text(raw.summary, 160) ||
      !optionalText(raw.category, 48) ||
      !https(raw.docsUrl, true) ||
      !Array.isArray(raw.endpoints) ||
      !raw.endpoints.length ||
      raw.endpoints.length > 24 ||
      !raw.endpoints.every(
        (site: unknown) => record(site) && text(site.label, 80) && https(site.url),
      ) ||
      !Array.isArray(raw.auth) ||
      !raw.auth.length ||
      raw.auth.length > 8
    )
      continue;
    if (
      raw.icon !== undefined &&
      (!record(raw.icon) ||
        typeof raw.icon.path !== "string" ||
        raw.icon.path.length > 4096 ||
        !/^[Mm][0-9MmLlHhVvCcSsQqTtAaZz., +-]+$/.test(raw.icon.path) ||
        !/[0-9]/.test(raw.icon.path) ||
        typeof raw.icon.color !== "string" ||
        !/^#[0-9a-f]{6}$/i.test(raw.icon.color))
    )
      continue;
    const authIds = new Set<string>();
    if (
      !raw.auth.every((profile: unknown) => {
        if (
          !record(profile) ||
          !slug(profile.id) ||
          authIds.has(profile.id) ||
          !text(profile.label, 80) ||
          !optionalText(profile.help, 220)
        )
          return false;
        authIds.add(profile.id);
        if (profile.kind === "oauth" || profile.kind === "none") return true;
        if (
          profile.kind !== "headers" ||
          !Array.isArray(profile.fields) ||
          !profile.fields.length ||
          profile.fields.length > 4
        )
          return false;
        const names = new Set<string>();
        return profile.fields.every((field: unknown) => {
          if (
            !record(field) ||
            !text(field.label, 80) ||
            typeof field.name !== "string" ||
            !/^[A-Za-z][A-Za-z0-9-]{0,63}$/.test(field.name) ||
            (field.prefix !== undefined &&
              field.prefix !== "Bearer " &&
              field.prefix !== "Sentry-Bearer ")
          )
            return false;
          const name = field.name.toLowerCase();
          if (names.has(name)) return false;
          names.add(name);
          return true;
        });
      })
    )
      continue;
    const entry = raw as McpStarter;
    result.push(entry);
    seen.add(entry.id);
  }
  return result;
}

export const mcpDirectory = validateMcpDirectory(starters);

export function starterById(id: string): McpStarter | undefined {
  return mcpDirectory.find((entry) => entry.id === id);
}
