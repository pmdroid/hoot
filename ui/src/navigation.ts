import { useEffect, useEffectEvent } from "react";

// Read the browser's traversal directly. React Router still owns history
// writes, but its concurrent render can defer or coalesce POP locations.
export function useBrowserTraversal(onPop: () => void) {
  const notify = useEffectEvent(onPop);
  useEffect(() => {
    function onTraversal() {
      notify();
    }
    window.addEventListener("popstate", onTraversal);
    return () => window.removeEventListener("popstate", onTraversal);
  }, []);
}
