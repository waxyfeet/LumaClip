import { useEffect, useId, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { Icon } from "./icons";
import { useKeys } from "./keys";

interface DialogProps {
  title: string;
  /** Escape, the cross, and a click beside it. */
  onClose: () => void;
  className?: string;
  /** Without it the title is only read out, for a dialog that draws its own head. */
  head?: boolean;
  children: ReactNode;
}

/**
 * A window on top of the screen. Everything below it is out of reach until it is closed,
 * except the notices at the bottom.
 */
export function Dialog({ title, onClose, className = "", head = true, children }: DialogProps) {
  const cover = useRef<HTMLDivElement>(null);
  const box = useRef<HTMLDivElement>(null);
  const name = useId();

  useEffect(() => {
    const before = document.activeElement as HTMLElement | null;
    const covered = Array.from(document.body.children).filter(
      (e): e is HTMLElement =>
        e instanceof HTMLElement && e !== cover.current && !e.inert && !e.matches(".toasts")
    );
    for (const e of covered) e.inert = true;
    const first = box.current?.querySelector<HTMLElement>("[data-autofocus]");
    (first ?? box.current)?.focus({ preventScroll: true });
    return () => {
      for (const e of covered) e.inert = false;
      before?.focus({ preventScroll: true });
    };
  }, []);

  useKeys(
    (key) => {
      if (key !== "Escape") return false;
      onClose();
      return true;
    },
    { modal: true }
  );

  return createPortal(
    <div
      ref={cover}
      className="cover"
      onPointerDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        ref={box}
        className={`dialog ${className}`}
        role="dialog"
        aria-modal="true"
        aria-labelledby={name}
        tabIndex={-1}
      >
        <header className={head ? undefined : "unseen"}>
          <h2 id={name}>{title}</h2>
          {head && (
            <button type="button" className="btn plain square" aria-label="Close" onClick={onClose}>
              <Icon name="close" />
            </button>
          )}
        </header>
        {children}
      </div>
    </div>,
    document.body
  );
}
