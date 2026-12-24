// The part of the picture that a tall or square copy shows: a frame that can be moved, and
// the dark around it that is left out.
import { useRef } from "react";
import { useStore } from "../state/store";
import type { ClipEdit } from "../types";
import { withCrop } from "../utils/edit";
import { cropBox, cropTo } from "../utils/exports";
import { useOpen } from "./open";

/** A movement of the mouse below this is a click, which plays. */
const CLICK_PX = 4;
/** One press of an arrow key moves it by this much of the way; with Shift by five times. */
const KEY_STEP = 0.01;
/** Narrower than this it is worth saying how little of the picture is left. */
const NARROW = 720;

export function CropFrame() {
  const { clip, session, player } = useOpen();
  const crop = useStore(session.edit, (e) => e.options.crop ?? null);
  const drag = useRef<{ edit: ClipEdit; x: number; y: number; moved: boolean } | null>(null);
  const box = cropBox(clip.width, clip.height, crop);
  if (!crop || !box) return null;

  // It is as large as the picture allows, so there is one way to move it.
  const sideways = box.width < clip.width;
  const place = sideways ? crop.pan_x : crop.pan_y;
  const percent = (part: number, whole: number) => `${(part / whole) * 100}%`;
  const at = Math.round(place * 100);
  const [near, far] = sideways ? ["left", "right"] : ["top", "bottom"];
  const said = at === 50 ? "in the middle" : at < 50 ? `${at} % from the ${near}` : `${100 - at} % from the ${far}`;

  const nudge = (by: number) => {
    const to = Math.min(1, Math.max(0, place + by));
    session.change(withCrop(session.now, { ...crop, [sideways ? "pan_x" : "pan_y"]: to }), "frame");
  };
  return (
    <div
      className={sideways ? "ed-crop sideways" : "ed-crop"}
      style={{
        left: percent(box.x, clip.width),
        top: percent(box.y, clip.height),
        width: percent(box.width, clip.width),
        height: percent(box.height, clip.height),
      }}
      role="slider"
      tabIndex={0}
      aria-label="The part of the picture that is shown"
      aria-orientation={sideways ? "horizontal" : "vertical"}
      aria-valuemin={0}
      aria-valuemax={100}
      aria-valuenow={at}
      aria-valuetext={said}
      onClick={(e) => e.stopPropagation()}
      onKeyDown={(e) => {
        const back = e.key === "ArrowLeft" || e.key === "ArrowUp";
        if (back || e.key === "ArrowRight" || e.key === "ArrowDown") {
          nudge((back ? -1 : 1) * KEY_STEP * (e.shiftKey ? 5 : 1));
        } else if (e.key === " ") player.toggle();
        else return;
        e.preventDefault();
      }}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        // The keyboard stays where it is: Space goes on playing.
        e.preventDefault();
        e.currentTarget.setPointerCapture(e.pointerId);
        drag.current = { edit: session.now, x: e.clientX, y: e.clientY, moved: false };
      }}
      onPointerMove={(e) => {
        const from = drag.current;
        if (!from) return;
        const [dx, dy] = [e.clientX - from.x, e.clientY - from.y];
        if (!from.moved && Math.hypot(dx, dy) < CLICK_PX) return;
        from.moved = true;
        const picture = e.currentTarget.parentElement?.getBoundingClientRect();
        const before = cropBox(clip.width, clip.height, from.edit.options.crop);
        if (!picture || !before || !from.edit.options.crop) return;
        const scale = clip.width / picture.width;
        session.drag(
          withCrop(
            from.edit,
            cropTo(clip.width, clip.height, from.edit.options.crop, before.x + dx * scale, before.y + dy * scale)
          )
        );
      }}
      onPointerUp={() => {
        const from = drag.current;
        drag.current = null;
        if (from?.moved) session.drop();
        else if (from) player.toggle();
      }}
      onPointerCancel={() => {
        drag.current = null;
        session.edit.set(session.now);
      }}
    >
      {box.width < NARROW && box.width < box.height && (
        <span className="ed-share">
          {Math.round((box.width / clip.width) * 100)} % of the picture, {box.width} x {box.height}
        </span>
      )}
    </div>
  );
}
