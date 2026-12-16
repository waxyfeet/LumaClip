import { HelpCircle } from "lucide-react";
import { useEffect, useId, useRef, useState } from "react";

interface HelpTipProps {
  text: string;
  recommendation?: string;
  label?: string;
}

export function HelpTip({ text, recommendation, label }: HelpTipProps) {
  const popoverId = useId();
  const btnRef = useRef<HTMLButtonElement | null>(null);
  const popRef = useRef<HTMLDivElement | null>(null);
  const [open, setOpen] = useState(false);
  const [pos, setPos] = useState<{ top: number; left: number }>({ top: 0, left: 0 });

  const updatePosition = () => {
    const btn = btnRef.current;
    if (!btn) return;
    const rect = btn.getBoundingClientRect();
    const width = 264;
    const margin = 10;
    const left = Math.max(
      margin,
      Math.min(window.innerWidth - width - margin, rect.left + rect.width / 2 - width / 2)
    );
    const spaceBelow = window.innerHeight - rect.bottom;
    const top = spaceBelow >= 130 ? rect.bottom + 6 : Math.max(margin, rect.top - 110);
    setPos({ top, left });
  };

  useEffect(() => {
    const pop = popRef.current;
    if (!pop) return;
    const onToggle = (e: Event) => {
      const nextOpen = (e as ToggleEvent).newState === "open";
      setOpen(nextOpen);
      if (nextOpen) {
        updatePosition();
      }
    };
    pop.addEventListener("toggle", onToggle);
    return () => pop.removeEventListener("toggle", onToggle);
  }, []);

  const handleToggle = (e: React.MouseEvent<HTMLButtonElement>) => {
    e.preventDefault();
    e.stopPropagation();
    updatePosition();
    const pop = popRef.current as (HTMLDivElement & {
      showPopover?: () => void;
      hidePopover?: () => void;
    }) | null;
    if (!pop) return;
    if (typeof pop.showPopover === "function" && typeof pop.hidePopover === "function") {
      if (open) {
        pop.hidePopover();
      } else {
        pop.showPopover();
      }
    } else {
      setOpen((v) => !v);
    }
  };

  return (
    <span className="help-tip-wrap">
      <button
        ref={btnRef}
        type="button"
        className="help-tip-btn"
        aria-label={label ?? "Help"}
        aria-expanded={open}
        aria-controls={popoverId}
        onClick={handleToggle}
      >
        <HelpCircle size={13} />
      </button>
      <div
        ref={popRef}
        id={popoverId}
        role="tooltip"
        {...({ popover: "auto" } as Record<string, string>)}
        className={`help-tip-popover ${open ? "is-open" : ""}`}
        style={{ top: `${pos.top}px`, left: `${pos.left}px` }}
        onClick={(e) => e.stopPropagation()}
      >
        <div className="help-tip-text">{text}</div>
        {recommendation && (
          <div className="help-tip-rec">
            <strong>Recommended:</strong> {recommendation}
          </div>
        )}
      </div>
    </span>
  );
}
