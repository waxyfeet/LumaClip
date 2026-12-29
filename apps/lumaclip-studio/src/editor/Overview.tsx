// The thin bar for the whole clip: what is kept is lit, the outlined window is the part
// that the strip below shows. It can be pulled along.
import { useEffect, useRef } from "react";
import { Icon } from "../kit/icons";
import { useStore } from "../state/store";
import type { HighlightMarker } from "../types";
import { keptPieces } from "../utils/edit";
import { clock, fineClock } from "../utils/format";
import { usePull } from "./drag";
import { useOpen } from "./open";
import { moveView } from "./stripView";

const percent = (share: number) => `${share * 100}%`;

export function Overview() {
  const { clip, player, view } = useOpen();
  const seen = useStore(view);
  const bar = useRef<HTMLDivElement>(null);
  const isZoomed = seen.from > 0 || seen.to < clip.duration_ms;
  const resetZoom = () => view.set({ from: 0, to: clip.duration_ms });
  return (
    <div className="ed-whole num">
      <span>0:00</span>
      <div
        className="ed-bar"
        ref={bar}
        title={isZoomed ? "Double-click to show all of the clip" : undefined}
        onDoubleClick={resetZoom}
      >
        <Kept />
        <Window bar={bar} />
        <PlayPoint />
        {clip.markers.map((m) =>
          m.kind === "stitch_join" ? (
            <button
              key={m.id}
              type="button"
              className="ed-dot join"
              style={{ left: percent(m.timestamp_ms / clip.duration_ms) }}
              aria-label={`${markName(m)}, ${fineClock(m.timestamp_ms)}`}
              title={`${markName(m)}, ${fineClock(m.timestamp_ms)}`}
              onClick={() => player.seek(m.timestamp_ms)}
            >
              <i aria-hidden="true" />
            </button>
          ) : (
            <button
              key={m.id}
              type="button"
              className="ed-dot"
              style={{ left: percent(m.timestamp_ms / clip.duration_ms) }}
              aria-label={`${markName(m)}, ${fineClock(m.timestamp_ms)}`}
              title={`${markName(m)}, ${fineClock(m.timestamp_ms)}`}
              onClick={() => player.seek(m.timestamp_ms)}
            >
              <Icon name="mark" size={12} />
            </button>
          )
        )}
      </div>
      <span>{clock(clip.duration_ms)}</span>
      {isZoomed && (
        <button type="button" className="ed-reset-zoom" onClick={resetZoom}>
          Reset zoom
        </button>
      )}
    </div>
  );
}

export const markName = (m: HighlightMarker): string => {
  if (m.kind === "stitch_join") return m.label?.trim() || "Clip join";
  return m.kind === "manual_pin" ? "Your mark" : "A loud moment";
};

function Kept() {
  const { clip, session } = useOpen();
  const edit = useStore(session.edit);
  return keptPieces(edit).map(([from, to]) => (
    <i
      key={from}
      style={{ left: percent(from / clip.duration_ms), width: percent((to - from) / clip.duration_ms) }}
    />
  ));
}

function PlayPoint() {
  const { clip, player } = useOpen();
  const point = useRef<HTMLElement>(null);
  useEffect(() => {
    const move = () => {
      if (point.current) point.current.style.left = percent(player.at.get() / clip.duration_ms);
    };
    move();
    return player.at.subscribe(move);
  }, [clip, player]);
  return <b ref={point} />;
}

/** The part in the strip. Nothing to pull when that is all of it. */
function Window({ bar }: { bar: React.RefObject<HTMLDivElement | null> }) {
  const { clip, view } = useOpen();
  const seen = useStore(view);
  const whole = clip.duration_ms;
  const pull = usePull((e) => {
    const width = bar.current?.clientWidth ?? 0;
    if (width === 0) return null;
    const before = view.get();
    // Beside the window: it comes here first.
    const box = e.currentTarget.getBoundingClientRect();
    const place = ((e.clientX - box.left) / box.width) * whole;
    const inside = place >= before.from && place <= before.to;
    const start = inside ? before : moveView(before, place - (before.to - before.from) / 2, whole);
    view.set(start);
    return {
      move: (x) => view.set(moveView(start, start.from + (x / width) * whole, whole)),
      end: () => undefined,
      cancel: () => view.set(before),
    };
  });
  if (seen.from === 0 && seen.to === whole) return null;
  const step = (seen.to - seen.from) / 10;
  return (
    <div className="ed-window" onPointerDown={pull}>
      <u
        role="slider"
        tabIndex={0}
        aria-label="Part of the clip that is shown below"
        aria-valuemin={0}
        aria-valuemax={whole}
        aria-valuenow={seen.from}
        aria-valuetext={`${clock(seen.from)} to ${clock(seen.to)}`}
        title="The part shown below. Drag it along"
        style={{ left: percent(seen.from / whole), width: percent((seen.to - seen.from) / whole) }}
        onKeyDown={(e) => {
          const by = e.key === "ArrowLeft" ? -step : e.key === "ArrowRight" ? step : 0;
          if (by === 0) return;
          e.preventDefault();
          view.set(moveView(seen, seen.from + by, whole));
        }}
      />
    </div>
  );
}
