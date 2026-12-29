// What is kept: the bright frame in the strip with a handle at each end, the dark on both
// sides, and the times below. The handles are sliders for the keyboard, too.
import { useRef } from "react";
import { useStore } from "../state/store";
import type { ClipEdit } from "../types";
import { keptMs, lastFrame, moveEnd, moveStart, slide } from "../utils/edit";
import { fineClock } from "../utils/format";
import { usePull } from "./drag";
import { useOpen } from "./open";
import { placeIn, revealView, timeAt } from "./stripView";

const percent = (share: number) => `${share * 100}%`;
const inside = (share: number) => Math.max(0, Math.min(1, share));

export function KeptFrame({ width }: { width: number }) {
  const { session, view, player, clip } = useOpen();
  const seen = useStore(view);
  const from = useStore(session.edit, (e) => e.start_ms);
  const to = useStore(session.edit, (e) => e.end_ms);
  const [left, right] = [placeIn(seen, from), placeIn(seen, to)];
  const offLeft = left < -0.001;
  const offRight = right > 1.001;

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
        className={`ed-kept${offLeft ? " off-left" : ""}${offRight ? " off-right" : ""}`}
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
  const handleRef = useRef<HTMLDivElement>(null);
  const isStart = edge === "start";
  const isOffscreen = place < -0.001 || place > 1.001;
  const name = isStart ? "Start" : "End";
  const moved = (edit: ClipEdit, to: number) =>
    isStart ? moveStart(edit, to) : moveEnd(edit, to, clip.duration_ms);
  /** The picture at the cut: the first that is kept, or the last. */
  const show = (edit: ClipEdit) => player.seek(isStart ? edit.start_ms : lastFrame(edit, clip.fps));
  const reveal = (targetMs = ms) => {
    const strip = handleRef.current?.closest(".ed-strip") ?? null;
    view.set(revealView(view.get(), targetMs, edge, clip.duration_ms));
    requestAnimationFrame(() => {
      (strip ?? document).querySelector<HTMLElement>(`.ed-handle[data-handle="${edge}"]`)?.focus();
    });
  };

  const pull = usePull((e) => {
    if (width === 0) return null;
    const before = session.now;
    const at = player.at.get();
    const seen = view.get();
    if (isOffscreen) {
      const strip = e.currentTarget.closest(".ed-strip")?.getBoundingClientRect();
      if (!strip || strip.width === 0) return null;
      const targetAtStart = isStart ? before.start_ms : before.end_ms;
      let didMove = false;
      return {
        move: (_, m) => {
          didMove = true;
          player.pause();
          const targetMs = timeAt(seen, (m.clientX - strip.left) / strip.width);
          const next = moved(before, targetMs);
          session.drag(next);
          show(next);
        },
        end: (wasMoved) => {
          if (wasMoved) session.drop();
          else reveal(targetAtStart);
        },
        cancel: () => {
          if (didMove) {
            session.edit.set(before);
            player.seek(at);
          }
        },
      };
    }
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

  // One DOM element stays mounted for both states so dragging an off-screen pill into view
  // never unmounts it or cancels pointer capture mid-drag.
  const label = isOffscreen
    ? `${name} is off screen at ${fineClock(ms)}. Click to show, or drag inward to trim`
    : name;
  const title = isOffscreen
    ? label
    : `${name}, ${fineClock(ms)}. Drag it, or press ${isStart ? "I" : "O"} to put it where the film stands`;

  return (
    <div
      ref={handleRef}
      data-handle={edge}
      className={isOffscreen ? `ed-handle offscreen ${edge}` : `ed-handle ${edge}`}
      style={{ left: isOffscreen ? (isStart ? "0%" : "100%") : percent(place) }}
      role={isOffscreen ? "button" : "slider"}
      tabIndex={0}
      aria-label={label}
      aria-valuemin={isOffscreen ? undefined : 0}
      aria-valuemax={isOffscreen ? undefined : clip.duration_ms}
      aria-valuenow={isOffscreen ? undefined : ms}
      aria-valuetext={isOffscreen ? undefined : `${name}, ${fineClock(ms)}`}
      title={title}
      onPointerDown={pull}
      onKeyDown={(e) => {
        if (isOffscreen) {
          if (e.key === "Enter" || e.key === " ") {
            e.preventDefault();
            reveal();
          }
          return;
        }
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
    >
      {isOffscreen ? (isStart ? "‹" : "›") : null}
    </div>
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
  const rawLeft = placeIn(seen, from);
  const rawRight = placeIn(seen, to);
  const offLeft = rawLeft < -0.001;
  const offRight = rawRight > 1.001;
  const [left, right] = [inside(rawLeft), inside(rawRight)];
  return (
    <div className="ed-times num">
      <span className={offLeft ? "start off" : "start"} style={{ left: percent(left) }}>
        {offLeft ? `‹ ${fineClock(from)}` : fineClock(from)}
      </span>
      {right - left > 0.2 && (
        <b style={{ left: percent((left + right) / 2) }}>Kept {plays}</b>
      )}
      <span className={offRight ? "end off" : "end"} style={{ left: percent(right) }}>
        {offRight ? `${fineClock(to)} ›` : fineClock(to)}
      </span>
    </div>
  );
}
