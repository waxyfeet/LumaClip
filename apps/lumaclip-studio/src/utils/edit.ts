// The editor's work on a clip: what is kept of it. Pure rules. The recording itself is
// never changed by an edit, so every time in here is a time of the recording, in whole
// milliseconds: the program refuses anything else.
import type { AspectPreset, ClipEdit, ClipRecord, CropSettings, CutRangeMs, ToneMapParams } from "../types";

type Kept = Pick<ClipEdit, "start_ms" | "end_ms" | "options">;
type Pieces = [number, number][];

/** The version of `ClipEdit` that this file writes. */
const VERSION = 1;
/** Less than this is not kept: the handles stop there. */
export const SHORTEST_KEPT_MS = 250;
/** A shorter cut is a slip of the hand. */
export const SHORTEST_CUT_MS = 100;
/** What is shorter than this between two cuts is left out (`compute_kept_segments_ms`). */
const SHORTEST_PIECE_MS = 40;

const within = (ms: number, from: number, to: number) =>
  Math.round(Math.max(from, Math.min(ms, to)));

// --- An edit and the clip it is for ---

/** Everything kept, every track as it was recorded. */
export function newEdit(
  clip: Pick<ClipRecord, "duration_ms" | "file_size_bytes" | "tracks">,
  tone: ToneMapParams
): ClipEdit {
  return {
    v: VERSION,
    start_ms: 0,
    end_ms: clip.duration_ms,
    options: { cut_ranges: [], speed: 1, crop: null, audio_fade: false, cut_fade: false },
    // Noise reduction is off: it changes a voice, and nobody hears it before it is done.
    tracks: clip.tracks.map((t) => ({
      track_index: t.index,
      muted: false,
      gain: 1,
      noise_reduction: false,
    })),
    even_loudness: false,
    tone,
    stamp: { file_size_bytes: clip.file_size_bytes, duration_ms: clip.duration_ms },
  };
}

/**
 * Whether this is an edit as this file writes it. The catalogue hands out what it holds as it
 * is: a later version, or somebody's own hand, may have left something else there, and a
 * card that cannot be drawn would take the whole Library with it.
 */
const isReadable = (edit: ClipEdit): boolean =>
  edit.v === VERSION &&
  Number.isFinite(edit.start_ms) &&
  Number.isFinite(edit.end_ms) &&
  Array.isArray(edit.options?.cut_ranges) &&
  edit.options.cut_ranges.every((c) => Number.isFinite(c?.start_ms) && Number.isFinite(c?.end_ms)) &&
  Number.isFinite(edit.options.speed) &&
  Array.isArray(edit.tracks) &&
  edit.tracks.every((t) => Number.isFinite(t?.track_index)) &&
  Number.isFinite(edit.tone?.target_peak_nits);

/**
 * The edit that is kept with a clip; null when there is none, when it was made for another
 * file and when it cannot be read.
 */
export function editOf(
  clip: Pick<ClipRecord, "edit" | "file_size_bytes" | "duration_ms">
): ClipEdit | null {
  const { edit } = clip;
  if (!edit?.stamp || !isReadable(edit)) return null;
  return edit.stamp.file_size_bytes === clip.file_size_bytes &&
    edit.stamp.duration_ms === clip.duration_ms
    ? edit
    : null;
}

/** What the editor starts with: the edit kept with the clip, made whole, or a new one. */
export function openEdit(
  clip: Pick<ClipRecord, "edit" | "duration_ms" | "file_size_bytes" | "tracks">,
  tone: ToneMapParams
): ClipEdit {
  const fresh = newEdit(clip, tone);
  const kept = editOf(clip);
  if (!kept) return fresh;
  const end = within(kept.end_ms, 0, clip.duration_ms);
  const next = tidy({
    ...fresh,
    ...kept,
    v: VERSION,
    start_ms: within(kept.start_ms, 0, end),
    end_ms: end,
    options: { ...fresh.options, ...kept.options },
    tracks: fresh.tracks.map(
      (t) => kept.tracks.find((k) => k.track_index === t.track_index) ?? t
    ),
  });
  return keptPieces(next).length > 0 ? next : fresh;
}

