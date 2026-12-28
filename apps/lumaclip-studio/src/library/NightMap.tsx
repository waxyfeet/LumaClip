import { useMemo, useRef, useState } from "react";
import { useKeys } from "../kit/keys";
import { useStore } from "../state/store";
import { DAYS } from "../utils/evenings";
import { nightFrom, nightName, strengthOf, weeksOf, type MapStep } from "./nights";
import { goToEvening, inSight, usePlace } from "./place";
import type { Shelf } from "./shelf";

const STEPS = ["ArrowLeft", "ArrowRight", "ArrowUp", "ArrowDown", "Home", "End"];
const WEEKDAYS = [...DAYS.slice(1), DAYS[0]];

/** The evenings of the last weeks as squares: the brighter, the more clips (or screenshots). */
export function NightMap({ shelves, today }: { shelves: readonly Shelf[]; today: string }) {
  const now = useMemo(() => new Date(`${today}T12:00:00`), [today]);
  const what = usePlace((p) => (p.kind === "screenshot" ? p.kind : "clip"));
  const weeks = useMemo(() => weeksOf(shelves, now, what), [shelves, now, what]);
  const seen = useStore(inSight);
  const map = useRef<HTMLDivElement>(null);
  const [here, setHere] = useState<string | null>(null);
  const [active, setActive] = useState(false);
  const nights = weeks.flatMap((w) => w.nights).filter((n) => n !== null);
  const newest = nights.filter((n) => n.count > 0).reduce((a, n) => (n.evening > a ? n.evening : a), "");
  const stop = nights.some((n) => n.evening === here) ? here! : newest || today;

  useKeys(
    (key) => {
      if (!STEPS.includes(key)) return false;
      const to = nightFrom(weeks, stop, key as MapStep);
      setHere(to);
      map.current?.querySelector<HTMLElement>(`[data-night="${to}"]`)?.focus();
      return true;
    },
    { active }
  );

  return (
    <section>
      <h2 className="lib-part">
        Nights <span title="In the last 12 weeks">{nights.filter((n) => n.count > 0).length} with {what}s</span>
      </h2>
      <div
        ref={map}
        className="lib-nights num"
        role="grid"
        aria-label={`Nights with ${what}s`}
        onFocus={() => setActive(true)}
        onBlur={() => setActive(false)}
      >
        <div role="row">
          <span />
          {WEEKDAYS.map((day) => (
            <span key={day} role="columnheader" aria-label={day}>
              {day[0]}
            </span>
          ))}
        </div>
        {weeks.map((week, w) => (
          <div role="row" key={w}>
            <span>{week.month}</span>
            {week.nights.map((night, d) =>
              night ? (
                <button
                  key={night.evening}
                  type="button"
                  role="gridcell"
                  data-night={night.evening}
                  className={seen.has(night.evening) ? "is-seen" : undefined}
                  tabIndex={night.evening === stop ? 0 : -1}
                  aria-disabled={night.count === 0}
                  aria-label={nightName(night, now, what)}
                  title={nightName(night, now, what)}
                  style={{ "--clips": strengthOf(night.count) } as React.CSSProperties}
                  onClick={() => {
                    setHere(night.evening);
                    if (night.count > 0) goToEvening(night.evening);
                  }}
                >
                  {night.starred > 0 && <i />}
                </button>
              ) : (
                <span key={d} />
              )
            )}
          </div>
        ))}
      </div>
    </section>
  );
}
