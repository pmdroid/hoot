import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { ApiError } from "./api";
import type { Option, OptionsResponse } from "./setup";

type Load = (
  query: string,
  cursor: string | undefined,
  signal: AbortSignal,
) => Promise<OptionsResponse>;
type List = {
  options: Option[];
  cursor?: string;
  loading: boolean;
  /** "inaccessible" when the host refuses the read, otherwise any failure. */
  failure?: { inaccessible: boolean; message: string };
};

type Props = {
  autoSelect: boolean;
  id: string;
  label: string;
  describedBy?: string;
  invalid: boolean;
  multiple: boolean;
  searchable: boolean;
  value: string[];
  labels: Record<string, string>;
  /** Why the list cannot load yet. The control stays disabled while set. */
  blocked?: string;
  disabled: boolean;
  load: Load;
  onChange: (value: string[], labels: Record<string, string>) => void;
};

// A combobox over host-resolved options. Each request aborts the previous one
// and a late response for an older query or page is dropped, so the list
// always matches what the user last asked for.
export function OptionPicker(props: Props) {
  const { id, label, multiple, searchable, value, labels, blocked, disabled, load, onChange } =
    props;
  const listId = useId();
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [list, setList] = useState<List>({ options: [], loading: false });
  const [active, setActive] = useState(0);
  const sequence = useRef(0);
  const controller = useRef<AbortController | null>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const search = useRef<HTMLInputElement>(null);

  async function fetchPage(text: string, cursor?: string) {
    controller.current?.abort();
    const current = new AbortController();
    controller.current = current;
    const ticket = ++sequence.current;
    setList((previous) => ({
      options: cursor ? previous.options : [],
      cursor: cursor ? previous.cursor : undefined,
      loading: true,
    }));
    try {
      const page = await load(searchable ? text.trim() : "", cursor, current.signal);
      if (ticket !== sequence.current || current.signal.aborted) return;
      if (
        props.autoSelect &&
        !multiple &&
        !value.length &&
        !cursor &&
        !text &&
        !page.cursor &&
        page.complete !== false &&
        page.options.length === 1
      ) {
        choose(page.options[0]);
        return;
      }
      setList((previous) => {
        const seen = new Set(cursor ? previous.options.map((o) => o.value) : []);
        const added = page.options.filter((o) => !seen.has(o.value) && seen.add(o.value));
        return {
          options: cursor ? [...previous.options, ...added] : added,
          cursor: page.cursor ?? undefined,
          loading: false,
        };
      });
    } catch (error) {
      if (ticket !== sequence.current || current.signal.aborted) return;
      const inaccessible = error instanceof ApiError && error.status === 403;
      setList((previous) => ({
        ...previous,
        loading: false,
        failure: {
          inaccessible,
          message: inaccessible
            ? "Hoot cannot read these options with the current connection. Check its access, then retry."
            : error instanceof ApiError
              ? error.message
              : "Options could not load.",
        },
      }));
    }
  }

  // Inputs changing (a new `load`) or the control closing resets the list.
  useEffect(() => {
    if (!open) return;
    const timer = setTimeout(() => void fetchPage(query), query ? 250 : 0);
    return () => {
      clearTimeout(timer);
      controller.current?.abort();
    };
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Refetch on a new query, new inputs or reopening.
  }, [open, query, load]);
  useEffect(() => () => controller.current?.abort(), []);
  useEffect(() => {
    if (open) search.current?.focus();
  }, [open]);

  function close(focus = true) {
    controller.current?.abort();
    sequence.current++;
    setOpen(false);
    setQuery("");
    setActive(0);
    setList({ options: [], loading: false });
    if (focus) trigger.current?.focus();
  }

  const shown = searchable
    ? list.options
    : list.options.filter((o) =>
        (o.label + " " + o.value).toLowerCase().includes(query.toLowerCase()),
      );

  function choose(option: Option) {
    const nextLabels = { ...labels, [option.value]: option.label };
    if (!multiple) {
      onChange([option.value], nextLabels);
      close();
      return;
    }
    onChange(
      value.includes(option.value)
        ? value.filter((v) => v !== option.value)
        : [...value, option.value],
      nextLabels,
    );
  }

  function keys(event: KeyboardEvent) {
    if (event.key === "Escape") {
      event.preventDefault();
      close();
    } else if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      const step = event.key === "ArrowDown" ? 1 : -1;
      setActive((index) => Math.max(0, Math.min(shown.length - 1, index + step)));
    } else if (event.key === "Enter") {
      event.preventDefault();
      if (shown[active]) choose(shown[active]);
    }
  }

  const summary = value.length
    ? value.map((v) => labels[v] ?? v).join(", ")
    : blocked || "Choose " + label.toLowerCase();
  const optionId = (index: number) => listId + "-" + index;
  return (
    <div className="tight">
      <button
        ref={trigger}
        id={id}
        type="button"
        className="button picker"
        aria-haspopup="listbox"
        aria-expanded={open}
        aria-invalid={props.invalid || undefined}
        aria-describedby={props.describedBy}
        aria-label={label + ": " + summary}
        disabled={disabled || !!blocked}
        onClick={() => (open ? close() : setOpen(true))}
      >
        <span className="grow">{summary}</span>
        <span aria-hidden="true">▾</span>
      </button>
      {open && (
        <div className="menu" onKeyDown={keys}>
          <input
            ref={search}
            role="combobox"
            aria-label={"Search " + label.toLowerCase()}
            aria-expanded="true"
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={shown[active] ? optionId(active) : undefined}
            value={query}
            placeholder={searchable ? "Search" : "Filter"}
            spellCheck={false}
            autoComplete="off"
            onChange={(e) => {
              setQuery(e.target.value);
              setActive(0);
            }}
            onBlur={(e) => {
              if (!e.currentTarget.parentElement?.contains(e.relatedTarget)) close(false);
            }}
          />
          <ul
            className="options"
            role="listbox"
            id={listId}
            aria-label={label}
            aria-multiselectable={multiple || undefined}
            aria-busy={list.loading}
          >
            {shown.map((option, index) => (
              <li
                key={option.value}
                id={optionId(index)}
                role="option"
                className={"option" + (index === active ? " active" : "")}
                aria-selected={value.includes(option.value)}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => choose(option)}
              >
                <span className="tight grow">
                  <span>{option.label}</span>
                  {option.detail && <small>{option.detail}</small>}
                </span>
                {value.includes(option.value) && <span aria-hidden="true">✓</span>}
              </li>
            ))}
          </ul>
          {list.loading && <p role="status">Loading options…</p>}
          {!list.loading && !list.failure && !shown.length && (
            <p role="status">
              {query ? "No matches. Try another search." : "No options available."}
            </p>
          )}
          {list.failure && (
            <div className="tight menu-note" role="alert">
              <small>{list.failure.message}</small>
              <button
                type="button"
                className="link"
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => void fetchPage(query, list.cursor)}
              >
                Retry
              </button>
            </div>
          )}
          {list.cursor && !list.loading && !list.failure && (
            <button
              type="button"
              className="option more"
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => void fetchPage(query, list.cursor)}
            >
              Load more
            </button>
          )}
        </div>
      )}
      {multiple && value.length > 0 && (
        <div className="actions chips">
          {value.map((v) => (
            <button
              key={v}
              type="button"
              className="badge on"
              disabled={disabled}
              aria-label={"Remove " + (labels[v] ?? v)}
              onClick={() =>
                onChange(
                  value.filter((other) => other !== v),
                  labels,
                )
              }
            >
              {labels[v] ?? v} ✕
            </button>
          ))}
        </div>
      )}
      {!multiple && value.length > 0 && !props.invalid && !disabled && !blocked && (
        <button type="button" className="link" onClick={() => onChange([], labels)}>
          Clear {label.toLowerCase()}
        </button>
      )}
    </div>
  );
}