/**
 * A number as the program keeps it, with 32 bits: 1.05 comes back from there as
 * 1.0499999523162842. Compared as they are, a look would be another one the next time.
 */
const kept32 = Math.fround;

/** An edit as text, without what says nothing about the result. */
const factsOf = (e: ClipEdit): string =>
  JSON.stringify([
    e.start_ms,
    e.end_ms,
    e.options.cut_ranges.map((c) => [c.start_ms, c.end_ms]),
    kept32(e.options.speed),
    e.options.crop && e.options.crop.aspect !== "original"
      ? [e.options.crop.aspect, kept32(e.options.crop.pan_x), kept32(e.options.crop.pan_y)]
      : null,
    e.options.audio_fade,
    e.options.cut_fade ?? false,
    e.tracks.map((t) => [t.track_index, t.muted, kept32(t.gain), t.noise_reduction]),
    e.even_loudness,
    toneFacts(e.tone),
  ]);

const toneFacts = (t: ToneMapParams) => [
  t.algorithm,
  kept32(t.target_peak_nits),
  kept32(t.exposure),
  kept32(t.saturation),
  kept32(t.contrast),
];

export const sameEdit = (a: ClipEdit, b: ClipEdit): boolean =>
  a === b || factsOf(a) === factsOf(b);

export const sameTone = (a: ToneMapParams, b: ToneMapParams): boolean =>
  a === b || JSON.stringify(toneFacts(a)) === JSON.stringify(toneFacts(b));

/** What is kept with the clip: null for an edit that changes nothing. */
export const storedEdit = (edit: ClipEdit, untouched: ClipEdit): ClipEdit | null =>
  sameEdit(edit, untouched) ? null : edit;

// --- What is kept ---

/**
 * The pieces that are kept, in order, as [from, to]: the same as the exporter works out
 * (`compute_kept_segments_ms` in crates/lumaclip-export).
 */
export function keptPieces({ start_ms, end_ms, options }: Kept): Pieces {
  const pieces: Pieces = [];
  const keep = (from: number, to: number) => {
    if (to - from >= SHORTEST_PIECE_MS) pieces.push([from, to]);
  };
  let from = start_ms;
  for (const cut of [...options.cut_ranges].sort((a, b) => a.start_ms - b.start_ms)) {
    if (cut.end_ms <= from || cut.start_ms >= end_ms) continue;
    keep(from, cut.start_ms);
    from = Math.max(from, cut.end_ms);
  }
  keep(from, end_ms);
  return pieces;
}

const lengthOf = (pieces: Pieces) => pieces.reduce((ms, [from, to]) => ms + to - from, 0);

/** How long the result plays, at the speed chosen. */
export const keptMs = (edit: Kept): number =>
  lengthOf(keptPieces(edit)) / (edit.options.speed || 1);

/** How much of the result has been played when the recording is at `ms`. */
export const playedMs = (edit: Kept, ms: number): number =>
  lengthOf(keptPieces(edit).map(([from, to]) => [from, Math.max(from, Math.min(to, ms))])) /
  (edit.options.speed || 1);

/** Nothing is cut away. Speed, shape and sound may still be changed. */
export const isWhole = (edit: Kept, durationMs: number): boolean =>
  edit.start_ms === 0 && edit.end_ms === durationMs && edit.options.cut_ranges.length === 0;

/** A film lands a little beside the place it was sent to. */
const NEAR_MS = 25;

/**
 * Where playing goes on at `ms`: there, or behind a cut that begins there. Null when all
 * that is kept has been played.
 */
export function playFrom(edit: Kept, ms: number): number | null {
  for (const [from, to] of keptPieces(edit)) {
    if (ms >= to) continue;
    return ms >= from - NEAR_MS ? ms : from;
  }
  return null;
}

/**
 * One picture further (`by` 1) or back (-1), in the middle of the time that it stands:
 * at its edge a film can show either of two.
 */
export function frameStep(ms: number, fps: number, by: number): number {
  const rate = Math.max(1, fps);
  const frame = Math.floor((ms * rate) / 1000 + 1e-6) + by;
  return Math.round(((Math.max(0, frame) + 0.5) * 1000) / rate);
}

