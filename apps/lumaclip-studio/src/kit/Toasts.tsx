import { createPortal } from "react-dom";
import { useStore } from "../state/store";
import { act, dismissToast, toasts } from "../state/toasts";
import { canLeave, useView } from "../state/view";
import { Icon } from "./icons";

/** The notices at the bottom of the window, over everything and within reach always. */
export function Toasts() {
  const all = useStore(toasts);
  const free = useView(canLeave);
  return createPortal(
    <div className="toasts" role="status" aria-live="polite">
      {all.map((t) => (
        <div key={t.id} className={t.bad ? "toast bad" : "toast"}>
          {t.bad && <Icon name="warning" />}
          <span>{t.text}</span>
          {t.action && (free || !t.action.leaves) && (
            <button type="button" onClick={() => act(t)}>
              {t.action.label}
            </button>
          )}
          <button type="button" className="away" aria-label="Close" onClick={() => dismissToast(t.id)}>
            <Icon name="close" size={14} />
          </button>
        </div>
      ))}
    </div>,
    document.body
  );
}
