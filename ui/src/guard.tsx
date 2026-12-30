import { createContext, useContext, useEffect, useId } from "react";

export type Guard = { dirty: boolean; register: (id: string, dirty: boolean) => void };
export const GuardContext = createContext<Guard | null>(null);

/**
 * Tell the shell that a form currently has unsaved edits. The id is stable for
 * the lifetime of the form so several forms can report independently.
 */
export function useUnsavedChanges(dirty: boolean) {
  // Register once per edit. React Router can defer a navigation while the
  // shell updates, so re-registering on every shell render can stall it.
  const register = useContext(GuardContext)?.register;
  const id = useId();
  useEffect(() => {
    if (!dirty || !register) return;
    register(id, true);
    return () => register(id, false);
  }, [register, id, dirty]);
}