/** The last picture of what is kept. */
export const lastFrame = (edit: Kept, fps: number): number =>
  Math.max(edit.start_ms, Math.round(edit.end_ms - 500 / Math.max(1, fps)));

// --- Changing what is kept ---
//
// While something is dragged, each position is worked out from the edit as it was before
// the drag: moved back, everything is as before. `tidy` ends the drag.

const withCuts = (edit: ClipEdit, cut_ranges: CutRangeMs[]): ClipEdit => ({
  ...edit,
  options: { ...edit.options, cut_ranges },
});

/**
 * Cuts in order, joined where they touch, none outside of what is kept. A cut at the very
 * start or end is no cut: the start or the end is moved instead.
 */
export function tidy(edit: ClipEdit): ClipEdit {
  const pieces = keptPieces(edit);
  if (pieces.length === 0) return withCuts(edit, []);
  return withCuts(
    { ...edit, start_ms: pieces[0][0], end_ms: pieces[pieces.length - 1][1] },
    pieces.slice(1).map(([from], i) => ({ start_ms: pieces[i][1], end_ms: from }))
  );
}

/** The last place to begin at when `leave` milliseconds have to follow. */
function latestStart(edit: ClipEdit, leave: number): number {
  let need = leave;
  for (const [from, to] of keptPieces(edit).reverse()) {
    if (to - from >= need) return to - need;
    need -= to - from;
  }
  return edit.start_ms;
}

/** The first place to end at when `leave` milliseconds have to come before. */
function earliestEnd(edit: ClipEdit, leave: number): number {
  let need = leave;
  for (const [from, to] of keptPieces(edit)) {
    if (to - from >= need) return from + need;
    need -= to - from;
  }
  return edit.end_ms;
}

export const moveStart = (edit: ClipEdit, ms: number): ClipEdit => ({
  ...edit,
  start_ms: within(ms, 0, latestStart(edit, SHORTEST_KEPT_MS)),
});

export const moveEnd = (edit: ClipEdit, ms: number, durationMs: number): ClipEdit => ({
  ...edit,
  end_ms: within(ms, earliestEnd(edit, SHORTEST_KEPT_MS), durationMs),
});

/** The start or the end is put to `ms`; when that lies on the wrong side, the other one gives way. */
export function startAt(edit: ClipEdit, ms: number, durationMs: number): ClipEdit {
  const room = ms < edit.end_ms - SHORTEST_KEPT_MS ? edit : { ...edit, end_ms: durationMs };
  return tidy(moveStart(room, ms));
}

export function endAt(edit: ClipEdit, ms: number, durationMs: number): ClipEdit {
  const room = ms > edit.start_ms + SHORTEST_KEPT_MS ? edit : { ...edit, start_ms: 0 };
  return tidy(moveEnd(room, ms, durationMs));
}

/** Cuts that would leave nothing of it belong to another idea. */
const orWhole = (edit: ClipEdit): ClipEdit =>
  lengthOf(keptPieces(edit)) >= Math.min(SHORTEST_KEPT_MS, edit.end_ms - edit.start_ms)
    ? tidy(edit)
    : withCuts(edit, []);

/** The last seconds of the recording, or (null) all of it. Cuts inside of it stay. */
export function keepLast(edit: ClipEdit, secs: number | null, durationMs: number): ClipEdit {
  const start_ms = secs === null ? 0 : within(durationMs - secs * 1000, 0, durationMs);
  return orWhole({ ...edit, start_ms, end_ms: durationMs });
}

/**
 * Lets go of the length that was chosen: what was kept before comes back, with the cuts that
 * lay outside of it. `past`: the steps before, the newest last. The ones that are only
 * another of the `lengths` do not count. What else was changed since then stays.
 */
export function letGoOfLast(
  edit: ClipEdit,
  past: readonly ClipEdit[],
  lengths: readonly (number | null)[],
  durationMs: number
): ClipEdit {
  const isLength = (e: ClipEdit) => {
    const last = keptLast(e, durationMs);
    return typeof last === "number" && lengths.includes(last);
  };
  const before = [...past].reverse().find((e) => !isLength(e));
  if (!before) return keepLast(edit, null, durationMs);
  const { start_ms, end_ms, options } = before;
  const outside = options.cut_ranges.filter((c) => c.start_ms < edit.start_ms);
  return orWhole(withCuts({ ...edit, start_ms, end_ms }, [...outside, ...edit.options.cut_ranges]));
}

