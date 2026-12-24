// How much of a clip to send, and what a copy of that length looks like.
import type { LengthPlan } from "../types";
import { clock } from "./format";
import { pictureSize, qualityWord } from "./jobs";

export interface LengthChoice {
  /** The last seconds of the clip; the whole clip when `all`. */
  secs: number;
  all: boolean;
  /** "Last 15 s", "Last 1 min", "All 2:00" */
  label: string;
}

/**
 * The lengths to offer for a clip: the steps that are shorter than it, then all of it.
 * The end of a clip is the part that matters: it is where the key was pressed.
 */
export function lengthChoices(durationMs: number, steps: readonly number[]): LengthChoice[] {
  const secs = durationMs / 1000;
  return [
    // A step that would leave out less than two seconds is not a choice.
    ...steps
      .filter((s) => s + 2 <= secs)
      .map((s) => ({ secs: s, all: false, label: s % 60 ? `Last ${s} s` : `Last ${s / 60} min` })),
    { secs, all: true, label: `All ${clock(durationMs)}` },
  ];
}

/** "1080p, 60 fps" */
export const planPicture = (plan: Pick<LengthPlan, "width" | "height" | "fps">): string =>
  `${pictureSize(plan.width, plan.height)}, ${plan.fps} fps`;

/** "1080p, 60 fps, sharp"; "too long" when no copy of that length fits. */
export const planResult = (plan: LengthPlan): string =>
  plan.fits ? `${planPicture(plan)}, ${qualityWord(plan)}` : qualityWord(plan);
