import { useSyncExternalStore } from "react";

/** A value that several parts of the window share, readable outside of drawing too. */
export interface Store<T> {
  get(): T;
  /** Setting the value it already has tells nobody. */
  set(next: T | ((now: T) => T)): void;
  subscribe(onChange: () => void): () => void;
}

export function createStore<T>(initial: T): Store<T> {
  let value = initial;
  const listeners = new Set<() => void>();
  return {
    get: () => value,
    set(next) {
      const to = typeof next === "function" ? (next as (now: T) => T)(value) : next;
      if (Object.is(to, value)) return;
      value = to;
      for (const tell of [...listeners]) tell();
    },
    subscribe(onChange) {
      listeners.add(onChange);
      return () => listeners.delete(onChange);
    },
  };
}

/**
 * Reads a store while drawing. With `select` the component is drawn again only when that
 * part changes; it has to give back a part of the value, not something new each time.
 */
export function useStore<T>(store: Store<T>): T;
export function useStore<T, S>(store: Store<T>, select: (value: T) => S): S;
export function useStore<T, S>(store: Store<T>, select?: (value: T) => S): T | S {
  return useSyncExternalStore(store.subscribe, () =>
    select ? select(store.get()) : store.get()
  );
}
