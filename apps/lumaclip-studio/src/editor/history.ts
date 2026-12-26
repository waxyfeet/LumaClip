// Undo and redo of everything that an edit holds, and of the part of a screenshot that is kept.
import type { ClipEdit } from "../types";
import { sameEdit } from "../utils/edit";

const MOST_STEPS = 100;

export interface History<T = ClipEdit> {
  /** Oldest first. */
  past: readonly T[];
  now: T;
  /** What was undone, the next one first. */
  future: readonly T[];
}

/** `same`: whether there is no step between two of them. */
export const historyOf = <T>(same: (a: T, b: T) => boolean) => ({
  /**
   * `untouched` is the recording as it was made: Undo leads back there in the end, also from
   * what was done to the clip some other time.
   */
  start: (now: T, untouched = now): History<T> => ({
    past: same(now, untouched) ? [] : [untouched],
    now,
    future: [],
  }),

  /**
   * One step further. `more`: it goes on with the step before (a slider that is still being
   * moved, a key that is held down), and Undo takes both back at once.
   */
  step(h: History<T>, next: T, more = false): History<T> {
    if (same(h.now, next)) return h;
    const past = more && h.past.length > 0 ? [...h.past] : [...h.past, h.now];
    // The first one stays: it is the way back to the beginning.
    if (past.length > MOST_STEPS) past.splice(1, past.length - MOST_STEPS);
    return { past, now: next, future: [] };
  },
});

export const { start: startHistory, step } = historyOf<ClipEdit>(sameEdit);

export function undo<T>(h: History<T>): History<T> {
  if (h.past.length === 0) return h;
  return { past: h.past.slice(0, -1), now: h.past[h.past.length - 1], future: [h.now, ...h.future] };
}

export function redo<T>(h: History<T>): History<T> {
  if (h.future.length === 0) return h;
  const [after, ...rest] = h.future;
  return { past: [...h.past, h.now], now: after, future: rest };
}
