import { useEffect, useId, useRef, useState, type KeyboardEvent } from "react";
import { Badge, Notice, useDashboard } from "./shared";
import type { Model } from "./types";

export function mode(tools: boolean) {
  return tools ? "Tool calls" : "Text only";
}

// Only the catalog and the selected model live in React state, never the key.
type Catalog = {
  models?: Model[];
  selected?: Model;
  open?: boolean;
  loading?: boolean;
  error?: unknown;
  unavailable?: string;
};

export function useModelPicker(savedId?: string, excludeId?: string, toolsOnly = false) {
  const { request, signal } = useDashboard();
  const [catalog, setCatalog] = useState<Catalog>({});
  const active = useRef<AbortController | null>(null);

  function reset() {
    active.current?.abort();
    setCatalog({});
  }

  async function load(key?: string, preferred = savedId) {
    active.current?.abort();
    const controller = new AbortController();
    active.current = controller;
    setCatalog((current) => ({ ...current, open: false, loading: true, error: undefined }));
    try {
      const response = await request<{ models: Model[] }>(
        "models",
        key === undefined ? {} : { key },
        controller.signal,
      );
      if (signal.aborted || controller.signal.aborted) return;
      const models = response.models.filter(
        (model) => model.id !== excludeId && (!toolsOnly || model.tools),
      );
      const selected = models.find((item) => item.chat && item.id === preferred);
      setCatalog({
        models,
        selected,
        open: models.length > 0 && !selected,
        unavailable: !models.length
          ? "No models available. Check account routes and privacy settings, then refresh."
          : preferred && !selected
            ? preferred +
              " is unavailable for text chat. Check your route or test another model. Saved settings are unchanged."
            : undefined,
      });
    } catch (error) {
      if (signal.aborted || controller.signal.aborted) return;
      // A failed refresh must leave an existing choice intact.
      setCatalog((current) => ({ ...current, loading: false, error }));
    }
  }

  useEffect(() => {
    // oxlint-disable-next-line react/set-state-in-effect -- Loading the catalog is the external sync.
    if (savedId) void load();
    return () => active.current?.abort();
    // oxlint-disable-next-line react-hooks/exhaustive-deps -- Reload the catalog only when the saved model changes.
  }, [savedId, excludeId]);

  function toggle(open: boolean) {
    setCatalog((current) => ({ ...current, open }));
  }

  function select(selected: Model) {
    setCatalog((current) => ({ ...current, selected, open: false, unavailable: undefined }));
  }

  return { catalog, load, reset, toggle, select };
}

type Props = {
  picker: ReturnType<typeof useModelPicker>;
  reload: () => void;
  showPrimaryGuidance?: boolean;
};

export function ModelPicker({ picker, reload, showPrimaryGuidance = true }: Props) {
  const { models, selected, open, loading, error, unavailable } = picker.catalog;
  const [query, setQuery] = useState("");
  const trigger = useRef<HTMLButtonElement>(null);
  const search = useRef<HTMLInputElement>(null);
  const options = useRef<HTMLDivElement>(null);
  const menuId = useId();

  useEffect(() => {
    if (open) search.current?.focus();
    // oxlint-disable-next-line react/set-state-in-effect -- Clear the search when the menu closes.
    else setQuery("");
  }, [open]);

  function onMenuKey(event: KeyboardEvent<HTMLDivElement>) {
    if (event.nativeEvent.isComposing || !search.current || !options.current) return;
    if (event.key === "Escape") {
      event.preventDefault();
      picker.toggle(false);
      trigger.current?.focus();
    } else if (event.key === "Enter" && event.target === search.current) {
      event.preventDefault();
      options.current.querySelector<HTMLButtonElement>("button:enabled")?.click();
    } else if (event.key === "ArrowUp" || event.key === "ArrowDown") {
      event.preventDefault();
      const items = [
        search.current,
        ...options.current.querySelectorAll<HTMLButtonElement>("button:enabled"),
      ];
      const index = items.findIndex((item) => item === event.target);
      items[index + (event.key === "ArrowDown" ? 1 : -1)]?.focus();
    }
  }

  const tokens = query.toLowerCase().trim().split(/\s+/);
  const results =
    open && models
      ? models.filter((item) => {
          const text = (item.id + " " + item.name).toLowerCase();
          return tokens.every((token) => text.includes(token));
        })
      : [];

  return (
    <div className="stack">
      <div className="tight">
        <div className="between">
          <strong>Model</strong>
          <button type="button" className="link" onClick={reload}>
            {error ? "Retry" : models ? "Refresh" : "Load models"}
          </button>
        </div>
        <button
          type="button"
          className="button picker"
          ref={trigger}
          disabled={!models?.length}
          aria-expanded={!!open}
          aria-controls={open ? menuId : undefined}
          onClick={() => picker.toggle(!open)}
        >
          {selected ? (
            <span className="tight">
              <strong>{selected.name}</strong>
              <code>{selected.id}</code>
            </span>
          ) : (
            <strong>Choose a chat model</strong>
          )}
          <span aria-hidden="true">⌄</span>
        </button>
        {open && models && (
          <div className="menu" onKeyDown={onMenuKey} id={menuId}>
            <input
              type="search"
              ref={search}
              aria-label="Search models"
              autoComplete="off"
              spellCheck={false}
              placeholder="Search by provider, model name or ID"
              value={query}
              onChange={(event) => {
                setQuery(event.target.value);
                if (options.current) options.current.scrollTop = 0;
              }}
            />
            <div className="options" ref={options}>
              {results.map((item) => (
                <button
                  key={item.id}
                  type="button"
                  className="option"
                  disabled={!item.chat}
                  aria-pressed={item.id === selected?.id}
                  onClick={() => {
                    picker.select(item);
                    trigger.current?.focus();
                  }}
                >
                  <span className="tight grow">
                    <strong>{item.name}</strong>
                    <code>{item.id}</code>
                    {!item.chat && <small>Requires text input and output.</small>}
                  </span>
                  <Badge on={item.chat && item.tools}>
                    {item.chat ? mode(item.tools) : "No text chat"}
                  </Badge>
                </button>
              ))}
              {!results.length && <p>No matches. Try a provider name or exact model ID.</p>}
            </div>
            <small role="status">
              {results.length} of {models.length} account models
            </small>
          </div>
        )}
      </div>
      {selected && showPrimaryGuidance && (
        <div className="tight">
          <strong>{mode(selected.tools)}</strong>
          <p>
            {selected.tools
              ? "This model can request lookups from connected apps."
              : "This model cannot request lookups. Choose a tool-capable model to read connected apps."}
          </p>
        </div>
      )}
      {unavailable && !loading && !error && (
        <div className="notice error" role="alert">
          {unavailable}
        </div>
      )}
      <Notice error={error} message={loading ? "Loading the account catalog…" : ""} />
    </div>
  );
}
