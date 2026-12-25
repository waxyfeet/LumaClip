import { useRef } from "react";
import { jobStage } from "../kit/controls";
import { Icon } from "../kit/icons";
import type { ClipRecord, UnreachablePlace } from "../types";
import { askWhatToCopy, toggleStar } from "./actions";
import { CopyMenu } from "./CopyMenu";
import { MoreMenu, PickedMenu } from "./MoreMenu";
import { move, place, togglePicked, type Place } from "./place";
import type { Copy } from "./useCopy";

interface CardButtonsProps {
  clip: ClipRecord;
  below: readonly ClipRecord[];
  card: string;
  copy: Copy;
  away: UnreachablePlace | null;
  menu: Place["menu"];
  picked: boolean;
  /** The mouse or the keyboard is on the card. */
  shown: boolean;
  tab: 0 | -1;
}

/** What lies over the picture of the card that one is at. */
export function CardButtons({ clip, below, card, copy, away, menu, picked, shown, tab }: CardButtonsProps) {
  const copyButton = useRef<HTMLButtonElement>(null);
  const moreButton = useRef<HTMLButtonElement>(null);
  const { phase, job } = copy;
  const busy = phase !== "idle";
  const close = () => move({ menu: null });
  const toggleMore = () => move({ current: card, menu: menu?.what === "more" ? null : { key: card, what: "more" } });
  const toggleCopy = () => {
    move({ current: card });
    if (menu?.what === "copy") close();
    else askWhatToCopy([clip], { key: card });
  };

  return (
    <>
      <button
        type="button"
        className="lib-tick"
        role="checkbox"
        aria-checked={picked}
        aria-label="Select"
        title="Select"
        tabIndex={tab}
        onClick={() => togglePicked(card)}
      >
        <Icon name="ok" size={14} />
      </button>
      {shown && (
        <button
          type="button"
          className="lib-star"
          aria-pressed={clip.starred}
          aria-label="Star"
          title={clip.starred ? "Take the star off" : "Star: it is never deleted by the storage rule"}
          tabIndex={tab}
          onClick={() => toggleStar([clip])}
        >
          <Icon name="star" solid={clip.starred} />
        </button>
      )}
      {(shown || busy) && (
        <div className="lib-over">
          {!away && (
            <button
              ref={copyButton}
              type="button"
              className={`btn job ${phase}`}
              style={{ "--fill": `${(phase === "working" ? (job?.progress ?? 0) : 0) * 100}%` } as React.CSSProperties}
              aria-haspopup="menu"
              aria-expanded={menu?.what === "copy"}
              aria-busy={phase === "working"}
              title={phase === "failed" ? (job?.error ?? undefined) : undefined}
              tabIndex={tab}
              onClick={() => (phase === "failed" ? copy.again() : phase === "working" ? undefined : toggleCopy())}
            >
              <Icon name={phase === "done" ? "ok" : phase === "failed" ? "warning" : "copy"} size={16} />
              <span>
                {phase === "working"
                  ? jobStage(job)
                  : phase === "done"
                    ? "Copied. Press Ctrl+V in Discord"
                    : phase === "failed"
                      ? "Did not work. Try again"
                      : "Copy for Discord"}
              </span>
            </button>
          )}
          {(!busy || menu?.what === "more") && (
            <button
              ref={moreButton}
              type="button"
              className="btn lib-more"
              aria-haspopup="menu"
              aria-expanded={menu?.what === "more"}
              aria-label="More"
              title="More"
              tabIndex={tab}
              onClick={toggleMore}
            >
              <Icon name="dots" size={16} />
            </button>
          )}
        </div>
      )}
      {menu?.what === "copy" && (
        <CopyMenu clips={[clip]} anchor={copyButton} at={menu.at} onClose={close} onChoose={copy.start} />
      )}
      {menu?.what === "more" &&
        (menu.at && picked && place.get().picked.size > 1 ? (
          <PickedMenu anchor={moreButton} at={menu.at} onClose={close} />
        ) : (
          <MoreMenu
            cell={{ key: clip.id, save: null, clip, below }}
            card={card}
            away={away}
            anchor={moreButton}
            at={menu.at}
            onClose={close}
          />
        ))}
    </>
  );
}
