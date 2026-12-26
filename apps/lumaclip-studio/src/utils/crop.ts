// The part of a screenshot that is kept: a frame, in the picture's own pixels. All of the
// picture is no crop, as in `PictureCrop::within` in crates/lumaclip-core/src/screenshots.rs.
import type { PictureCrop, Screenshot } from "../types";

type Size = Pick<PictureCrop, "width" | "height">;

/** What the mouse holds: the inside, a side or a corner, or the end of a frame it draws anew. */
export type Grip = "inside" | "new" | "n" | "e" | "s" | "w" | "ne" | "nw" | "se" | "sw";

/** A frame gets no smaller than this. */
export const LEAST = 32;

export const frameOf = ({ crop, width, height }: Pick<Screenshot, "crop" | "width" | "height">): PictureCrop =>
  crop ?? { x: 0, y: 0, width, height };

export const cropOf = (frame: PictureCrop, all: Size): PictureCrop | null =>
  frame.width >= all.width && frame.height >= all.height ? null : frame;

export const sameCrop = (a: PictureCrop | null, b: PictureCrop | null): boolean =>
  a === b || (!!a && !!b && a.x === b.x && a.y === b.y && a.width === b.width && a.height === b.height);

const between = (least: number, n: number, most: number) => Math.min(Math.max(Math.round(n), least), most);

type Held = "start" | "end" | "all" | null;

/** A stretch from `at` on, `size` long, on a side of the picture that has `room`. */
function along(at: number, size: number, room: number, by: number, held: Held): [at: number, size: number] {
  const least = Math.min(LEAST, room);
  const end = at + size;
  if (held === "all") return [between(0, at + by, room - size), size];
  if (held === "end") return [at, between(at + least, end + by, room) - at];
  if (held === null) return [at, size];
  const start = between(0, at + by, end - least);
  return [start, end - start];
}

/** The same drawn anew, from `at` to where the mouse is. */
function drawn(at: number, room: number, by: number): [at: number, size: number] {
  const least = Math.min(LEAST, room);
  const [from, to] = [at, at + by].map((n) => between(0, n, room)).sort((a, b) => a - b);
  const start = Math.min(from, room - least);
  return [start, Math.max(to - start, least)];
}

/** The frame after what is held was moved by so much. For "new" it begins at its corner. */
export function pull(frame: PictureCrop, grip: Grip, dx: number, dy: number, all: Size): PictureCrop {
  const held = (start: string, end: string): Held =>
    grip === "inside" ? "all" : grip.includes(start) ? "start" : grip.includes(end) ? "end" : null;
  const [x, width] =
    grip === "new" ? drawn(frame.x, all.width, dx) : along(frame.x, frame.width, all.width, dx, held("w", "e"));
  const [y, height] =
    grip === "new" ? drawn(frame.y, all.height, dy) : along(frame.y, frame.height, all.height, dy, held("n", "s"));
  return { x, y, width, height };
}

const percent = (part: number, whole: number) => `${(part / whole) * 100}%`;

/** Where the frame lies on the whole picture. */
export const frameStyle = (frame: PictureCrop, all: Size) => ({
  left: percent(frame.x, all.width),
  top: percent(frame.y, all.height),
  width: percent(frame.width, all.width),
  height: percent(frame.height, all.height),
});

/** For an `<img>` of the whole picture: it shows the part that is kept. */
export function cropView({ crop, width, height }: Pick<Screenshot, "crop" | "width" | "height">) {
  if (!crop) return undefined;
  const right = width - crop.x - crop.width;
  const bottom = height - crop.y - crop.height;
  const sides = [percent(crop.y, height), percent(right, width), percent(bottom, height), percent(crop.x, width)];
  return { objectViewBox: `inset(${sides.join(" ")})` };
}
