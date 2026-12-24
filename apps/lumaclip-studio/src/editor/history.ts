// Undo and redo of everything that an edit holds.
import type { ClipEdit } from "../types";
import { sameEdit } from "../utils/edit";

const MOST_STEPS = 100;

export interface History {
  /** Oldest first. */
  past: readonly ClipEdit[];
  now: ClipEdit;
  /** What was undone, the next one first. */
  future: readonly ClipEdit[];
}

export const startHistory = (now: ClipEdit): History => ({ past: [], now, future: [] });

/**
 * One step further. `more`: it goes on with the step before (a slider that is still being
 * moved, a key that is held down), and Undo takes both back at once.
 */
export function step(h: History, next: ClipEdit, more = false): History {
  if (sameEdit(h.now, next)) return h;
  const past = more && h.past.length > 0 ? h.past : [...h.past, h.now].slice(-MOST_STEPS);
  return { past, now: next, future: [] };
}

export function undo(h: History): History {
  const before = h.past[h.past.length - 1];
  if (!before) return h;
  return { past: h.past.slice(0, -1), now: before, future: [h.now, ...h.future] };
}

export function redo(h: History): History {
  const [after, ...rest] = h.future;
  if (!after) return h;
  return { past: [...h.past, h.now], now: after, future: rest };
}
