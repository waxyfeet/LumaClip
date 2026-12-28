import { memo, useRef, useState } from "react";
import { useKeys } from "../kit/keys";
import { smallScreenshot, useLibrary } from "../state/library";
import { openShot } from "../state/view";
import type { Screenshot } from "../types";
import { ownName, playedAt } from "../utils/clips";
import { cropView } from "../utils/crop";
import { timeOfDay } from "../utils/evenings";
import { count } from "../utils/format";
import { leaveShots, move, place, usePlace } from "./place";

/** So many of them stand in the width of one card, as long as there are cards. */
const PER_CARD = 2;

interface ShotsProps {
  evening: string;
  shots: readonly Screenshot[];
  /** How many cards stand next to each other. */
  columns: number;
}

/**
 * The screenshots of an evening: one row, and all of them after a click. When only screenshots
 * are shown, all of them at once and as large as cards. Tab stops here once.
 */
export const Shots = memo(function Shots({ evening, shots, columns }: ShotsProps) {
  const list = useRef<HTMLUListElement>(null);
  const [active, setActive] = useState(false);
  /** The button that Tab comes to. */
  const [stop, setStop] = useState(0);
  const all = usePlace((p) => p.allShots.has(evening));
  const alone = usePlace((p) => p.kind === "screenshot");
  const room = alone ? columns : columns * PER_CARD;
  const isMore = !alone && shots.length > room;
  const shown = isMore && !all ? shots.slice(0, room - 1) : shots;
  const buttons = shown.length + (isMore ? 1 : 0);
  const tabIndex = (i: number) => (i === Math.min(stop, buttons - 1) ? 0 : -1);

  useKeys(
    (key) => {
      const by = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -room, ArrowDown: room }[key];
      const there = [...(list.current?.querySelectorAll("button") ?? [])];
      const at = there.indexOf(document.activeElement as HTMLButtonElement);
      // The one that had the keyboard can be gone: then the keys are for the page again.
      if (!by || at < 0) return false;
      const to = at + by;
      // The last row can be shorter than the one above it.
      const next = there[to] ?? (by === room && to - (to % room) < there.length ? there[there.length - 1] : null);
      if (next) next.focus();
      else if (Math.abs(by) !== room) return true;
      else if (alone) goOn(list.current!, by > 0, at % room, room);
      else leaveShots(evening, by > 0, Math.floor((at % room) / PER_CARD));
      return true;
    },
    { active }
  );
  const showAll = () => {
    const allShots = new Set(place.get().allShots);
    if (!allShots.delete(evening)) allShots.add(evening);
    move({ allShots });
  };
  return (
    <ul
      ref={list}
      className={alone ? "lib-shots is-alone" : "lib-shots"}
      aria-label="Screenshots"
      onFocus={(e) => {
        setActive(true);
        setStop([...e.currentTarget.querySelectorAll("button")].indexOf(e.target as unknown as HTMLButtonElement));
      }}
      onBlur={() => setActive(false)}
    >
      {shown.map((shot, i) => (
        <li key={shot.id}>
          <Small shot={shot} tabIndex={tabIndex(i)} />
        </li>
      ))}
      {isMore && (
        <li>
          <button type="button" className="lib-shot" tabIndex={tabIndex(buttons - 1)} aria-expanded={all} onClick={showAll}>
            {all ? "Show fewer" : `Show all ${shots.length}`}
          </button>
        </li>
      )}
    </ul>
  );
});

/** From the screenshots of one evening to those of the next, above or below, in the same column. */
function goOn(list: HTMLElement, down: boolean, column: number, columns: number) {
  const all = [...document.querySelectorAll(".lib-shots")];
  const there = all[all.indexOf(list) + (down ? 1 : -1)]?.querySelectorAll("button") ?? [];
  const row = down ? 0 : Math.floor((there.length - 1) / columns) * columns;
  there[Math.min(row + column, there.length - 1)]?.focus();
}

function Small({ shot, tabIndex }: { shot: Screenshot; tabIndex: number }) {
  const address = useLibrary((l) => smallScreenshot(shot.id, l));
  const [failed, setFailed] = useState(false);
  const name = [ownName(shot), shot.game_name, timeOfDay(playedAt(shot))].filter(Boolean).join(", ");
  return (
    <button
      type="button"
      className="lib-shot"
      data-shot={shot.id}
      tabIndex={tabIndex}
      aria-label={name}
      title={name}
      onClick={() => openShot(shot.id)}
    >
      {address && !failed ? (
        <img
          src={address}
          alt=""
          loading="lazy"
          decoding="async"
          draggable={false}
          style={cropView(shot)}
          onError={() => setFailed(true)}
        />
      ) : (
        timeOfDay(playedAt(shot))
      )}
    </button>
  );
}
