// The sentences of the Library that are put together from figures.
import type {
  ClipRecord,
  DeleteBatch,
  NotDeleted,
  StorageOutlook,
  TidiedClip,
  TidyReceipt,
  UnsavedRecordingsInfo,
} from "../types";
import { ownName, playedAt } from "../utils/clips";
import { dateOf, eveningOf } from "../utils/evenings";
import { about, count, formatBytes } from "../utils/format";
import { placeName } from "../utils/offline";

const GB = 1024 ** 3;

/** "38", "4.2", "0": for a figure one glances at. */
function gigabytes(bytes: number): string {
  const gb = bytes / GB;
  return gb < 9.95 ? String(Math.round(gb * 10) / 10) : String(Math.round(gb));
}

/** " on D:", when there are clips on other drives too: the figures are not about those. */
export const onDrive = ({ elsewhere, drive }: StorageOutlook): string =>
  elsewhere > 0 && drive ? ` on ${placeName(drive.replace(/\\+$/, ""))}` : "";

/** "38 of 50 GB": what counts toward the limit; without a limit all clips, "38 GB". */
export function usedText(outlook: StorageOutlook): string {
  const { used_bytes, starred_bytes, cap_bytes } = outlook;
  const used =
    cap_bytes > 0 ? `${gigabytes(used_bytes)} of ${gigabytes(cap_bytes)}` : gigabytes(used_bytes + starred_bytes);
  return `${used} GB${onDrive(outlook)}`;
}

/** "2.1 GB", "340 MB" */
export const sizeText = (bytes: number): string =>
  bytes >= GB ? `${(bytes / GB).toFixed(1)} GB` : formatBytes(bytes).replace(/\.\d+ MB/, " MB");

/** Why the storage rule deletes for good what goes next. Null: the Recycle Bin takes it. */
export function whyForGood({ for_good, over_count }: StorageOutlook): string | null {
  if (for_good === "no_bin") return "that drive has no Recycle Bin";
  if (for_good === null) return null;
  return over_count > 0 ? "the drive is nearly full" : "the drive will be nearly full by then";
}

const BE = { goes: "is", go: "are", "would go": "would be" } as const;

/**
 * What becomes of the clips that the storage rule takes next, from the verb on: "go to the
 * Recycle Bin", "are deleted for good: the drive is nearly full", "go, 2 of them for good: ...".
 */
export function howTheyGo(outlook: StorageOutlook, go: keyof typeof BE): string {
  const why = whyForGood(outlook);
  if (why === null) return `${go} to the Recycle Bin`;
  return outlook.over_for_good < outlook.over_count
    ? `${go}, ${outlook.over_for_good} of them for good: ${why}`
    : `${BE[go]} deleted for good: ${why}`;
}

/** What the storage rule does next, in one or two sentences. */
export function ruleText(outlook: StorageOutlook): string {
  const { cap_bytes, used_bytes, room_for, over_count: n, next_ids } = outlook;
  if (cap_bytes === 0) return "No limit is set.";
  if (used_bytes >= cap_bytes && next_ids.length === 0) return "It is full, but these clips are too new to go.";
  if (n > 0) return `At the next save ${count(n, "clip")} ${howTheyGo(outlook, n === 1 ? "goes" : "go")}.`;
  const rule = `the oldest clip without a star ${howTheyGo(outlook, "goes")}.`;
  if (room_for === null) return `When it is full, ${rule}`;
  if (room_for === 0) return `It is full. At the next save ${rule}`;
  return `Room for about ${about(room_for).toLocaleString("en")} more. Then ${rule}`;
}

/** Said above the list of the clips that go next. */
export function nextText(outlook: StorageOutlook): string {
  const { over_count: n, starred_bytes, elsewhere } = outlook;
  const when = n > 0 ? "At the next save" : "When the limit is reached,";
  const [which, go] = n > 1 ? ([`first ${n}`, "go"] as const) : (["first of these", "goes"] as const);
  const doNotCount = starred_bytes > 0 ? `, and their ${sizeText(starred_bytes)} do not count` : "";
  const others = elsewhere > 0 ? " Clips on other drives stay as they are." : "";
  return `${when} the ${which} ${howTheyGo(outlook, go)}. Clips with a star stay${doNotCount}.${others}`;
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
export function receiptText({ removed }: TidyReceipt, now: Date): string {
  const [first, ...rest] = removed;
  const n = removed.length;
  const forGood = removed.filter((c) => c.for_good).length;
  const deleted = `${count(n, "clip")} ${n === 1 ? "was" : "were"} deleted`;
  const how =
    forGood === 0
      ? `${count(n, "clip")} went to the Recycle Bin to make room`
      : forGood === n
        ? `${deleted} for good to make room`
        : `${deleted} to make room, ${forGood} of them for good`;
  return `${how}: ${shortName(tidied(first), now)}${rest.length > 0 ? `, and ${rest.length} more` : ""}`;
}

/** What becomes of the clips that Undo can still bring back. */
export function goingText({ undo_count: n, for_good_count: forGood }: DeleteBatch): string {
  const clips = count(n, "clip");
  if (forGood === 0) return `${clips} ${n === 1 ? "goes" : "go"} to the Recycle Bin.`;
  if (forGood === n) return `${clips} will be deleted for good: that drive has no Recycle Bin.`;
  return `${clips} will be deleted, ${forGood} of them for good: that drive has no Recycle Bin.`;
}

/** So many clips are named for each reason. */
const NAMED = 2;

/** Clips that were to be deleted and are still there, all in one notice. */
export function keptText(kept: readonly NotDeleted[]): string {
  if (kept.length === 1) return `"${kept[0].title}" was not deleted: ${kept[0].reason}.`;
  const named = (titles: string[]) => {
    const more = titles.length - NAMED;
    const names = titles.slice(0, NAMED).map((title) => `"${title}"`);
    return more > 0 ? `${names.join(", ")} and ${more} more` : names.join(" and ");
  };
  const reasons = [...new Set(kept.map((k) => k.reason))].map(
    (reason) => `${named(kept.filter((k) => k.reason === reason).map((k) => k.title))}: ${reason}.`
  );
  return `${count(kept.length, "clip")} were not deleted. ${reasons.join(" ")}`;
}

/** "1 recording is waiting to be saved (2.1 GB)" */
export const unsavedText = ({ count: n, total_bytes }: UnsavedRecordingsInfo): string =>
  `${count(n, "recording")} ${n === 1 ? "is" : "are"} waiting to be saved (${sizeText(total_bytes)})`;

/** What the storage rule did since somebody read it last. Null: nothing was deleted. */
export function withReceipt(unread: TidyReceipt | null, next: TidyReceipt): TidyReceipt | null {
  // Entries whose file was gone already, and ones that came back, are no news about the rule.
  if (next.removed.length === 0) return unread;
  if (!unread) return next;
  return {
    removed: [...unread.removed, ...next.removed],
    freed_bytes: unread.freed_bytes + next.freed_bytes,
    to_recycle_bin: unread.to_recycle_bin && next.to_recycle_bin,
    missing: unread.missing + next.missing,
    over_bytes: next.over_bytes,
    came_back: [...unread.came_back, ...next.came_back],
  };
}
