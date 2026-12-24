// Build-time declarations only. No client values, token access or callbacks in QuickJS.
interface Identity {
  id: string;
  provider: string;
  label: string;
}

export type ClientRegistration = {
  source: "explicit" | "metadata";
  issuer: string;
  registration_endpoint: string;
  token_endpoint_auth_method: "none";
};

export type OAuthClient =
  | { publicClient?: boolean; pkce?: boolean; registration?: never }
  | { publicClient: true; pkce?: true; registration: ClientRegistration };

export function validateRegistration(
  registration: ClientRegistration,
  publicClient?: boolean,
  pkce?: boolean,
) {
  if (
    !registration ||
    publicClient !== true ||
    pkce !== true ||
    registration.token_endpoint_auth_method !== "none" ||
    !["explicit", "metadata"].includes(registration.source) ||
    Object.keys(registration).some(
      (k) =>
        !["source", "issuer", "registration_endpoint", "token_endpoint_auth_method"].includes(k),
    )
  )
    throw new Error("Invalid public OAuth registration");
  const { issuer, registration_endpoint } = registration;
  if (typeof issuer !== "string" || typeof registration_endpoint !== "string")
    throw new Error("Invalid registration URL");
  if (issuer !== new URL(issuer).origin) endpoint(issuer);
  else if (!issuer.startsWith("https://")) throw new Error("Expected an HTTPS issuer");
  endpoint(registration_endpoint);
  return {
    source: registration.source,
    issuer,
    registration_endpoint,
    token_endpoint_auth_method: registration.token_endpoint_auth_method,
  };
}

type OAuthOptions = Identity &
  OAuthClient & {
    authorizationUrl: string;
    tokenUrl: string;
    scopes: string[];
    writeScopes?: string[];
    params?: Record<string, string>;
    separator?: "," | " ";
  };

export type CredentialField = {
  name: string;
  label: string;
  max_bytes: number;
} & ({ kind: "text" | "secret" } | { kind: "file"; accept: string });

function identity({ id, provider, label }: Identity) {
  const name = /^[a-z][a-z0-9_]{0,47}$/;
  if (
    ![id, provider].every((v) => typeof v === "string" && name.test(v)) ||
    typeof label !== "string" ||
    !label.trim() ||
    label.length > 80 ||
    /\p{Cc}/u.test(label)
  ) {
    throw new Error("Invalid credential registration");
  }
  return { id, provider, label };
}

function endpoint(raw: string) {
  const url = new URL(raw);
  if (
    url.protocol !== "https:" ||
    url.username ||
    url.password ||
    raw !== url.origin + url.pathname
  ) {
    throw new Error("Expected an absolute HTTPS endpoint without credentials, query or fragment");
  }
  return raw;
}

export function oauthFields(publicClient = false): CredentialField[] {
  const fields: CredentialField[] = [
    { name: "client_id", label: "Client ID", kind: "text", max_bytes: 256 },
  ];
  if (!publicClient)
    fields.push({ name: "client_secret", label: "Client secret", kind: "secret", max_bytes: 4096 });
  return fields;
}

function oauth2(options: OAuthOptions) {
  const { scopes, writeScopes = [], pkce = true, params = {}, separator = " " } = options;
  const all = [...scopes, ...writeScopes];
  if (
    !Array.isArray(scopes) ||
    !Array.isArray(writeScopes) ||
    all.some(
      (scope) => typeof scope !== "string" || !/^[\x21-\x7e]+$/.test(scope) || /[,"\\]/.test(scope),
    ) ||
    new Set(all).size !== all.length ||
    ![" ", ","].includes(separator) ||
    typeof pkce !== "boolean" ||
    (options.publicClient !== undefined && typeof options.publicClient !== "boolean") ||
    (options.publicClient && !pkce)
  ) {
    throw new Error("Invalid OAuth scope or PKCE options");
  }
  // Protect state, redirect URI, PKCE and other host-controlled parameters.
  const extra: Record<string, string> = {};
  for (const [key, value] of Object.entries(params)) {
    if (
      !["actor", "prompt", "access_type", "audience"].includes(key) ||
      typeof value !== "string" ||
      !value ||
      value.length > 256 ||
      /\p{Cc}/u.test(value)
    ) {
      throw new Error("Unsupported OAuth parameter");
    }
    extra[key] = value;
  }
  return {
    ...identity(options),
    fields: oauthFields(options.publicClient),
    auth: {
      kind: "oauth2" as const,
      ...(options.publicClient && { public_client: true }),
      ...(options.registration !== undefined && {
        registration: validateRegistration(options.registration, options.publicClient, pkce),
      }),
      authorization_url: endpoint(options.authorizationUrl),
      token_url: endpoint(options.tokenUrl),
      scopes: [...scopes],
      write_scopes: [...writeScopes],
      pkce,
      params: extra,
      separator,
    },
  };
}

function githubApp(options: Identity & { installation?: boolean }) {
  const privateKey = {
    name: "private_key",
    label: "Private key",
    kind: "file",
    accept: ".pem",
    max_bytes: 8192,
  } satisfies CredentialField;
  return {
    ...identity(options),
    fields: options.installation
      ? ([
          { name: "issuer", label: "App ID", kind: "text", max_bytes: 20 },
          privateKey,
          { name: "installation", label: "Installation ID", kind: "text", max_bytes: 20 },
        ] satisfies CredentialField[])
      : ([
          { name: "app_id", label: "App ID", kind: "text", max_bytes: 20 },
          { name: "slug", label: "App slug", kind: "text", max_bytes: 100 },
          { name: "owner", label: "Installation owner", kind: "text", max_bytes: 39 },
          privateKey,
        ] satisfies CredentialField[]),
    auth: { kind: "githubApp" as const },
  };
}

interface ApiKeyOptions extends Identity {
  /** Label of the single secret input. Defaults to "API key". */
  keyLabel?: string;
  /** Largest accepted key in bytes, 16 to 8192. Defaults to 4096. */
  maxBytes?: number;
}

/**
 * A single write-only API key. The Rust host decides how the key is sent to
 * the provider's approved endpoints. Plugins and browsers never read it back.
 */
function apiKey(options: ApiKeyOptions) {
  const { keyLabel = "API key", maxBytes = 4096 } = options;
  if (
    typeof keyLabel !== "string" ||
    !keyLabel.trim() ||
    keyLabel.length > 80 ||
    /\p{Cc}/u.test(keyLabel) ||
    !Number.isSafeInteger(maxBytes) ||
    maxBytes < 16 ||
    maxBytes > 8192
  ) {
    throw new Error("Invalid API key options");
  }
  return {
    ...identity(options),
    fields: [
      { name: "api_key", label: keyLabel, kind: "secret", max_bytes: maxBytes },
    ] satisfies CredentialField[],
    auth: { kind: "apiKey" as const },
  };
}

export const auth = { oauth2, githubApp, apiKey };

export type CredentialForm = ReturnType<typeof oauth2 | typeof githubApp | typeof apiKey>;

export function authManifest(forms: CredentialForm[]) {
  if (new Set(forms.map((form) => form.id)).size !== forms.length) {
    throw new Error("Duplicate credential registration");
  }
  return JSON.stringify(forms, null, 2) + "\n";
}
