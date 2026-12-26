// The frame around the part that is kept: its inside moves it, its sides and corners size
// it, and beside it the mouse draws a new one. Every movement is one step for Undo.
import { useEffect, useRef, type PointerEvent } from "react";
import { useKeys } from "../kit/keys";
import { cropShot } from "../state/shots";
import type { PictureCrop, Screenshot } from "../types";
import { cropOf, frameOf, frameStyle, pull, type Grip } from "../utils/crop";

/** A movement of the mouse below this is a click. */
export const CLICK_PX = 4;

const GRIPS: Grip[] = ["n", "e", "s", "w", "ne", "nw", "se", "sw"];
/** One press of an arrow key: this part of the picture's width. */
const KEY_STEP = 0.01;
export const ARROWS: Record<string, [x: number, y: number]> = {
  ArrowLeft: [-1, 0],
  ArrowRight: [1, 0],
  ArrowUp: [0, -1],
  ArrowDown: [0, 1],
};

interface FrameProps {
  shot: Screenshot;
  /** Pixels of the page for one of the picture. */
  scale: number;
  /** The frame while the mouse moves it. */
  moving: PictureCrop | null;
  setMoving: (frame: PictureCrop | null) => void;
  /** `keep`: false puts it back to how it was before. */
  end: (keep: boolean) => void;
}

export function Frame({ shot, scale, moving, setMoving, end }: FrameProps) {
  const box = useRef<HTMLDivElement>(null);
  const drag = useRef<{ frame: PictureCrop; grip: Grip; x: number; y: number; moved: boolean } | null>(null);
  const frame = moving ?? frameOf(shot);
  const keep = (next: PictureCrop, more = false) => cropShot(shot, cropOf(next, shot), more);
  const letGo = () => {
    drag.current = null;
    setMoving(null);
  };

  // From here on the arrow keys are for the frame.
  useEffect(() => {
    box.current?.focus({ preventScroll: true });
    return () => setMoving(null);
  }, []);
  useKeys((key, e) => {
    if (key === "Enter") {
      // Held down since it pressed "Crop", it is not for the frame.
      if (!e.repeat) end(true);
      return true;
    }
    if (key === "Escape") {
      if (drag.current) letGo();
      else if (!e.repeat) end(false);
      return true;
    }
    const sizes = key.startsWith("Shift+");
    const [x, y] = ARROWS[sizes ? key.slice("Shift+".length) : key] ?? [0, 0];
    if (x === 0 && y === 0) return false;
    const by = Math.max(1, Math.round(shot.width * KEY_STEP));
    keep(pull(frameOf(shot), sizes ? "se" : "inside", x * by, y * by, shot), e.repeat);
    return true;
  });

  const hold = (e: PointerEvent<HTMLElement>) => {
    if (e.button !== 0) return;
    // The frame keeps the keyboard.
    e.preventDefault();
    const target = e.target as HTMLElement;
    const held = (target.dataset.grip as Grip | undefined) ?? "new";
    // All of the picture has no place to go: there the mouse draws a new frame, too.
    const grip = held === "inside" && cropOf(frame, shot) === null ? "new" : held;
    const picture = e.currentTarget.getBoundingClientRect();
    const corner = { x: (e.clientX - picture.left) / scale, y: (e.clientY - picture.top) / scale, width: 0, height: 0 };
    drag.current = { frame: grip === "new" ? corner : frame, grip, x: e.clientX, y: e.clientY, moved: false };
    // By what is held, so that the mouse looks like it all the way.
    target.setPointerCapture(e.pointerId);
  };
  /** The frame where the mouse is now; null: nothing is held, or it was only a click so far. */
  const at = (e: PointerEvent<HTMLElement>): PictureCrop | null => {
    const from = drag.current;
    if (!from) return null;
    const [dx, dy] = [e.clientX - from.x, e.clientY - from.y];
    from.moved ||= Math.hypot(dx, dy) >= CLICK_PX;
    return from.moved ? pull(from.frame, from.grip, dx / scale, dy / scale, shot) : null;
  };

  return (
    <div
      className="shot-cropping"
      data-grip="new"
      onPointerDown={hold}
      onPointerMove={(e) => {
        const next = at(e);
        if (next) setMoving(next);
      }}
      onPointerUp={(e) => {
        const next = at(e);
        letGo();
        if (next) keep(next);
      }}
      onPointerCancel={letGo}
    >
      <div className="shot-dark">
        <i style={frameStyle(frame, shot)} />
      </div>
      <div
        ref={box}
        className="shot-frame"
        style={frameStyle(frame, shot)}
        data-grip="inside"
        role="group"
        tabIndex={0}
        aria-label={`The part that is kept, ${frame.width} x ${frame.height}. The arrow keys move it, with Shift they size it.`}
      >
        {GRIPS.map((grip) => (
          <i key={grip} data-grip={grip} />
        ))}
      </div>
    </div>
  );
}
