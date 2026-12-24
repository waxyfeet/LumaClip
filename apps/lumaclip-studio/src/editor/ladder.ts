// How long a copy for Discord may be for each picture it can have: the ladder in the right
// column. The steps are found by asking the program, so they are right for this clip, this
// shape and this size of file.
import type { LengthPlan } from "../types";
import { pictureSize } from "../utils/jobs";

export interface Rung {
  /** What a copy looks like that is just short enough for it. */
  plan: LengthPlan;
  /** The longest length that still gets it, in seconds; null: any that is longer. */
  upTo: number | null;
}

/** More steps than a clip can have: 2160p to 720p, two frame rates, sharp and soft. */
const MOST_RUNGS = 12;

/**
 * All pictures a copy of this clip can have, the best one first. Begins with the longest
 * copy and asks for the next better one until there is none.
 */
export async function climb(
  ask: (secs: number) => Promise<LengthPlan>,
  longest: number
): Promise<Rung[]> {
  const rungs: Rung[] = [];
  let secs = longest;
  let upTo: number | null = null;
  while (rungs.length < MOST_RUNGS) {
    const plan = await ask(secs);
    rungs.unshift({ plan, upTo });
    const { better } = plan;
    if (!better || better.secs <= 0 || better.secs >= secs) break;
    secs = upTo = better.secs;
  }
  return rungs;
}

export const rungAt = (rungs: readonly Rung[], secs: number): number => {
  const at = rungs.findIndex((r) => r.upTo === null || secs <= r.upTo);
  return at < 0 ? rungs.length - 1 : at;
};

/** Where on the ladder a length is, 0 to 1, when every step is drawn equally wide. */
export function placeAt(rungs: readonly Rung[], secs: number): number {
  const at = rungAt(rungs, secs);
  const from = rungs[at - 1]?.upTo ?? 0;
  // The last step ends where the clip does.
  const to = rungs[at].upTo ?? Math.max(rungs[at].plan.secs, from + 0.1);
  return (at + Math.min(1, Math.max(0, (secs - from) / (to - from)))) / rungs.length;
}

/** "1440p", "720p 30", "soft", "too long": short enough for a step. */
export function rungName(plan: LengthPlan): string {
  if (!plan.fits) return "too long";
  if (plan.soft) return "soft";
  const side = `${Math.min(plan.width, plan.height)}p`;
  return plan.fps < 50 ? `${side} ${plan.fps}` : side;
}

/** What gets better one step up: "in 1440p", "at 60 fps", "sharper". */
export function betterBy(now: LengthPlan, up: LengthPlan): string {
  if (up.width !== now.width || up.height !== now.height) {
    return `in ${pictureSize(up.width, up.height)}`;
  }
  return up.fps > now.fps ? `at ${up.fps} fps` : "sharper";
}

/** Seconds to take off, never too few: "4.1". */
export const secsOff = (secs: number): string => (Math.ceil(secs * 10 - 1e-6) / 10).toFixed(1);
