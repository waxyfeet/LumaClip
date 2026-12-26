// The keyboard. Screens, menus and dialogs lie on top of each other; a key goes to the
// topmost one first, and nothing below a dialog hears it.
import { useCallback, useEffect, useRef, type FocusEvent } from "react";

/** Gets a key as text ("Ctrl+Z", "Delete", "?", "Space"). True: it was for this one. */
export type KeyHandler = (key: string, event: KeyboardEvent) => boolean | void;

interface Layer {
  handler: { current: KeyHandler };
  modal: boolean;
  whileTyping: boolean;
}

const layers: Layer[] = [];

const isTyping = (target: EventTarget | null) =>
  target instanceof HTMLElement &&
  (target.isContentEditable ||
    target instanceof HTMLTextAreaElement ||
    (target instanceof HTMLInputElement &&
      !["button", "checkbox", "radio", "range"].includes(target.type)));

/** Space and Enter belong to the button or link that has the focus. */
const worksByItself = (target: EventTarget | null) =>
  target instanceof HTMLElement &&
  target.closest("button, a[href], select, summary, [role=slider]") !== null;

/** "Ctrl+Shift+Z", "Shift+Delete", "?" (whatever it takes to type it), "Space". */
export function keyText(e: KeyboardEvent): string {
  const name = e.key === " " ? "Space" : e.key.length === 1 ? e.key.toUpperCase() : e.key;
  const isLetter = /^[A-Z]$/.test(name);
  return [
    (e.ctrlKey || e.metaKey) && "Ctrl",
    e.altKey && "Alt",
    e.shiftKey && (isLetter || name.length > 1) && "Shift",
    name,
  ]
    .filter(Boolean)
    .join("+");
}

/** What the browser under the window would do: reload the page, print it, search in it. */
const BROWSER_KEYS = new Set([
  "F3",
  "F5",
  "F7",
  "Ctrl+F",
  "Ctrl+F5",
  "Ctrl+G",
  "Ctrl+J",
  "Ctrl+P",
  "Ctrl+R",
  "Ctrl+S",
  "Ctrl+Shift+R",
  "Shift+F5",
  "Ctrl+U",
  "Alt+ArrowLeft",
  "Alt+ArrowRight",
]);

function dispatch(e: KeyboardEvent) {
  if (e.defaultPrevented || e.isComposing) return;
  if (BROWSER_KEYS.has(keyText(e))) e.preventDefault();
  const typing = isTyping(e.target);
  if ((e.key === " " || e.key === "Enter") && worksByItself(e.target)) {
    // Held down, Enter would press it again and again, or what has the keyboard after it.
    if (e.key === "Enter" && e.repeat) e.preventDefault();
    return;
  }
  const key = keyText(e);
  for (const layer of [...layers].reverse()) {
    if ((!typing || layer.whileTyping || key === "Escape") && layer.handler.current(key, e)) {
      e.preventDefault();
      return;
    }
    if (layer.modal) return;
  }
}

/** Starts hearing keys; the function it gives stops it. Once, for the whole window. */
export function startKeys(): () => void {
  // A reload would throw away what is being edited; the menu of the browser offers one.
  const noBrowserMenu = (e: MouseEvent) => {
    if (!isTyping(e.target)) e.preventDefault();
  };
  window.addEventListener("keydown", dispatch);
  window.addEventListener("contextmenu", noBrowserMenu);
  return () => {
    window.removeEventListener("keydown", dispatch);
    window.removeEventListener("contextmenu", noBrowserMenu);
  };
}

/**
 * Hears keys while the component is on screen. While the user types into a field only
 * Escape is passed on, unless `whileTyping` is set. `modal`: nothing below hears any key.
 */
export function useKeys(
  handler: KeyHandler,
  { modal = false, whileTyping = false, active = true } = {}
) {
  const latest = useRef(handler);
  latest.current = handler;
  useEffect(() => {
    if (!active) return;
    const layer: Layer = { handler: latest, modal, whileTyping };
    layers.push(layer);
    return () => {
      layers.splice(layers.indexOf(layer), 1);
    };
  }, [modal, whileTyping, active]);
}

/**
 * A button that was clicked with the mouse does not keep the keyboard, so that Space is a key
 * of the screen (play, full size) and does not press it once more. Whoever goes there with
 * Tab keeps the focus. For `onFocus` of what is around the buttons.
 */
export function useFreeKeyboard() {
  const byMouse = useRef(false);
  useEffect(() => {
    const stop = new AbortController();
    const on = { capture: true, signal: stop.signal };
    window.addEventListener("pointerdown", () => (byMouse.current = true), on);
    window.addEventListener("keydown", () => (byMouse.current = false), on);
    return () => stop.abort();
  }, []);
  return useCallback((e: FocusEvent<HTMLElement>) => {
    // Menus and dialogs are drawn elsewhere and need it.
    if (byMouse.current && e.target instanceof HTMLButtonElement && e.currentTarget.contains(e.target)) {
      e.target.blur();
    }
  }, []);
}

/** A key from the settings as it is shown on a key cap: "Alt F10". */
export const keyCap = (hotkey: string): string => hotkey.replaceAll("+", " ");
