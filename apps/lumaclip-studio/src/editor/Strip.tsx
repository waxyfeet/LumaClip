// The strip: light, film and sound of what is kept and a little around it, with the two
// handles, the pieces that were cut out, and the place where the film stands.
import { useCallback, useEffect, useRef, useState } from "react";
import { useKeys } from "../kit/keys";
import { useStore } from "../state/store";
import { endAt, startAt } from "../utils/edit";
import { fineClock } from "../utils/format";
import { nitsAt } from "../utils/light";
import { Cuts, MarkedPiece } from "./Cuts";
import { usePull } from "./drag";
import { KeptFrame } from "./KeptFrame";
import { FilmLane, LightLane, SoundLane } from "./Lanes";
import { useStripPictures, type Material } from "./material";
import { useOpen } from "./open";
import { markName } from "./Overview";
import { panViewByWheel, placeIn, timeAt, zoomView, type StripView } from "./stripView";

const WHEEL_STEP = 1.2;

export function Strip({ material }: { material: Material }) {
  const { clip, session, player, view, friends } = useOpen();
  const seen = useStore(view);
  const folded = useStore(friends);
  const tracks = useStore(session.edit, (e) => e.tracks);
  const pictures = useStripPictures(clip, material.pictures, seen);
  const box = useRef<HTMLDivElement>(null);
  const width = useWidth(box);
  const timeOf = useCallback(
    (x: number) => {
      const r = box.current?.getBoundingClientRect();
      return r ? timeAt(view.get(), (x - r.left) / r.width) : 0;
    },
    [view]
  );
  useStripKeys();

  // A click or a drag moves the film; with Shift it marks a piece to be cut out.
  const pull = usePull((e) => {
    const from = timeOf(e.clientX);
    if (e.shiftKey) {
      const before = session.marked.get();
      player.pause();
      return {
        move: (_, m) => {
          const to = Math.round(timeOf(m.clientX));
          session.marked.set({ from: Math.round(from), to });
          player.seek(to);
        },
        end: () => undefined,
        cancel: () => session.marked.set(before),
      };
    }
    player.seek(from);
    return {
      move: (_, m) => player.seek(timeOf(m.clientX)),
      end: () => undefined,
      cancel: () => undefined,
    };
  });

  useEffect(() => {
    const el = box.current;
    if (!el) return;
    // Not through React: its wheel events cannot be kept from scrolling the page.
    const wheel = (e: WheelEvent) => {
      e.preventDefault();
      if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY)) {
        const delta = Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY;
        view.set(panViewByWheel(view.get(), delta, box.current?.clientWidth || width, clip.duration_ms));
      } else {
        const by = e.deltaY > 0 ? WHEEL_STEP : 1 / WHEEL_STEP;
        view.set(zoomView(view.get(), by, timeOf(e.clientX), clip.duration_ms));
      }
    };
    el.addEventListener("wheel", wheel, { passive: false });
    return () => el.removeEventListener("wheel", wheel);
  }, [clip, view, timeOf, width]);

  return (
    <div className={clip.is_hdr ? "ed-strip hdr" : "ed-strip"} ref={box} onPointerDown={pull}>
      {clip.is_hdr && <LightLane clip={clip} view={seen} folded={folded} />}
      <FilmLane clip={clip} view={seen} pictures={pictures} width={width} />
      <SoundLane clip={clip} view={seen} lanes={material.lanes} tracks={tracks} width={width} />
      <KeptFrame width={width} />
      <Cuts width={width} timeOf={timeOf} />
      <MarkedPiece />
      <Marks view={seen} width={width} />
      <PlayLine />
      <Pointed box={box} timeOf={timeOf} />
    </div>
  );
}

/** Closer to the next one than this, a mark is shown without its name. */
const NAME_PX = 110;

function Marks({ view, width }: { view: StripView; width: number }) {
  const { clip, player } = useOpen();
  const places = clip.markers.map((m) => placeIn(view, m.timestamp_ms));
  return clip.markers.map((m, i) => {
    const place = places[i];
    if (place < 0 || place > 1) return null;
    const bare = places.some((p, k) => k !== i && Math.abs(p - place) * width < NAME_PX);
    if (m.kind === "stitch_join") {
      return (
        <button
          key={m.id}
          type="button"
          className={`ed-mark join${place > 0.85 ? " flipped" : ""}`}
          style={{ left: `${place * 100}%` }}
          aria-label={`${markName(m)}, ${fineClock(m.timestamp_ms)}`}
          title={`${markName(m)}, ${fineClock(m.timestamp_ms)}. Go there ( , and . go from mark to mark)`}
          onPointerDown={(e) => e.stopPropagation()}
          onClick={() => player.seek(m.timestamp_ms)}
        >
          <span className="ed-join-line" aria-hidden="true" />
          {!bare && <span className="ed-join-tag">{markName(m)}</span>}
        </button>
      );
    }
    return (
      <button
        key={m.id}
        type="button"
        className={`ed-mark ${bare ? "bare" : place > 0.85 ? "flipped" : ""}`}
        style={{ left: `${place * 100}%` }}
        aria-label={`${markName(m)}, ${fineClock(m.timestamp_ms)}`}
        title={`${markName(m)}, ${fineClock(m.timestamp_ms)}. Go there ( , and . go from mark to mark)`}
        onPointerDown={(e) => e.stopPropagation()}
        onClick={() => player.seek(m.timestamp_ms)}
      >
        <b />
        {!bare && markName(m)}
      </button>
    );
  });
}

