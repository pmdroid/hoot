import { useEffect, useId, useRef, useState } from "react";
import type { ReactNode } from "react";
import { useUnsavedChanges } from "./guard";

/** A titled card. Every dashboard section uses the same surface and spacing. */
export function Section({
  title,
  children,
  actions,
}: {
  title: string;
  children: ReactNode;
  actions?: ReactNode;
}) {
  return (
    <section className="panel pad stack section-card" aria-label={title}>
      <div className="between">
        <h2>{title}</h2>
        {actions}
      </div>
      {children}
    </section>
  );
}

const tones = ["neutral", "good", "warn", "accent"] as const;

/** A compact status label. Text always carries the meaning, color only adds it. */
export function StatusPill({
  tone = "neutral",
  children,
}: {
  tone?: (typeof tones)[number];
  children: ReactNode;
}) {
  return <span className={"status-pill " + tone}>{children}</span>;
}

export type SelectOption = { value: string; label: string; disabled?: boolean };

/**
 * A labeled native select. Native selects keep keyboard behavior and small
 * option lists cheap; a disabled control always explains why.
 */
export function SelectRow({
  label,
  value,
  options,
  onChange,
  disabled = false,
  reason,
  help,
}: {
  label: string;
  value: string;
  options: SelectOption[];
  onChange: (value: string) => void;
  disabled?: boolean;
  reason?: string;
  help?: string;
}) {
  const id = useId();
  const reasonId = id + "-reason";
  const helpId = id + "-help";
  const description = [help ? helpId : undefined, disabled && reason ? reasonId : undefined]
    .filter(Boolean)
    .join(" ");
  return (
    <div className="tight select-row">
      <div className="select-row-copy">
        <label htmlFor={id}>{label}</label>
        {help && <small id={helpId}>{help}</small>}
        {disabled && reason && (
          <small id={reasonId} className="field-reason">
            {reason}
          </small>
        )}
      </div>
      <select
        id={id}
        value={value}
        disabled={disabled}
        aria-describedby={description || undefined}
        onChange={(event) => onChange(event.target.value)}
      >
        {options.map((option) => (
          <option key={option.value} value={option.value} disabled={option.disabled}>
            {option.label}
          </option>
        ))}
      </select>
    </div>
  );
}

/** A labeled search input with the same focus ring and error surface as selects. */
export function SearchField({
  label,
  value,
  onChange,
  placeholder,
  maxLength,
}: {
  label: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  maxLength?: number;
}) {
  const id = useId();
  return (
    <div className="tight">
      <label htmlFor={id}>{label}</label>
      <input
        id={id}
        type="search"
        autoComplete="off"
        placeholder={placeholder}
        maxLength={maxLength}
        value={value}
        onChange={(event) => onChange(event.target.value)}
      />
    </div>
  );
}

/**
 * The one save/discard footer. Both actions stay disabled until the draft
 * differs from the last successful snapshot, and while a write is pending.
 */
export function SaveBar({
  dirty,
  pending,
  onSave,
  onDiscard,
  saveLabel = "Save changes",
  discardLabel = "Discard",
  blocked,
}: {
  dirty: boolean;
  pending: boolean;
  onSave: () => void;
  onDiscard: () => void;
  saveLabel?: string;
  discardLabel?: string;
  blocked?: string;
}) {
  return (
    <div className="actions save-bar" aria-busy={pending}>
      {blocked && (
        <small className="field-error" role="alert">
          {blocked}
        </small>
      )}
      <button type="button" className="button" disabled={!dirty || pending} onClick={onDiscard}>
        {discardLabel}
      </button>
      <button
        type="button"
        className="button primary"
        disabled={!dirty || pending || !!blocked}
        onClick={onSave}
      >
        {pending ? "Saving…" : saveLabel}
      </button>
    </div>
  );
}

/**
 * A modal with a contained tab order. Escape closes it and focus returns to
 * the element that opened it, so the keyboard never falls behind the dialog.
 */
export function Dialog({
  title,
  children,
  onClose,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
}) {
  const id = useId();
  const panel = useRef<HTMLDivElement>(null);
  const restore = useRef<HTMLElement | null>(null);
  const close = useRef(onClose);
  useEffect(() => {
    close.current = onClose;
  }, [onClose]);
  useEffect(() => {
    restore.current = document.activeElement as HTMLElement | null;
    const root = panel.current;
    (root && focusable(root)[0])?.focus();
    function onKey(event: KeyboardEvent) {
      if (event.key === "Escape") {
        event.preventDefault();
        close.current();
        return;
      }
      if (event.key !== "Tab" || !root) return;
      const items = focusable(root);
      if (!items.length) {
        event.preventDefault();
        return;
      }
      const first = items[0];
      const last = items[items.length - 1];
      if (event.shiftKey && document.activeElement === first) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && document.activeElement === last) {
        event.preventDefault();
        first.focus();
      }
    }
    document.addEventListener("keydown", onKey);
    return () => {
      document.removeEventListener("keydown", onKey);
      restore.current?.focus();
    };
  }, []);
  return (
    <div
      className="dialog-backdrop"
      onMouseDown={(event) => {
        if (event.target === event.currentTarget) onClose();
      }}
    >
      <div
        ref={panel}
        tabIndex={-1}
        className="panel pad stack dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={id}
      >
        <h2 id={id}>{title}</h2>
        {children}
      </div>
    </div>
  );
}

function focusable(root: HTMLElement) {
  return [
    ...root.querySelectorAll<HTMLElement>(
      'a[href], button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])',
    ),
  ].filter((element) => element.offsetParent !== null);
}

/**
 * A controlled draft over the last successful snapshot. `dirty` feeds the
 * route guard, `reset` restores the snapshot and `commit` accepts a saved value.
 */
export function useDraft<T>(saved: T) {
  const [snapshot, setSnapshot] = useState(saved);
  const [draft, setDraft] = useState(saved);
  const dirty = JSON.stringify(draft) !== JSON.stringify(snapshot);
  useUnsavedChanges(dirty);
  return {
    draft,
    setDraft,
    dirty,
    saved: snapshot,
    reset: () => setDraft(snapshot),
    commit: (next: T) => {
      setSnapshot(next);
      setDraft(next);
    },
  };
}
