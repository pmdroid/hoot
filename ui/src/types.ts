export type Provider = "openrouter" | "sentry" | "github" | "linear" | "datadog";
// `app:<id>` is the generated setup screen of a plugin from the Apps manifest.
export type AppPage = `app:${string}`;
export type Page =
  | "projects"
  | "memory"
  | "home"
  | "apps"
  | "plugins"
  | "admins"
  | "activation"
  | "settings"
  | "intelligence"
  | "administrators"
  | "security"
  | "advanced"
  | Provider
  | AppPage;
export type Member = { actor: string; name: string; role?: string };
export type Session = Member & {
  role: "owner" | "admin" | "member" | "claim" | "denied";
  csrf: string;
  admins: Member[];
  team: string;
  team_id: string;
  slack_role: string;
};
export type LoginSession = Session | { role: "anonymous"; team_id: string };
export type Source = { org: string; project: string; environment: string };
export type CredentialForm = {
  id: string;
  provider: string;
  label: string;
  source: "database" | "environment" | "none";
  callback: string;
  fields: {
    name: string;
    label: string;
    kind: "text" | "secret" | "file";
    accept?: string;
    max_bytes: number;
  }[];
};
export type ChannelPlugin = {
  plugin: string;
  icon?: import("./setup").PluginIcon | null;
  name: string;
  revision: number;
  connection: number | null;
  writes: boolean;
  oauth: boolean;
  channels: string[];
  write_channels: string[];
};
export type Settings = {
  plugins?: ChannelPlugin[];
  credential_forms?: CredentialForm[];
  channels?: (Channel & {
    active: boolean;
    reply_mode: string;
    pending_sources: Provider[];
    lock_mode?: boolean;
    lock_instructions?: boolean;
  })[];
  pending_sources?: Provider[];
  active: boolean;
  revision: number;
  channel: string | null;
  github?: string | null;
  slack_working_scope_missing?: boolean;
  github_app_available?: boolean;
  github_oauth_available?: boolean;
  linear_oauth_available?: boolean;
  linear_oauth?: boolean;
  linear_writes?: boolean;
  reply_mode?: "smart" | "mentions" | "threads" | "all" | "smart_sleeping" | "every_conversation";
  runtime_policy?: { thread_retention_days: number; diagnostic_filter: string };
  channel_defaults?: { mode: string; mode_locked: boolean };
  workspace_guidance?: {
    revision?: number;
    instructions?: string | null;
    text?: string | null;
    updated_by?: string | null;
  };
  workspace_network?: {
    revision?: number;
    origins?: string[];
    restricted?: boolean;
    available_origins?: string[];
    effective_origins?: string[];
  };
  network_policy?: Settings["workspace_network"];
  linear?: string | null;
  datadog?: string | null;
  sentry: Source | null;
  independent_review?: {
    mode: "inherit" | "off" | "selected";
    model: string | null;
    effective_model: string | null;
    default_model: string | null;
  };
  image_generation?: {
    model: string | null;
    price_cap_micro_usd: number;
    per_channel_per_day: number;
  };
  openrouter: { model: string; tools: boolean; review_model?: string | null } | null;
};
export type Model = { id: string; name: string; tools: boolean; chat: boolean };
export type Channel = { id: string; name: string };
// Paths are relative to /api/. Omit the body to GET, or supply an object or null to POST by default.
export type Request = <T = void>(
  path: string,
  body?: object | null,
  signal?: AbortSignal,
  method?: "PUT",
) => Promise<T>;
export type Dashboard = {
  session: Session;
  settings: Settings;
  request: Request;
  signal: AbortSignal;
  busy: boolean;
  write: <T>(task: () => Promise<T>) => Promise<T>;
  navigate: (page: Page, message?: string, updated?: Settings) => void;
  navigateHref: (href: string) => void;
  reload: (message?: string, page?: Page) => void;
  pause: () => void;
};
