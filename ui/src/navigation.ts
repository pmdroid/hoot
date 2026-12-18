import { useEffect, useEffectEvent, useRef } from "react";
import { useLocation, useNavigationType } from "react-router";

// The router owns browser history. Existing screens keep their local form
// state and update their selected destination on Back/Forward only.
export function useBrowserTraversal(onPop: () => void) {
  const { key } = useLocation();
  const type = useNavigationType();
  const prior = useRef(key);
  const notify = useEffectEvent(onPop);
  useEffect(() => {
    const moved = prior.current !== key;
    prior.current = key;
    if (moved && type === "POP") notify();
  }, [key, type]);
}
