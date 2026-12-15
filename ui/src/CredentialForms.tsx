import type { CredentialForm } from "./types";
type Field = CredentialForm["fields"][number];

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
