// What a clip is about: when it was played, which moment it is for, what it is called.
import type { ClipRecord } from "../types";

/** A clip, or a screenshot: that is made when it is taken. */
export type Played = Pick<ClipRecord, "created_at"> & Partial<Pick<ClipRecord, "recorded_at">>;

/** When it was played. For an edit or a recovered recording that is not when it was made. */
export const playedAt = (clip: Played): Date =>
  new Date(clip.recorded_at ?? clip.created_at);

/** A replay is saved a moment after what it is for. */
const MOMENT_BEFORE_REPLAY_END_MS = 4000;

type MomentFacts = Pick<ClipRecord, "duration_ms" | "moment_ms" | "markers" | "origin">;

/**
 * The place in the clip that it is about, in milliseconds: the one set by hand, else the
 * last mark the user made, else a little before the end of a replay, else the middle. The same rule as
 * `ClipRecord::moment` in crates/lumaclip-core/src/db.rs, which the picture is taken by.
 */
export function momentOf(clip: MomentFacts): number {
  const last = Math.max(0, clip.duration_ms - 1);
  if (clip.moment_ms !== null) return Math.min(clip.moment_ms, last);
  const marks = clip.markers
    .filter((m) => m.kind === "manual_pin" && m.timestamp_ms <= last)
    .map((m) => m.timestamp_ms);
  if (marks.length > 0) return Math.max(...marks);
  return clip.origin === "replay" && clip.duration_ms > 2 * MOMENT_BEFORE_REPLAY_END_MS
    ? clip.duration_ms - MOMENT_BEFORE_REPLAY_END_MS
    : Math.floor(clip.duration_ms / 2);
}

const MONTHS = "Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec";
/** With the seconds for a screenshot. */
const AUTOMATIC_ENDING = new RegExp(`^(?: — (?:${MONTHS}) \\d{2} \\d{2}:\\d{2}(?::\\d{2})?)?$`);

/**
 * The name the user gave it; null while it has only the one LumaClip made up. The catalogue
 * tells it the same way (`is_automatic_title` in db.rs).
 */
export function ownName(clip: Pick<ClipRecord, "title" | "game_name">): string | null {
  const title = clip.title.trim();
  // An edit of an edit was called "... (Trim) (Trim)".
  const whole = title.replace(/(?:\s*\(Trim\))+$/, "");
  const automatic =
    whole === "" ||
    (whole.startsWith(clip.game_name) && AUTOMATIC_ENDING.test(whole.slice(clip.game_name.length)));
  return automatic ? null : title;
}

/**
 * The name LumaClip gives a clip ("Hades II — Dec 25 21:04"), for when the user empties
 * the field: the same as `finalize_saved_clip` in the recorder makes.
 */
export function automaticName(clip: Played & Pick<ClipRecord, "game_name">): string {
  const at = playedAt(clip);
  const two = (n: number) => String(n).padStart(2, "0");
  const month = MONTHS.split("|")[at.getMonth()];
  return `${clip.game_name} — ${month} ${two(at.getDate())} ${two(at.getHours())}:${two(at.getMinutes())}`;
}
