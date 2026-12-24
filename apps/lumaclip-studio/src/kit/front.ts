// Whether the window is what the user works with, for what is drawn or prepared only then.
import { useSyncExternalStore } from "react";
import { isInFront } from "../state/start";

function whenItChanges(tell: () => void) {
  window.addEventListener("focus", tell);
  window.addEventListener("blur", tell);
  document.addEventListener("visibilitychange", tell);
  return () => {
    window.removeEventListener("focus", tell);
    window.removeEventListener("blur", tell);
    document.removeEventListener("visibilitychange", tell);
  };
}

export const useInFront = (): boolean => useSyncExternalStore(whenItChanges, isInFront);
