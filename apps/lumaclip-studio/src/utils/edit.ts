// The editor's work on a clip: what is kept of it. Pure rules; the recording itself is
// never changed by an edit, so every time in here is a time of the recording.
import type { ClipEdit, ClipRecord } from "../types";

type Kept = Pick<ClipEdit, "start_ms" | "end_ms" | "options">;

/** The pieces that are kept, in order, as [from, to] in milliseconds. */
export function keptPieces({ start_ms, end_ms, options }: Kept): [number, number][] {
  const pieces: [number, number][] = [];
  let from = start_ms;
  for (const cut of [...options.cut_ranges].sort((a, b) => a.start_ms - b.start_ms)) {
    if (cut.end_ms <= from || cut.start_ms >= end_ms) continue;
    if (cut.start_ms > from) pieces.push([from, cut.start_ms]);
    from = Math.max(from, cut.end_ms);
  }
  if (from < end_ms) pieces.push([from, end_ms]);
  return pieces;
}

/** How long the result plays, at the speed chosen. */
export const keptMs = (edit: Kept): number =>
  keptPieces(edit).reduce((ms, [from, to]) => ms + to - from, 0) / (edit.options.speed || 1);

/** The edit that is kept with a clip; null when there is none or it was made for another file. */
export function editOf(
  clip: Pick<ClipRecord, "edit" | "file_size_bytes" | "duration_ms">
): ClipEdit | null {
  const { edit } = clip;
  if (!edit?.stamp) return null;
  return edit.stamp.file_size_bytes === clip.file_size_bytes &&
    edit.stamp.duration_ms === clip.duration_ms
    ? edit
    : null;
}
