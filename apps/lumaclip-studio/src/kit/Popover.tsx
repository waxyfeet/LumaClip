import { useEffect, useLayoutEffect, useRef, useState, type ReactNode, type RefObject } from "react";
import { createPortal } from "react-dom";
import { Icon, type IconName } from "./icons";
import { keyCap, useKeys } from "./keys";

const GAP = 6;
const EDGE = 10;

interface PopoverProps {
  /** What it belongs to: it opens under it (over it, when there is no room). */
  anchor: RefObject<HTMLElement | null>;
  /** Where the right mouse button was pressed: it opens there instead. */
  at?: { x: number; y: number };
  onClose: () => void;
  /** Which edges stand above each other. */
  align?: "left" | "right";
  className?: string;
  role?: string;
  label?: string;
  children: ReactNode;
}

/**
 * A small panel next to a button, always whole inside the window. A click elsewhere and
 * Escape close it; the button gets the keyboard back.
 */
export function Popover({
  anchor,
  at: mouse,
  onClose,
  align = "left",
  className = "",
  role = "dialog",
  label,
  children,
}: PopoverProps) {
  const box = useRef<HTMLDivElement>(null);
  const [at, setAt] = useState<{ left: number; top: number; maxHeight: number } | null>(null);

  useLayoutEffect(() => {
    const place = () => {
      if (!box.current || !anchor.current) return;
      const a = mouse ? new DOMRect(mouse.x, mouse.y - GAP) : anchor.current.getBoundingClientRect();
      const { offsetWidth: w, scrollHeight: h } = box.current;
      const below = window.innerHeight - a.bottom - GAP - EDGE;
      const above = a.top - GAP - EDGE;
      const under = h <= below || below >= above;
      const wanted = align === "left" ? a.left : a.right - w;
      setAt({
        left: Math.max(EDGE, Math.min(wanted, window.innerWidth - w - EDGE)),
        top: under ? a.bottom + GAP : Math.max(EDGE, a.top - GAP - Math.min(h, above)),
        maxHeight: under ? below : above,
      });
    };
    place();
    const size = new ResizeObserver(place);
    if (box.current) size.observe(box.current);
    window.addEventListener("resize", place);
    // Its button moves away under it when the list around it is scrolled.
    window.addEventListener("scroll", place, true);
    return () => {
      size.disconnect();
      window.removeEventListener("resize", place);
      window.removeEventListener("scroll", place, true);
    };
  }, [anchor, align, mouse]);

  const close = useRef(onClose);
  close.current = onClose;
  useEffect(() => {
    const button = anchor.current;
    const elsewhere = (e: PointerEvent) => {
      const target = e.target as Element;
      if (box.current?.contains(target) || button?.contains(target)) return;
      // A menu that was opened from in here lies on top of this one, and later in the page.
      const above = target.closest(".popover");
      if (above && box.current && box.current.compareDocumentPosition(above) & Node.DOCUMENT_POSITION_FOLLOWING) return;
      close.current();
    };
    window.addEventListener("pointerdown", elsewhere, true);
    return () => {
      window.removeEventListener("pointerdown", elsewhere, true);
      // Only when the keyboard was in here, or went nowhere with it.
      if (document.activeElement === document.body) button?.focus();
    };
  }, [anchor]);

  useKeys(
    (key) => {
      if (key !== "Escape") return false;
      onClose();
      anchor.current?.focus();
      return true;
    },
    // The list below a menu would do something with its own cards for a key.
    { modal: role === "menu" }
  );

  return createPortal(
    <div
      ref={box}
      className={`popover ${className}`}
      role={role}
      aria-label={label}
      // Unseen until it has its place. Not `visibility`: what is hidden cannot take the keyboard.
      style={at ?? { opacity: 0, left: 0, top: 0 }}
    >
      {children}
    </div>,
    document.body
  );
}

export interface MenuItem {
  label: string;
  /** A second line or a result: "720p, 60 fps, good". */
  note?: string;
  icon?: IconName;
  /** "Ctrl C", "Del": the key that does the same. It works while the menu is open, too. */
  keys?: string;
  checked?: boolean;
  disabled?: boolean;
  run: () => void;
}

interface MenuProps {
  anchor: RefObject<HTMLElement | null>;
  at?: { x: number; y: number };
  onClose: () => void;
  align?: "left" | "right";
  label: string;
  /** `null` draws a line between groups. */
  items: (MenuItem | null)[];
  /** Under the choices, in small letters. */
  foot?: ReactNode;
}

/** A menu: arrow keys, Home and End move in it, Enter chooses. */
export function Menu({ anchor, at, onClose, align, label, items, foot }: MenuProps) {
  const list = useRef<HTMLDivElement>(null);
  const choices = () =>
    Array.from(list.current?.querySelectorAll<HTMLButtonElement>("button:not(:disabled)") ?? []);
  const ready = useRef(false);
  useEffect(() => {
    if (ready.current) return;
    ready.current = true;
    const chosen = list.current?.querySelector<HTMLButtonElement>("[aria-checked=true]:not(:disabled)");
    (chosen ?? choices()[0])?.focus({ preventScroll: true });
  });

  const choose = (item: MenuItem) => {
    onClose();
    anchor.current?.focus();
    item.run();
  };
  useKeys((key, e) => {
    const cap = keyCap(key).replace("Delete", "Del");
    const shown = items.find((item) => item?.keys === cap && !item.disabled);
    // Held down since before the menu was there, it was not meant for it.
    if (shown && !e.repeat) return choose(shown), true;
    const all = choices();
    const at = all.indexOf(document.activeElement as HTMLButtonElement);
    const to =
      key === "ArrowDown"
        ? (at + 1) % all.length
        : key === "ArrowUp"
          ? (at <= 0 ? all.length : at) - 1
          : key === "Home"
            ? 0
            : key === "End"
              ? all.length - 1
              : -1;
    if (to < 0) return key === "Tab" ? (onClose(), false) : false;
    all[to]?.focus();
    return true;
  });

  // The names stand below each other, whether there is an icon before them or not.
  const withIcons = items.some((item) => item?.icon || item?.checked);
  return (
    <Popover anchor={anchor} at={at} onClose={onClose} align={align} className="menu" role="menu" label={label}>
      <div ref={list}>
        {items.map((item, i) =>
          item === null ? (
            <hr key={i} />
          ) : (
            <button
              key={item.label}
              type="button"
              role={item.checked === undefined ? "menuitem" : "menuitemradio"}
              aria-checked={item.checked}
              disabled={item.disabled}
              onClick={() => choose(item)}
            >
              {item.icon ? <Icon name={item.icon} /> : item.checked ? <Icon name="ok" /> : withIcons && <i />}
              <span>
                {item.label}
                {item.note && <small>{item.note}</small>}
              </span>
              {item.keys && <kbd>{item.keys}</kbd>}
            </button>
          )
        )}
        {foot && <div className="foot">{foot}</div>}
      </div>
    </Popover>
  );
}
