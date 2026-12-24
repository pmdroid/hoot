import { useState } from "react";

export function NetworkDomain({
  selected,
  allowed,
  disabled,
  onAdd,
}: {
  selected: string[];
  allowed?: string[];
  disabled: boolean;
  onAdd: (origin: string) => void;
}) {
  const [value, setValue] = useState("");
  const [error, setError] = useState("");

  function add() {
    const domain = value
      .trim()
      .toLowerCase()
      .replace(/^https:\/\//, "")
      .replace(/\/$/, "");
    const labels = domain.split(".");
    if (
      domain.length > 253 ||
      labels.length < 2 ||
      labels.some((part) => !/^[a-z0-9](?:[a-z0-9-]{0,61}[a-z0-9])?$/.test(part)) ||
      /^(?:\d+|0x[0-9a-f]+|localhost|localdomain|local|internal|intranet|lan|home|corp|arpa|onion)$/.test(
        labels.at(-1)!,
      )
    ) {
      setError("Enter a public domain such as api.example.com without a path, port or wildcard.");
      return;
    }
    const origin = "https://" + domain;
    if (allowed && !allowed.includes(origin)) {
      setError("Allow this domain in workspace network settings first.");
      return;
    }
    if (selected.includes(origin)) {
      setError("This domain is already selected.");
      return;
    }
    onAdd(origin);
    setValue("");
    setError("");
  }

  return (
    <div className="tight">
      <div className="actions">
        <label className="tight">
          HTTPS domain
          <input
            type="text"
            placeholder="api.example.com"
            autoComplete="off"
            spellCheck={false}
            value={value}
            disabled={disabled}
            aria-invalid={!!error}
            onChange={(event) => {
              setValue(event.target.value);
              setError("");
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                add();
              }
            }}
          />
        </label>
        <button type="button" className="button" disabled={disabled || !value.trim()} onClick={add}>
          Add domain
        </button>
      </div>
      {error && <p role="alert">{error}</p>}
    </div>
  );
}