/** Which of these is in effect: seconds, null for all of it, undefined for neither. */
export function keptLast(edit: ClipEdit, durationMs: number): number | null | undefined {
  if (edit.end_ms !== durationMs) return undefined;
  return edit.start_ms === 0 ? null : (durationMs - edit.start_ms) / 1000;
}

/** Begins later, so that what is left plays for `ms` at most. */
export const keepTheEnd = (edit: ClipEdit, ms: number): ClipEdit =>
  tidy({
    ...edit,
    start_ms: Math.max(
      edit.start_ms,
      Math.ceil(latestStart(edit, Math.max(SHORTEST_KEPT_MS, ms * edit.options.speed)))
    ),
  });

/** Moves what is kept along the recording. Cuts stay where they are in the recording. */
export function slide(edit: ClipEdit, by: number, durationMs: number): ClipEdit {
  const step = within(by, -edit.start_ms, durationMs - edit.end_ms);
  return { ...edit, start_ms: edit.start_ms + step, end_ms: edit.end_ms + step };
}

/** Takes the piece between two places out. Null when too little would go, or be left. */
export function cutOut(edit: ClipEdit, a: number, b: number): ClipEdit | null {
  const start_ms = within(Math.min(a, b), edit.start_ms, edit.end_ms);
  const end_ms = within(Math.max(a, b), edit.start_ms, edit.end_ms);
  if (end_ms - start_ms < SHORTEST_CUT_MS) return null;
  const next = withCuts(edit, [...edit.options.cut_ranges, { start_ms, end_ms }]);
  return lengthOf(keptPieces(next)) >= SHORTEST_KEPT_MS ? tidy(next) : null;
}

export const putBack = (edit: ClipEdit, index: number): ClipEdit =>
  withCuts(
    edit,
    edit.options.cut_ranges.filter((_, i) => i !== index)
  );

/** Moves one edge of a cut, up to the next cut or to the end of what is kept. */
export function moveCut(
  edit: ClipEdit,
  index: number,
  edge: "start" | "end",
  ms: number
): ClipEdit {
  const cuts = edit.options.cut_ranges;
  const cut = cuts[index];
  const before = cuts[index - 1]?.end_ms ?? edit.start_ms;
  const after = cuts[index + 1]?.start_ms ?? edit.end_ms;
  const moved =
    edge === "start"
      ? { ...cut, start_ms: within(ms, before + SHORTEST_PIECE_MS, cut.end_ms - SHORTEST_CUT_MS) }
      : { ...cut, end_ms: within(ms, cut.start_ms + SHORTEST_CUT_MS, after - SHORTEST_PIECE_MS) };
  const next = withCuts(edit, cuts.map((c, i) => (i === index ? moved : c)));
  return lengthOf(keptPieces(next)) >= SHORTEST_KEPT_MS ? next : edit;
}

// --- The shape ---

export const shapeOf = (edit: Pick<ClipEdit, "options">): AspectPreset =>
  edit.options.crop?.aspect ?? "original";

export const withCrop = (edit: ClipEdit, crop: CropSettings | null): ClipEdit => ({
  ...edit,
  options: { ...edit.options, crop: crop?.aspect === "original" ? null : crop },
});

/**
 * Where the frame of this shape was for the game last: in one game the action is always at
 * the same place. `clips`: newest first. In the middle when there is none.
 */
export function frameOfGame(
  clips: readonly Pick<ClipRecord, "id" | "game_name" | "edit">[],
  clip: Pick<ClipRecord, "id" | "game_name">,
  aspect: AspectPreset
): CropSettings {
  for (const other of clips) {
    const crop = other.edit?.options.crop;
    if (other.id !== clip.id && other.game_name === clip.game_name && crop?.aspect === aspect) {
      return { ...crop };
    }
  }
  return { aspect, pan_x: 0.5, pan_y: 0.5 };
}
