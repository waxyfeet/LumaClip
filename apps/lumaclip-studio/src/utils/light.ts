// How bright a clip is, as a small skyline: up to the brightness of ordinary white every
// screen shows it, above that only an HDR screen does.
import type { ClipRecord } from "../types";

/** What a white page has on a normal screen, in nits. */
const SDR_WHITE_NITS = 203;
const DARKEST_NITS = 30;
const BRIGHTEST_NITS = 4000;
/** A dark scene still shows that there is a clip. */
const LOWEST_BAR = 0.05;
/** White measured a hair above white is still white. */
const ABOVE_WHITE_BY = 0.008;

/** The curve HDR video is stored with (SMPTE ST 2084): equal steps look equally big. */
function pq(nits: number): number {
  const y = Math.pow(Math.max(0, nits) / 10000, 0.1593017578125);
  return Math.pow((0.8359375 + 18.8515625 * y) / (1 + 18.6875 * y), 78.84375);
}

/** How tall a bar is for this brightness, 0 to 1. The same scale for every clip. */
export function lightHeight(nits: number): number {
  const h = (pq(nits) - pq(DARKEST_NITS)) / (pq(BRIGHTEST_NITS) - pq(DARKEST_NITS));
  return Math.min(1, Math.max(LOWEST_BAR, h));
}

type LightFacts = Pick<ClipRecord, "is_hdr" | "nit_timeline" | "duration_ms" | "sdr_white_nits">;

/** Where ordinary white was while this clip was recorded, as a height. */
export const whiteHeight = (clip: Pick<ClipRecord, "sdr_white_nits">): number =>
  lightHeight(Math.max(SDR_WHITE_NITS, clip.sdr_white_nits ?? 0));

/** Brightness at a time of the clip in nits; null when it is not known. */
export function nitsAt(clip: Pick<ClipRecord, "nit_timeline">, ms: number): number | null {
  let nits: number | null = null;
  for (const sample of clip.nit_timeline) {
    if (nits !== null && sample.sec_offset * 1000 > ms) break;
    nits = sample.peak_nits;
  }
  return nits;
}

export interface LightBar {
  /** What any screen shows, and what only an HDR screen shows above it; 0 to 1 together. */
  grey: number;
  amber: number;
}

/** `count` bars over the clip (or over a part of it); null for a clip that is not HDR. */
export function lightBars(
  clip: LightFacts,
  count: number,
  fromMs = 0,
  toMs = clip.duration_ms
): LightBar[] | null {
  if (!clip.is_hdr || clip.nit_timeline.length === 0) return null;
  const white = whiteHeight(clip);
  // The brightest value in each stretch, so that a flash is not lost between two bars.
  const peaks = new Array<number | undefined>(count);
  for (const { sec_offset, peak_nits } of clip.nit_timeline) {
    const i = Math.floor(((sec_offset * 1000 - fromMs) / (toMs - fromMs)) * count);
    if (i >= 0 && i < count) peaks[i] = Math.max(peaks[i] ?? 0, peak_nits);
  }
  let nits = nitsAt(clip, fromMs) ?? 0;
  return Array.from(peaks, (peak) => {
    // Nothing was measured in it: as bright as before.
    nits = peak ?? nits;
    const height = lightHeight(nits);
    return height > white + ABOVE_WHITE_BY
      ? { grey: white, amber: height - white }
      : { grey: Math.min(height, white), amber: 0 };
  });
}
