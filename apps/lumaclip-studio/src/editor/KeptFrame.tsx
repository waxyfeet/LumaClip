// What is kept: the bright frame in the strip with a handle at each end, the dark on both
// sides, and the times below. The handles are sliders for the keyboard, too.
import { useStore } from "../state/store";
import type { ClipEdit } from "../types";
import { keptMs, lastFrame, moveEnd, moveStart, slide } from "../utils/edit";
import { fineClock } from "../utils/format";
import { usePull } from "./drag";
import { useOpen } from "./open";
import { placeIn } from "./stripView";

const percent = (share: number) => `${share * 100}%`;
const inside = (share: number) => Math.max(0, Math.min(1, share));

export function KeptFrame({ width }: { width: number }) {
  const { session, view, player, clip } = useOpen();
  const seen = useStore(view);
  const from = useStore(session.edit, (e) => e.start_ms);
  const to = useStore(session.edit, (e) => e.end_ms);
  const [left, right] = [placeIn(seen, from), placeIn(seen, to)];

  const along = usePull(() => {
    if (width === 0) return null;
    const before = session.now;
    const at = player.at.get();
    const perPx = (seen.to - seen.from) / width;
    player.pause();
    return {
      move: (x) => {
        const next = slide(before, x * perPx, clip.duration_ms);
        session.drag(next);
        // The same place of what is kept.
        player.seek(at + next.start_ms - before.start_ms);
      },
      end: (moved) => moved && session.drop(),
      cancel: () => {
        session.edit.set(before);
        player.seek(at);
      },
    };
  });

  return (
    <>
      <div className="ed-shade" style={{ left: 0, width: percent(inside(left)) }} />
      <div className="ed-shade" style={{ left: percent(inside(right)), right: 0 }} />
      <div
        className="ed-kept"
        style={{ left: percent(inside(left)), width: percent(Math.max(0, inside(right) - inside(left))) }}
      >
        <div className="ed-along" title="Drag it along: another part of the same length" onPointerDown={along} />
      </div>
      <Handle edge="start" ms={from} place={left} width={width} />
      <Handle edge="end" ms={to} place={right} width={width} />
    </>
  );
}

interface HandleProps {
  edge: "start" | "end";
  ms: number;
  place: number;
  width: number;
}

function Handle({ edge, ms, place, width }: HandleProps) {
  const { session, player, view, clip } = useOpen();
  const isStart = edge === "start";
  const moved = (edit: ClipEdit, to: number) =>
    isStart ? moveStart(edit, to) : moveEnd(edit, to, clip.duration_ms);
  /** The picture at the cut: the first that is kept, or the last. */
  const show = (edit: ClipEdit) => player.seek(isStart ? edit.start_ms : lastFrame(edit, clip.fps));

  const pull = usePull(() => {
    if (width === 0) return null;
    const before = session.now;
    const at = player.at.get();
    const seen = view.get();
    const perPx = (seen.to - seen.from) / width;
    player.pause();
    show(before);
    return {
      move: (x) => {
        const next = moved(before, ms + x * perPx);
        session.drag(next);
        show(next);
      },
      end: (wasMoved) => wasMoved && session.drop(),
      cancel: () => {
        session.edit.set(before);
        player.seek(at);
      },
    };
  });
  if (place < -0.001 || place > 1.001) return null;
  const name = isStart ? "Start" : "End";
  return (
    <div
      className={`ed-handle ${edge}`}
      style={{ left: percent(place) }}
      role="slider"
      tabIndex={0}
      aria-label={name}
      aria-valuemin={0}
      aria-valuemax={clip.duration_ms}
      aria-valuenow={ms}
      aria-valuetext={`${name}, ${fineClock(ms)}`}
      title={`${name}, ${fineClock(ms)}. Drag it, or press ${isStart ? "I" : "O"} to put it where the film stands`}
      onPointerDown={pull}
      onKeyDown={(e) => {
        const dir = e.key === "ArrowLeft" ? -1 : e.key === "ArrowRight" ? 1 : 0;
        let to: number;
        if (dir !== 0) to = e.shiftKey ? ms + dir * 1000 : ms + dir * oneFrame(clip.fps);
        else if (e.key === "Home") to = 0;
        else if (e.key === "End") to = clip.duration_ms;
        else if (e.key === " ") return e.preventDefault(), player.toggle();
        else return;
        e.preventDefault();
        player.pause();
        const next = moved(session.now, to);
        session.change(next, `handle ${edge}`);
        show(next);
      }}
    />
  );
}

const oneFrame = (fps: number) => 1000 / Math.max(1, fps);

/** "1:43.2", "Kept 0:14.2", "1:59.4": under the strip, never cut off at its ends. */
export function Times() {
  const { session, view } = useOpen();
  const seen = useStore(view);
  const from = useStore(session.edit, (e) => e.start_ms);
  const to = useStore(session.edit, (e) => e.end_ms);
  const plays = useStore(session.edit, (e) => fineClock(keptMs(e)));
  const [left, right] = [inside(placeIn(seen, from)), inside(placeIn(seen, to))];
  return (
    <div className="ed-times num">
      <span className="start" style={{ left: percent(left) }}>
        {fineClock(from)}
      </span>
      {right - left > 0.2 && (
        <b style={{ left: percent((left + right) / 2) }}>Kept {plays}</b>
      )}
      <span className="end" style={{ left: percent(right) }}>
        {fineClock(to)}
      </span>
    </div>
  );
}
