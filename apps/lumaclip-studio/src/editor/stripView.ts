// Which part of the recording the strip shows, and what is where in it.
import type { ClipEdit, ClipRecord, PreparedAudioLane, StripPicture } from "../types";
import { lightHeight, whiteHeight } from "../utils/light";

/** The part of the recording that fills the strip, in milliseconds. */
export interface StripView {
  from: number;
  to: number;
}

const LEAST_ASIDE_MS = 2000;
const ASIDE_SHARE = 0.24;
const SHORTEST_VIEW_MS = 1000;

/** What is kept, and a little on both sides of it to pull the handles into. */
export function viewOf(edit: Pick<ClipEdit, "start_ms" | "end_ms">, durationMs: number): StripView {
  const aside = Math.max(LEAST_ASIDE_MS, (edit.end_ms - edit.start_ms) * ASIDE_SHARE);
  return {
    from: Math.max(0, Math.round(edit.start_ms - aside)),
    to: Math.min(durationMs, Math.round(edit.end_ms + aside)),
  };
}

/** The same length of it from another place on. */
export function moveView(view: StripView, from: number, durationMs: number): StripView {
  const length = view.to - view.from;
  const start = Math.round(Math.max(0, Math.min(from, durationMs - length)));
  return { from: start, to: start + length };
}

/** Closer (`by` below 1) or further away, with the place `around` staying where it is. */
export function zoomView(view: StripView, by: number, around: number, durationMs: number): StripView {
  const length = Math.min(durationMs, Math.max(SHORTEST_VIEW_MS, (view.to - view.from) * by));
  const share = (around - view.from) / (view.to - view.from);
  return moveView({ from: 0, to: Math.round(length) }, around - share * length, durationMs);
}

/** Keeps the current zoom span and moves the view so an off-screen boundary is visible with margin. */
export function revealView(
  view: StripView,
  targetMs: number,
  edge: "start" | "end",
  durationMs: number
): StripView {
  const span = view.to - view.from;
  const margin = Math.min(span * 0.18, 2000);
  return moveView(view, edge === "start" ? targetMs - margin : targetMs + margin - span, durationMs);
}

/** Pans the view horizontally from a wheel delta in pixels while keeping the current zoom span. */
export function panViewByWheel(
  view: StripView,
  deltaPx: number,
  stripWidthPx: number,
  durationMs: number
): StripView {
  const deltaMs = (deltaPx / Math.max(1, stripWidthPx)) * (view.to - view.from);
  return moveView(view, view.from + deltaMs, durationMs);
}

/** Where a time is, from 0 (left edge) to 1 (right edge); outside of that it is not in view. */
export const placeIn = (view: StripView, ms: number): number =>
  (ms - view.from) / Math.max(1, view.to - view.from);

export const timeAt = (view: StripView, place: number): number =>
  view.from + Math.max(0, Math.min(1, place)) * (view.to - view.from);

/** Pictures spread evenly over the clip, with the time each was taken at. */
export const spreadOver = (urls: readonly string[], durationMs: number): StripPicture[] =>
  urls.map((url, i) => ({ url, at_ms: ((i + 0.5) / urls.length) * durationMs }));

/** The picture for each of `count` places next to each other: the one nearest in time. */
export function picturesFor(
  view: StripView,
  count: number,
  pictures: readonly StripPicture[]
): (string | null)[] {
  return Array.from({ length: count }, (_, i) => {
    const middle = timeAt(view, (i + 0.5) / count);
    let best: StripPicture | null = null;
    for (const p of pictures) {
      if (!best || Math.abs(p.at_ms - middle) < Math.abs(best.at_ms - middle)) best = p;
    }
    return best?.url ?? null;
  });
}

export interface LightBlock {
  from: number;
  to: number;
  /** What any screen shows, and what only an HDR screen shows above it; 0 to 1 together. */
  grey: number;
  amber: number;
}

const MOST_BLOCKS = 200;

/** The light of the part in view, one block for each time that it was measured. */
export function lightBlocks(
  clip: Pick<ClipRecord, "is_hdr" | "nit_timeline" | "duration_ms" | "sdr_white_nits">,
  view: StripView
): LightBlock[] {
  if (!clip.is_hdr) return [];
  const white = whiteHeight(clip);
  const all = clip.nit_timeline.map((s, i) => ({
    from: s.sec_offset * 1000,
    to: Math.min(clip.duration_ms, (clip.nit_timeline[i + 1]?.sec_offset ?? Infinity) * 1000),
    nits: s.peak_nits,
  }));
  const seen = all.filter((b) => b.to > view.from && b.from < view.to && b.to > b.from);
  const group = Math.ceil(seen.length / MOST_BLOCKS);
  const blocks: LightBlock[] = [];
  for (let i = 0; i < seen.length; i += group) {
    const some = seen.slice(i, i + group);
    const height = lightHeight(Math.max(...some.map((b) => b.nits)));
    blocks.push({
      from: some[0].from,
      to: some[some.length - 1].to,
      grey: Math.min(height, white),
      amber: Math.max(0, height - white),
    });
  }
  return blocks;
}

/** The loudest value between two places of the list; between two values, on the line from one to the next. */
function peakBetween(peaks: readonly number[], from: number, to: number): number {
  const first = Math.max(0, Math.floor(from));
  const last = Math.min(peaks.length, Math.ceil(to));
  if (last - first > 2) return Math.max(...peaks.slice(first, last));
  const middle = Math.max(0, Math.min(peaks.length - 1, (from + to) / 2 - 0.5));
  const low = Math.floor(middle);
  const share = middle - low;
  return peaks[low] * (1 - share) + (peaks[low + 1] ?? peaks[low]) * share;
}

/** How loud it is at each of `count` places: what the friends hear, so tracks that are off do not count. */
export function soundBars(
  lanes: readonly Pick<PreparedAudioLane, "track_index" | "peaks">[],
  tracks: ClipEdit["tracks"],
  durationMs: number,
  view: StripView,
  count: number
): number[] {
  const heard = lanes.flatMap((lane) => {
    const t = tracks.find((x) => x.track_index === lane.track_index);
    const gain = t ? (t.muted ? 0 : t.gain) : 1;
    return gain > 0 && lane.peaks.length > 0 ? [{ peaks: lane.peaks, gain }] : [];
  });
  return Array.from({ length: count }, (_, i) => {
    const from = timeAt(view, i / count) / durationMs;
    const to = timeAt(view, (i + 1) / count) / durationMs;
    return Math.min(
      1,
      heard.reduce(
        (loudest, { peaks, gain }) =>
          Math.max(loudest, gain * peakBetween(peaks, from * peaks.length, to * peaks.length)),
        0
      )
    );
  });
}
