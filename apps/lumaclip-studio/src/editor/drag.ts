// Pulling something with the mouse, from the button going down to it coming up. What moves
// is drawn by whoever is told; the keyboard stays where it was, so that Space goes on
// playing after a handle was moved.
import { useEffect, useRef, type PointerEvent as ReactPointerEvent } from "react";
import { useKeys } from "../kit/keys";

export interface Pull {
  /** `x`: how far the mouse is from where it went down. */
  move: (x: number, e: PointerEvent) => void;
  /** `moved`: false for a click. */
  end: (moved: boolean) => void;
  /** Escape, or the mouse was taken away: everything as before. */
  cancel: () => void;
}

const CLICK_PX = 3;

/** `begin` is asked when the button goes down; null: not for this one. */
export function usePull(begin: (e: ReactPointerEvent<HTMLElement>) => Pull | null) {
  const pull = useRef<{ now: Pull; from: number; moved: boolean; stop: () => void } | null>(null);
  const finish = (how: "end" | "cancel") => {
    const { current } = pull;
    if (!current) return;
    pull.current = null;
    current.stop();
    if (how === "end") current.now.end(current.moved);
    else current.now.cancel();
  };
  useEffect(() => () => finish("cancel"), []);
  useKeys((key) => {
    if (key !== "Escape" || !pull.current) return false;
    finish("cancel");
    return true;
  });
  return (e: ReactPointerEvent<HTMLElement>) => {
    if (e.button !== 0 || pull.current) return;
    const now = begin(e);
    if (!now) return;
    e.preventDefault();
    e.stopPropagation();
    const from = e.clientX;
    const { pointerId, currentTarget } = e;
    currentTarget.setPointerCapture(pointerId);
    const over = new AbortController();
    const on = (name: "pointermove" | "pointerup" | "pointercancel", act: (e: PointerEvent) => void) =>
      currentTarget.addEventListener(name, act, { signal: over.signal });
    pull.current = { now, from, moved: false, stop: () => over.abort() };
    on("pointermove", (m) => {
      const { current } = pull;
      if (!current || (!current.moved && Math.abs(m.clientX - from) < CLICK_PX)) return;
      current.moved = true;
      now.move(m.clientX - from, m);
    });
    on("pointerup", () => finish("end"));
    on("pointercancel", () => finish("cancel"));
  };
}
