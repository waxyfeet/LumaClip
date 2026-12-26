// The picture: as large as the window allows, at its full size after a click, and whole
// with a frame over it while it is being cropped.
import { useLayoutEffect, useRef, useState, type MouseEvent, type PointerEvent, type RefObject } from "react";
import { useKeys } from "../kit/keys";
import { smallScreenshot, useLibrary, wholeScreenshot } from "../state/library";
import type { PictureCrop, Screenshot } from "../types";
import { cropView, frameOf } from "../utils/crop";
import { whenPlayed } from "../utils/evenings";
import { ARROWS, CLICK_PX, Frame } from "./Frame";

/** The point of the picture (0 to 1) that was clicked, and where in the room it was then. */
export interface FullSize {
  x: number;
  y: number;
  left: number;
  top: number;
}

/** An arrow key moves the picture by this part of the room. */
const KEY_STEP = 0.2;

interface StageProps {
  shot: Screenshot;
  /** Null: it fits into the window. */
  full: FullSize | null;
  setFull: (full: FullSize | null) => void;
  cropping: boolean;
  moving: PictureCrop | null;
  setMoving: (frame: PictureCrop | null) => void;
  endCrop: (keep: boolean) => void;
}

export function Stage({ shot, full, setFull, cropping, moving, setMoving, endCrop }: StageProps) {
  const stage = useRef<HTMLDivElement>(null);
  const room = useRoom(stage);
  const pan = useRef<{ x: number; y: number; left: number; top: number; moved: boolean } | null>(null);

  // The whole picture is there while the frame is moved, else the part that is kept.
  const seen = cropping ? { ...shot, crop: null } : shot;
  const { width, height } = frameOf(seen);
  // One pixel of the picture on one of the screen: it is never shown larger than that.
  const natural = width / room.ratio;
  const fitted = Math.min(natural, room.width, (room.height * width) / height);
  const canGrow = natural > fitted + 1;
  const shown = full ? natural : fitted;

  // What was clicked stays under the mouse.
  useLayoutEffect(() => {
    if (full) stage.current?.scrollTo(full.x * natural - full.left, (full.y * natural * height) / width - full.top);
  }, [full]);

  const grow = () => setFull({ x: 0.5, y: 0.5, left: room.width / 2, top: room.height / 2 });
  useKeys((key, e) => {
    const [x, y] = ARROWS[key] ?? [0, 0];
    if (key === "Space") {
      if (full) setFull(null);
      else if (canGrow && !cropping && !e.repeat) grow();
      return true;
    }
    if (!full || (x === 0 && y === 0)) return false;
    stage.current?.scrollBy(x * KEY_STEP * room.width, y * KEY_STEP * room.height);
    return true;
  });
  const click = (e: MouseEvent<HTMLElement>) => {
    const wasPanned = pan.current?.moved;
    pan.current = null;
    // The second half of a double click was meant for the same.
    if (wasPanned || e.detail > 1) return;
    if (full) return setFull(null);
    if (!canGrow || !stage.current) return;
    // Enter or Space on it.
    if (e.detail === 0) return grow();
    const picture = e.currentTarget.getBoundingClientRect();
    const around = stage.current.getBoundingClientRect();
    setFull({
      x: (e.clientX - picture.left) / picture.width,
      y: (e.clientY - picture.top) / picture.height,
      left: e.clientX - around.left,
      top: e.clientY - around.top,
    });
  };
  const hold = (e: PointerEvent<HTMLElement>) => {
    pan.current = null;
    if (!full || e.button !== 0 || !stage.current) return;
    const { scrollLeft: left, scrollTop: top } = stage.current;
    pan.current = { x: e.clientX, y: e.clientY, left, top, moved: false };
    e.currentTarget.setPointerCapture(e.pointerId);
  };
  const move = (e: PointerEvent<HTMLElement>) => {
    const from = pan.current;
    if (!from || e.buttons === 0) return;
    const [dx, dy] = [e.clientX - from.x, e.clientY - from.y];
    if (!from.moved && Math.hypot(dx, dy) < CLICK_PX) return;
    from.moved = true;
    stage.current?.scrollTo(from.left - dx, from.top - dy);
  };

  return (
    <div ref={stage} className={full ? "shot-stage is-full" : "shot-stage"}>
      {room.width > 0 && (
        <div className="shot-pic" style={{ width: shown, aspectRatio: `${width} / ${height}` }}>
          <Picture shot={shot} seen={seen} />
          {cropping ? (
            <Frame shot={shot} scale={shown / width} moving={moving} setMoving={setMoving} end={endCrop} />
          ) : (
            <button
              type="button"
              className={full || canGrow ? "shot-zoom" : "shot-zoom is-whole"}
              aria-label={full ? "Fit it into the window" : "Show it at its full size"}
              aria-disabled={!full && !canGrow}
              onClick={click}
              onPointerDown={hold}
              onPointerMove={move}
            />
          )}
        </div>
      )}
    </div>
  );
}

/** The small picture lies below the large one, for as long as that takes to arrive. */
function Picture({ shot, seen }: { shot: Screenshot; seen: Screenshot }) {
  const small = useLibrary((l) => smallScreenshot(shot.id, l));
  const large = useLibrary((l) => wholeScreenshot(shot.id, l));
  const [failed, setFailed] = useState(false);
  const view = cropView(seen);
  if (failed) {
    return (
      <p className="shot-failed" role="alert">
        The picture cannot be shown. Its drive may be away, or somebody moved the file.
      </p>
    );
  }
  if (!large) return null;
  return (
    <>
      {small && <img src={small} alt="" draggable={false} style={view} />}
      <img
        src={large}
        alt={`Screenshot of ${shot.game_name}, ${whenPlayed(shot, new Date())}`}
        decoding="async"
        draggable={false}
        style={view}
        onError={() => setFailed(true)}
      />
    </>
  );
}

/** The room there is, and how many pixels of the screen make one of the page. */
function useRoom(stage: RefObject<HTMLElement | null>) {
  const [room, setRoom] = useState({ width: 0, height: 0, ratio: window.devicePixelRatio });
  useLayoutEffect(() => {
    const element = stage.current;
    if (!element) return;
    const measure = () => {
      const { clientWidth: width, clientHeight: height } = element;
      setRoom({ width, height, ratio: window.devicePixelRatio });
    };
    measure();
    const watch = new ResizeObserver(measure);
    watch.observe(element);
    // Another screen can have other pixels and leave the window as large as it was.
    window.addEventListener("resize", measure);
    return () => {
      watch.disconnect();
      window.removeEventListener("resize", measure);
    };
  }, [stage]);
  return room;
}
