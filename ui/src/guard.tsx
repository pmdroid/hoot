import { createContext, useContext, useEffect, useId } from "react";

export type Guard = { dirty: boolean; register: (id: string, dirty: boolean) => void };
export const GuardContext = createContext<Guard | null>(null);

/**
 * Tell the shell that a form currently has unsaved edits. The id is stable for
 * the lifetime of the form so several forms can report independently.
 */
export function useUnsavedChanges(dirty: boolean) {
  const guard = useContext(GuardContext);
  const id = useId();
  useEffect(() => {
    guard?.register(id, dirty);
    return () => guard?.register(id, false);
  }, [guard, id, dirty]);
}
