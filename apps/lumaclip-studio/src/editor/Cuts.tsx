// The pieces that were cut out, as dark stubs in the strip that can be put back or moved
// at their edges, and the piece that is being marked.
import { useEffect, useRef } from "react";
import { Icon } from "../kit/icons";
import { useStore } from "../state/store";
import { moveCut, putBack } from "../utils/edit";
import { fineClock } from "../utils/format";
import { usePull } from "./drag";
import { useOpen } from "./open";
import { placeIn } from "./stripView";

const percent = (share: number) => `${share * 100}%`;
/** Room for "2.0 s out" and "Put back" in words, in pixels. */
const ROOM_FOR_WORDS = 76;

interface CutsProps {
  width: number;
  /** The time at a place on the screen. */
  timeOf: (x: number) => number;
}

export function Cuts({ width, timeOf }: CutsProps) {
  const { session, view, clip } = useOpen();
  const seen = useStore(view);
  const cuts = useStore(session.edit, (e) => e.options.cut_ranges);
  return cuts.map((cut, i) => {
    const [left, right] = [placeIn(seen, cut.start_ms), placeIn(seen, cut.end_ms)];
    if (right < 0 || left > 1) return null;
    const words = (right - left) * width >= ROOM_FOR_WORDS;
    const length = `${((cut.end_ms - cut.start_ms) / 1000).toFixed(1)} s`;
    return (
      <div key={i} className="ed-gone" style={{ left: percent(left), width: percent(right - left) }}>
        <CutEdge index={i} edge="start" ms={cut.start_ms} timeOf={timeOf} limit={clip.duration_ms} />
        <div>
          {words && <span className="num">{length} out</span>}
          <button
            type="button"
            aria-label={`Put back ${length}`}
            title={`Put back ${length} (from ${fineClock(cut.start_ms)})`}
            onPointerDown={(e) => e.stopPropagation()}
            onClick={() => session.change(putBack(session.now, i))}
          >
            {words ? "Put back" : <Icon name="undo" size={16} />}
          </button>
        </div>
        <CutEdge index={i} edge="end" ms={cut.end_ms} timeOf={timeOf} limit={clip.duration_ms} />
      </div>
    );
  });
}

interface EdgeProps {
  index: number;
  edge: "start" | "end";
  ms: number;
  timeOf: (x: number) => number;
  limit: number;
}

function CutEdge({ index, edge, ms, timeOf, limit }: EdgeProps) {
  const { session, player, clip } = useOpen();
  const pull = usePull(() => {
    const before = session.now;
    const at = player.at.get();
    player.pause();
    return {
      move: (_, e) => {
        const next = moveCut(before, index, edge, timeOf(e.clientX));
        const cut = next.options.cut_ranges[index];
        session.drag(next);
        // The last picture before the cut, or the first after it.
        player.seek(edge === "start" ? cut.start_ms - 500 / Math.max(1, clip.fps) : cut.end_ms);
      },
      end: (moved) => moved && session.drop(),
      cancel: () => {
        session.edit.set(before);
        player.seek(at);
      },
    };
  });
  const name = edge === "start" ? "Cut begins" : "Cut ends";
  return (
    <span
      className={`ed-edge ${edge}`}
      role="slider"
      tabIndex={0}
      aria-label={name}
      aria-valuemin={0}
      aria-valuemax={limit}
      aria-valuenow={ms}
      aria-valuetext={`${name}, ${fineClock(ms)}`}
      title={`${name}, ${fineClock(ms)}`}
      onPointerDown={pull}
      onKeyDown={(e) => {
        const dir = e.key === "ArrowLeft" ? -1 : e.key === "ArrowRight" ? 1 : 0;
        if (dir === 0) return;
        e.preventDefault();
        const by = e.shiftKey ? 1000 : 1000 / Math.max(1, clip.fps);
        session.change(moveCut(session.now, index, edge, ms + dir * by), `cut ${index} ${edge}`);
      }}
    />
  );
}

/** From where X was pressed to where the film stands, or what Shift and a drag marked. */
export function MarkedPiece() {
  const { session, player, view } = useOpen();
  const marked = useStore(session.marked);
  const piece = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!marked) return;
    const draw = () => {
      if (!piece.current) return;
      const to = marked.to ?? player.at.get();
      const inView = (ms: number) => Math.max(0, Math.min(1, placeIn(view.get(), ms)));
      const [a, b] = [inView(Math.min(marked.from, to)), inView(Math.max(marked.from, to))];
      piece.current.style.left = percent(a);
      piece.current.style.width = percent(b - a);
    };
    draw();
    const stop = [player.at.subscribe(draw), view.subscribe(draw)];
    return () => stop.forEach((s) => s());
  }, [marked, player, view]);
  return marked && <div ref={piece} className="ed-marked" />;
}
