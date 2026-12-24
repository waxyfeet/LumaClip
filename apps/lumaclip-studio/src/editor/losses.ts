// What cannot be brought back when the edit takes the place of the recording.
import type { ClipEdit, ClipRecord } from "../types";
import { isWhole, keptMs, shapeOf } from "../utils/edit";
import { cropBox } from "../utils/exports";
import { fineClock } from "../utils/format";
import { laneName } from "../utils/sound";

type Facts = Pick<ClipRecord, "duration_ms" | "width" | "height" | "tracks">;

/** The picture is made anew: with one piece at normal speed and in full it is copied. */
export const encodesAgain = (edit: ClipEdit, clip: Facts): boolean =>
  edit.options.cut_ranges.length > 0 ||
  Math.abs(edit.options.speed - 1) > 0.01 ||
  cropBox(clip.width, clip.height, edit.options.crop) !== null;

const listed = (words: string[]): string =>
  words.length < 2 ? words.join("") : `${words.slice(0, -1).join(", ")} and ${words[words.length - 1]}`;

/** One sentence for each thing that is lost for good, the biggest first. */
export function losses(edit: ClipEdit, clip: Facts): string[] {
  const said: string[] = [];
  const cutAway = clip.duration_ms - keptMs(edit) * edit.options.speed;
  if (!isWhole(edit, clip.duration_ms)) said.push(`${fineClock(cutAway)} of it is cut away.`);
  if (cropBox(clip.width, clip.height, edit.options.crop)) {
    const shape = { ratio9x16: "tall", ratio1x1: "square", ratio16x9: "wide", original: "" };
    said.push(`Of the picture only the ${shape[shapeOf(edit)]} part stays.`);
  }
  if (Math.abs(edit.options.speed - 1) > 0.01) {
    said.push(`It plays at ${edit.options.speed}x for good.`);
  }
  if (encodesAgain(edit, clip)) said.push("The picture is encoded again, which costs a little sharpness.");
  const name = (index: number) =>
    laneName(clip.tracks.find((t) => t.index === index)?.name ?? `Track ${index + 1}`);
  // A track at volume 0 is left out of the file just like one that is off.
  const off = edit.tracks.filter((t) => t.muted || t.gain <= 0.001);
  if (off.length > 0) {
    said.push(`Without ${listed(off.map((t) => name(t.track_index)))}: that sound is removed.`);
  }
  for (const t of edit.tracks) {
    if (off.includes(t)) continue;
    const changed = [
      Math.abs(t.gain - 1) > 0.001 && `at ${Math.round(t.gain * 100)} % volume`,
      t.noise_reduction && "with the noise taken out",
    ].filter((w): w is string => typeof w === "string");
    if (changed.length > 0) said.push(`${name(t.track_index)} is kept ${changed.join(" and ")}.`);
  }
  if (edit.options.audio_fade) said.push("The sound fades in and out.");
  if (edit.options.cut_fade && edit.options.cut_ranges.length > 0) said.push("The cuts are softened.");
  // The loudness is only evened out in what is sent: a clip keeps its tracks apart.
  return said;
}
