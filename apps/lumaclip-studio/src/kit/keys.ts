// The keyboard. Screens, menus and dialogs lie on top of each other; a key goes to the
// topmost one first, and nothing below a dialog hears it.
import { useEffect, useRef } from "react";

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

function dispatch(e: KeyboardEvent) {
  if (e.defaultPrevented || e.isComposing) return;
  const typing = isTyping(e.target);
  if ((e.key === " " || e.key === "Enter") && worksByItself(e.target)) return;
  const key = keyText(e);
  for (const layer of [...layers].reverse()) {
    if ((!typing || layer.whileTyping || key === "Escape") && layer.handler.current(key, e)) {
      e.preventDefault();
      return;
    }
    if (layer.modal) return;
  }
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
    if (layers.length === 0) window.addEventListener("keydown", dispatch);
    const layer: Layer = { handler: latest, modal, whileTyping };
    layers.push(layer);
    return () => {
      layers.splice(layers.indexOf(layer), 1);
      if (layers.length === 0) window.removeEventListener("keydown", dispatch);
    };
  }, [modal, whileTyping, active]);
}

/** A key from the settings as it is shown on a key cap: "Alt F10". */
export const keyCap = (hotkey: string): string => hotkey.replaceAll("+", " ");
