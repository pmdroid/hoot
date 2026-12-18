import { useEffect, useRef, useState, type ReactNode } from "react";

/** App diagnostics and scoped actions open separately from the overview. */
export function AppDetailsDialog({
  title,
  triggerLabel = title,
  closeLabel = "Close details",
  children,
}: {
  title: string;
  triggerLabel?: string;
  closeLabel?: string;
  children: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const dialog = useRef<HTMLDialogElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (open) dialog.current?.showModal();
  }, [open]);

  return (
    <>
      <button className="button" type="button" ref={trigger} onClick={() => setOpen(true)}>
        {triggerLabel}
      </button>
      {open && (
        <dialog
          ref={dialog}
          className="panel pad"
          aria-label={title}
          style={{
            width: "min(42rem, calc(100vw - 2rem))",
            maxHeight: "calc(100dvh - 2rem)",
            overflow: "auto",
            overflowWrap: "anywhere",
          }}
          onKeyDown={(event) => event.stopPropagation()}
          onClose={() => {
            setOpen(false);
            trigger.current?.focus();
          }}
        >
          <div className="stack">
            <h2>{title}</h2>
            <button className="button" type="button" onClick={() => dialog.current?.close()}>
              {closeLabel}
            </button>
            {children}
          </div>
        </dialog>
      )}
    </>
  );
}
