// Short messages at the bottom of the window. They never cover a question and never take
// the keyboard. Anything the user must not miss belongs into the status light or on the
// thing it is about: a message is gone after a few seconds.
import { createStore } from "./store";

export interface Toast {
  id: number;
  text: string;
  /** Something did not work. Stays longer. */
  bad: boolean;
  action: { label: string; run: () => void } | null;
}

interface ToastOptions {
  bad?: boolean;
  action?: { label: string; run: () => void };
  /** How long it stays. */
  ms?: number;
  /** A message with the same key takes the place of the one before it. */
  key?: string;
}

export const toasts = createStore<Toast[]>([]);

/** So many at once, unless more of them have a button: that one is gone with its notice. */
const AT_MOST = 3;
let nextId = 1;
const keys = new Map<string, number>();
const timers = new Map<number, number>();

/** Shows a message; `dismissToast` with the id it gives takes it away early. */
export function toast(text: string, options: ToastOptions = {}): number {
  const id = nextId++;
  const replaced = options.key === undefined ? undefined : keys.get(options.key);
  if (replaced !== undefined) dismissToast(replaced);
  if (options.key !== undefined) keys.set(options.key, id);
  const next: Toast = { id, text, bad: options.bad ?? false, action: options.action ?? null };
  toasts.set((now) => {
    const gone = now.filter((t) => t.action === null).slice(0, Math.max(0, now.length + 1 - AT_MOST));
    return [...now.filter((t) => !gone.includes(t)), next];
  });
  const reading = 2200 + text.length * 45;
  const ms = options.ms ?? Math.max(next.bad ? 8000 : 3600, Math.min(reading, 12000));
  timers.set(id, window.setTimeout(() => dismissToast(id), ms));
  return id;
}

/** Says why something did not work. */
export function toastError(what: string, reason: unknown) {
  toast(`${what}: ${sentence(reason)}`, { bad: true });
}

export function dismissToast(id: number) {
  const timer = timers.get(id);
  if (timer !== undefined) window.clearTimeout(timer);
  timers.delete(id);
  toasts.set((now) => (now.some((t) => t.id === id) ? now.filter((t) => t.id !== id) : now));
}

/** Takes the message with this key away, on a page that says the same itself. */
export function dismissKey(key: string) {
  const id = keys.get(key);
  if (id !== undefined) dismissToast(id);
}

/** What was thrown, as text: the program throws sentences, the page throws errors. */
export function sentence(reason: unknown): string {
  return reason instanceof Error ? reason.message : String(reason);
}
