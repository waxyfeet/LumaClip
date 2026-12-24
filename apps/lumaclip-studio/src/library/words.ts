// The sentences of the Library that are put together from figures.
import type { ClipRecord, StorageOutlook, TidiedClip, TidyReceipt, UnsavedRecordingsInfo } from "../types";
import { ownName, playedAt } from "../utils/clips";
import { dateOf, eveningOf } from "../utils/evenings";
import { count, formatBytes } from "../utils/format";

const GB = 1024 ** 3;

/** "38", "4.2", "0": for a figure one glances at. */
function gigabytes(bytes: number): string {
  const gb = bytes / GB;
  return gb < 9.95 ? String(Math.round(gb * 10) / 10) : String(Math.round(gb));
}

/** "38 of 50 GB"; "38 GB" when there is no limit. */
export const usedText = ({ used_bytes, cap_bytes }: StorageOutlook): string =>
  cap_bytes > 0 ? `${gigabytes(used_bytes)} of ${gigabytes(cap_bytes)} GB` : `${gigabytes(used_bytes)} GB`;

/** "2.1 GB", "340 MB" */
export const sizeText = (bytes: number): string =>
  bytes >= GB ? `${(bytes / GB).toFixed(1)} GB` : formatBytes(bytes).replace(/\.\d+ MB/, " MB");

/** 7, 40, 250: exact while it is few. */
function about(n: number): number {
  const step = n < 10 ? 1 : n < 100 ? 5 : 50;
  return Math.max(step, Math.round(n / step) * step);
}

const RULE = "the oldest clip without a star goes to the Recycle Bin";

/** What the storage rule does next, in one or two sentences. */
export function ruleText({ cap_bytes, room_for, over_count }: StorageOutlook): string {
  if (cap_bytes === 0) return "No limit is set.";
  if (over_count > 0) return `${count(over_count, "clip")} ${over_count === 1 ? "goes" : "go"} at the next save.`;
  if (room_for === null) return `When it is full, ${RULE}.`;
  if (room_for === 0) return `It is full: at the next save ${RULE}.`;
  return `Room for about ${about(room_for)} more. Then ${RULE}.`;
}

/** From this share of the limit on the clip that goes next is named. */
const NAMED_FROM = 0.8;
export const nextIsNear = ({ cap_bytes, used_bytes }: StorageOutlook): boolean =>
  cap_bytes > 0 && used_bytes >= cap_bytes * NAMED_FROM;

/** "Cloud Hopper, 2 October": enough to know which one it is. */
export function shortName(
  clip: Pick<ClipRecord, "title" | "game_name" | "created_at"> & { recorded_at: string | null },
  now: Date
): string {
  return `${ownName(clip) ?? clip.game_name}, ${dateOf(eveningOf(playedAt(clip)), now)}`;
}

const tidied = (clip: TidiedClip) => ({ ...clip, created_at: clip.recorded_at });

/** "3 clips went to the Recycle Bin to make room: Cloud Hopper, 2 October, and 2 more" */
export function receiptText({ removed, to_recycle_bin }: TidyReceipt, now: Date): string {
  const [first, ...rest] = removed;
  const what = count(removed.length, "clip");
  const how = to_recycle_bin
    ? `${what} went to the Recycle Bin to make room`
    : `${what} ${removed.length === 1 ? "was" : "were"} deleted for good, because the drive was nearly full`;
  return `${how}: ${shortName(tidied(first), now)}${rest.length > 0 ? `, and ${rest.length} more` : ""}`;
}

/** "1 recording is waiting to be saved (2.1 GB)" */
export const unsavedText = ({ count: n, total_bytes }: UnsavedRecordingsInfo): string =>
  `${count(n, "recording")} ${n === 1 ? "is" : "are"} waiting to be saved (${sizeText(total_bytes)})`;

/** Adds a receipt to those not read yet: of one kind they are told together. */
export function withReceipt(unread: readonly TidyReceipt[], next: TidyReceipt): TidyReceipt[] {
  // Entries whose file was gone already are no news about the storage rule.
  if (next.removed.length === 0) return [...unread];
  const same = unread.find((r) => r.to_recycle_bin === next.to_recycle_bin);
  if (!same) return [...unread, next];
  const both: TidyReceipt = {
    ...next,
    removed: [...same.removed, ...next.removed],
    freed_bytes: same.freed_bytes + next.freed_bytes,
    missing: same.missing + next.missing,
  };
  return unread.map((r) => (r === same ? both : r));
}
