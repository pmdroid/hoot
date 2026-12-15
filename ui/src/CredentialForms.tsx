import { useState } from "react";
import { ApiError } from "./api";
import { Notice, useDashboard } from "./shared";
import type { CredentialForm, Provider, Settings } from "./types";

const sources = {
  none: "Set up",
  environment: "From server",
  database: "Saved in Hoot",
};

async function encodeFields(config: CredentialForm, data: FormData) {
  const fields: Record<string, string> = Object.create(null);
  for (const field of config.fields) {
    const value = data.get(field.name);
    if (value === null || (typeof value === "string" ? !value.trim() : !value.size))
      throw new ApiError(400, field.label + " is required.");
    const size = typeof value === "string" ? new TextEncoder().encode(value).length : value.size;
    if (size > field.max_bytes)
      throw new ApiError(400, field.label + " exceeds the limit of " + field.max_bytes + " bytes.");
    if (typeof value === "string") {
      fields[field.name] = value;
    } else {
      const bytes = new Uint8Array(await value.arrayBuffer());
      let binary = "";
      for (const byte of bytes) binary += String.fromCharCode(byte);
      fields[field.name] = btoa(binary);
    }
  }
  return fields;
}

function Editor({ config, provider }: { config: CredentialForm; provider: Provider }) {
  const { settings, signal, write, request, navigate, busy } = useDashboard();
  const [expanded, setExpanded] = useState(false);
  const [error, setError] = useState<unknown>();
  async function save(data?: FormData) {
    if (
      busy ||
      (!data &&
        !window.confirm(
          "Delete saved " +
            config.label +
            " credentials? Hoot will use server settings if available.",
        ))
    )
      return;
    setError(undefined);
    try {
      const updated = await write(async () => {
        const fields = data ? await encodeFields(config, data) : {};
        return request<Settings>("settings/credentials", {
          id: config.id,
          revision: settings.revision,
          fields,
        });
      });
      if (!signal.aborted)
        navigate(
          provider,
          config.label + (data ? " credentials saved." : " credentials deleted."),
          updated,
        );
    } catch (reason) {
      if (!signal.aborted) setError(reason);
    }
  }
  return (
    <div className="selection stack">
      <button
        className="link between"
        type="button"
        disabled={busy}
        aria-expanded={expanded}
        onClick={() => {
          setError(undefined);
          setExpanded(!expanded);
        }}
      >
        <strong>{config.label} credentials</strong>
        <small>{expanded ? "Close" : sources[config.source] + " ▾"}</small>
      </button>
      {expanded && (
        <form
          className="stack"
          autoComplete="off"
          onSubmit={(e) => {
            e.preventDefault();
            const form = e.currentTarget;
            const data = new FormData(form);
            form.reset();
            void save(data);
          }}
        >
          <small>
            Hoot encrypts credentials and never displays saved values. Enter every field to replace
            them. To switch app identities, disconnect the current account first.
          </small>
          {config.callback && (
            <div className="tight">
              <strong>Callback URL</strong>
              <code>{config.callback}</code>
            </div>
          )}
          <fieldset className="stack" disabled={busy}>
            {config.fields.map((field) => (
              <CredentialInput key={field.name} field={field} />
            ))}
            <button type="submit" className="button primary">
              Save credentials
            </button>
            {config.source === "database" && (
              <button type="button" className="link" onClick={() => save()}>
                Delete saved credentials
              </button>
            )}
          </fieldset>
          <Notice error={error} />
        </form>
      )}
    </div>
  );
}

type Field = CredentialForm["fields"][number];

// One write-only credential control, shared by the legacy editors and the
// generated Apps setup screens. A value never comes back from the server, so
// the input always starts empty.
export function CredentialInput({
  field,
  id,
  error,
  hint,
  onChange,
}: {
  field: Field;
  id?: string;
  error?: string;
  hint?: string;
  onChange?: (value: string | File | undefined) => void;
}) {
  const errorId = id && error ? id + "-error" : undefined;
  return (
    <label className="tight" htmlFor={id}>
      {field.label}
      <input
        id={id}
        type={field.kind === "secret" ? "password" : field.kind}
        name={field.name}
        required
        spellCheck={false}
        autoComplete={field.kind === "secret" ? "new-password" : "off"}
        accept={field.kind === "file" ? field.accept : undefined}
        maxLength={field.kind === "file" ? undefined : field.max_bytes}
        aria-invalid={error ? true : undefined}
        aria-describedby={errorId}
        onChange={
          onChange &&
          ((e) =>
            onChange(
              field.kind === "file"
                ? (e.currentTarget.files?.[0] ?? undefined)
                : e.currentTarget.value,
            ))
        }
      />
      {(hint || field.kind === "file") && (
        <small>{hint ?? field.accept + " · up to " + field.max_bytes + " bytes"}</small>
      )}
      {error && (
        <small className="field-error" id={errorId}>
          {error}
        </small>
      )}
    </label>
  );
}

export function CredentialForms({ provider }: { provider: Provider }) {
  const { settings } = useDashboard();
  return settings.credential_forms
    ?.filter((config) => config.provider === provider)
    .map((config) => <Editor key={config.id} config={config} provider={provider} />);
}