function useWidth(box: React.RefObject<HTMLElement | null>): number {
  const [width, setWidth] = useState(1000);
  useEffect(() => {
    if (!box.current) return;
    const size = new ResizeObserver(([entry]) => setWidth(Math.round(entry.contentRect.width)));
    size.observe(box.current);
    return () => size.disconnect();
  }, [box]);
  return width;
}

/** Arrow keys, Home and End, I and O, and from mark to mark. */
function useStripKeys() {
  const { clip, session, player } = useOpen();
  useKeys((key, event) => {
    // A handle or a slider that has the keyboard moves itself.
    if (event.target instanceof Element && event.target.closest("[role=slider], input")) return false;
    const at = player.at.get();
    const marks = clip.markers.map((m) => m.timestamp_ms).sort((a, b) => a - b);
    switch (key) {
      case "ArrowLeft":
      case "ArrowRight":
        player.stepFrame(key === "ArrowLeft" ? -1 : 1);
        break;
      case "Shift+ArrowLeft":
      case "Shift+ArrowRight":
        player.seek(at + (key === "Shift+ArrowLeft" ? -1000 : 1000));
        break;
      case "Home":
        player.seek(session.now.start_ms);
        break;
      case "End":
        player.seekEnd();
        break;
      case "I":
        session.change(startAt(session.now, at, clip.duration_ms));
        break;
      case "O":
        session.change(endAt(session.now, at, clip.duration_ms));
        break;
      case ",": {
        const before = marks.filter((ms) => ms < at - 50).pop();
        if (before !== undefined) player.seek(before);
        break;
      }
      case ".": {
        const after = marks.find((ms) => ms > at + 50);
        if (after !== undefined) player.seek(after);
        break;
      }
      default:
        return false;
    }
    return true;
  });
}

/** Where the film stands. Moved with every picture, so not drawn by React. */
function PlayLine() {
  const { player, view } = useOpen();
  const line = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const move = () => {
      if (!line.current) return;
      const place = placeIn(view.get(), player.at.get());
      line.current.style.left = `${place * 100}%`;
      line.current.hidden = place < 0 || place > 1;
    };
    move();
    const stop = [player.at.subscribe(move), view.subscribe(move)];
    return () => stop.forEach((s) => s());
  }, [player, view]);
  return <div ref={line} className="ed-playline" />;
}

/** The time under the mouse, and how bright it is there. */
function Pointed({ box, timeOf }: { box: React.RefObject<HTMLDivElement | null>; timeOf: (x: number) => number }) {
  const { clip } = useOpen();
  const label = useRef<HTMLDivElement>(null);
  useEffect(() => {
    const strip = box.current;
    const over = new AbortController();
    const on = (name: "pointermove" | "pointerleave" | "pointerdown", act: (e: PointerEvent) => void) =>
      strip?.addEventListener(name, act, { signal: over.signal });
    const hide = () => {
      if (label.current) label.current.hidden = true;
    };
    on("pointermove", (e) => {
      const el = label.current;
      if (!el || !strip) return;
      // Only for looking: while something is moved its own time stands next to it.
      const looking = e.buttons === 0 && !(e.target as Element).closest("button, [role=slider]");
      el.hidden = !looking;
      if (!looking) return;
      const ms = timeOf(e.clientX);
      const nits = clip.is_hdr ? nitsAt(clip, ms) : null;
      el.textContent = fineClock(ms) + (nits === null ? "" : `, up to ${nits.toLocaleString("en")} nits`);
      const r = strip.getBoundingClientRect();
      const half = el.offsetWidth / 2;
      el.style.left = `${Math.min(r.width - half, Math.max(half, e.clientX - r.left))}px`;
    });
    on("pointerleave", hide);
    on("pointerdown", hide);
    return () => over.abort();
  }, [box, clip, timeOf]);
  return <div ref={label} className="ed-pointed num" hidden />;
}
