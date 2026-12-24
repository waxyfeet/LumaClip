// Clips whose drive or folder cannot be reached right now: who they are and what to say.
import type { ClipRecord, DeleteClipOutcome, OfflineState, UnreachablePlace } from "../types";

/** The listed clips that cannot be reached right now, and where they are. */
export interface OfflineClips {
  /** Their ids, in list order. */
  ids: string[];
  /** Drives and shares that are away, each once, in the order first seen. */
  drives: string[];
  /** Folders that were not found on a drive that is there, each once. */
  folders: string[];
  /** How many of the clips are on those drives, and how many in those folders. */
  onDrives: number;
  inFolders: number;
  /** Size of the unstarred ones: the storage cap leaves them out. */
  unstarredBytes: number;
}

/** Where the clip `id` is when it cannot be reached right now, else null. */
export function unreachablePlaceOf(unreachable: OfflineState["clips"], id: string): UnreachablePlace | null {
  return Object.prototype.hasOwnProperty.call(unreachable, id) ? unreachable[id] : null;
}

/** Windows does not tell `F:\` from `f:\`: the same place written two ways is one place. */
const hasPlace = (places: string[], place: string) =>
  places.some((p) => p.toLowerCase() === place.toLowerCase());

export function summarizeOfflineClips(
  clips: ReadonlyArray<Pick<ClipRecord, "id" | "starred" | "file_size_bytes">>,
  unreachable: OfflineState["clips"]
): OfflineClips {
  const out: OfflineClips = { ids: [], drives: [], folders: [], onDrives: 0, inFolders: 0, unstarredBytes: 0 };
  for (const c of clips) {
    const where = unreachablePlaceOf(unreachable, c.id);
    if (!where) continue;
    out.ids.push(c.id);
    const places = where.is_drive ? out.drives : out.folders;
    if (!hasPlace(places, where.place)) places.push(where.place);
    if (where.is_drive) out.onDrives += 1;
    else out.inFolders += 1;
    if (!c.starred) out.unstarredBytes += Math.max(0, c.file_size_bytes || 0);
  }
  return out;
}

/** "F:\", "F:\ and G:\", or "3 locations": short enough for a heading. */
export function describeOfflinePlaces(locations: string[]): string {
  if (locations.length === 0) return "";
  if (locations.length === 1) return locations[0];
  if (locations.length === 2) return `${locations[0]} and ${locations[1]}`;
  return `${locations.length} locations`;
}

const clipCount = (n: number) => `${n} clip${n === 1 ? "" : "s"}`;

/**
 * The Library's notice about clips that cannot be reached and about a clips drive that is
 * away: a heading and what it means. Null when there is nothing to say.
 *
 * A drive that is away comes back by itself, and its clips are kept until it does. A
 * folder that is gone from a drive that is there is another matter, and the notice says
 * so: when a folder of that name exists again without the files (LumaClip makes one when
 * it saves a clip there), the clips count as deleted and leave the Library.
 */
export function offlineNotice(
  offline: OfflineClips,
  clipsDriveOffline: string | null | undefined
): { heading: string; body: string } | null {
  // One spelling of the drive throughout: the one the clips' own entries use, if any.
  const sameDrive = clipsDriveOffline
    ? offline.drives.find((d) => d.toLowerCase() === clipsDriveOffline.toLowerCase())
    : undefined;
  const clipsAreOnIt = sameDrive !== undefined;
  const clipsDrive = sameDrive ?? clipsDriveOffline ?? null;
  const drives = clipsDrive && !clipsAreOnIt ? [clipsDrive, ...offline.drives] : offline.drives;
  if (drives.length === 0 && offline.folders.length === 0) return null;

  const onlyDrives = offline.folders.length === 0;
  const onlyFolders = drives.length === 0;
  const heading = onlyDrives
    ? `${describeOfflinePlaces(drives)} ${drives.length === 1 ? "is" : "are"} not connected`
    : onlyFolders
      ? offline.folders.length === 1
        ? `Folder not found: ${offline.folders[0]}`
        : `${offline.folders.length} clip folders were not found`
      : "Some clips cannot be reached";

  const parts: string[] = [];
  if (offline.onDrives > 0) {
    const one = offline.onDrives === 1;
    // "there" only when the heading names one drive, and that is the one.
    const where = onlyDrives && drives.length === 1 ? "there" : `on ${describeOfflinePlaces(offline.drives)}`;
    parts.push(
      `${clipCount(offline.onDrives)} ${one ? "is" : "are"} stored ${where}. ${one ? "It stays" : "They stay"} in the Library and ${
        one ? "opens" : "open"
      } again once ${offline.drives.length === 1 ? "the drive is" : "the drives are"} back.`
    );
  }
  if (offline.inFolders > 0) {
    const one = offline.inFolders === 1;
    parts.push(
      onlyFolders && offline.folders.length === 1
        ? `${clipCount(offline.inFolders)} ${one ? "was" : "were"} saved there. The folder may have been moved, renamed or deleted: put it back and ${
            one ? "the clip opens" : "they open"
          } again.`
        : `${clipCount(offline.inFolders)} ${one ? "is" : "are"} in ${
            offline.folders.length === 1
              ? `a folder that was not found (${offline.folders[0]})`
              : `${offline.folders.length} folders that were not found`
          }: moved, renamed or deleted.`
    );
    // What happens next is not safe, and the user cannot see it coming. LumaClip makes
    // the clips folder itself in more than one place (saving a clip, the folder button,
    // reading settings that point straight at it), so no single cause is named as the
    // only one.
    parts.push(
      offline.folders.length === 1
        ? `If a folder of that name appears again without the files, ${
            one ? "this clip is" : "these clips are"
          } dropped from the Library. LumaClip can make one itself, for example when it saves a clip or opens the clips folder.`
        : "If one of those folders appears again without its files, the clips that were in it are dropped from the Library. LumaClip can make a folder itself, for example when it saves a clip or opens the clips folder."
    );
  }
  if (clipsDrive) {
    parts.push(
      `New clips are saved to ${clipsDrive}${
        clipsAreOnIt ? " too" : ""
      }. Saving a clip will fail until it is reconnected or another clips folder is chosen.`
    );
  }
  return { heading, body: parts.join(" ") };
}

/** What a clip's card says when its file cannot be reached: a short label and the detail. */
export function offlineBadge(where: UnreachablePlace): { label: string; detail: string } {
  return where.is_drive
    ? { label: "Not connected", detail: `The file is on ${where.place}, which is not connected right now` }
    : { label: "Folder not found", detail: `The folder was not found: ${where.place}` };
}

/** The question asked before a clip that cannot be reached is taken out of the Library. */
export function removeEntryQuestion(where: UnreachablePlace): string {
  return where.is_drive
    ? `Remove from Library? The file on ${where.place} is not deleted.`
    : "Remove from Library? No file is deleted: the folder was not found.";
}

/**
 * What to say after the user asked for a refresh of the Library. Said every time: a
 * refresh that changes nothing on screen otherwise looks like a button that does nothing.
 * `offline` is null when it could not be found out which clips can be reached.
 */
export function libraryRefreshMessage(total: number, removed: number, offline: OfflineClips | null): string {
  const removedPart =
    removed > 0
      ? `Removed ${clipCount(removed)} whose ${removed === 1 ? "file was" : "files were"} deleted. `
      : "";
  if (!offline) {
    return `${removedPart}The Library was read again (${clipCount(total)}), but LumaClip could not check which drives are connected.`;
  }
  if (offline.ids.length > 0) {
    const n = clipCount(offline.ids.length);
    if (offline.folders.length === 0) {
      const one = offline.drives.length === 1;
      return `${removedPart}${describeOfflinePlaces(offline.drives)} ${one ? "is" : "are"} not connected: ${n} cannot be opened until ${
        one ? "it is" : "they are"
      } back.`;
    }
    if (offline.drives.length === 0) {
      return `${removedPart}${n} cannot be opened: ${
        offline.folders.length === 1
          ? `the folder ${offline.folders[0]} was not found`
          : `${offline.folders.length} folders were not found`
      }.`;
    }
    return `${removedPart}${n} cannot be opened: their drive is not connected or their folder was not found.`;
  }
  if (removed > 0) return removedPart.trim();
  return total === 0 ? "Library is up to date: no clips yet." : `Library is up to date: ${clipCount(total)}.`;
}

/**
 * The same, when the question about the drives has not been answered after a few seconds
 * (a share that is switched off keeps Windows waiting): the list itself is already read.
 */
export function libraryRefreshPendingMessage(total: number, removed: number): string {
  const removedPart =
    removed > 0
      ? `Removed ${clipCount(removed)} whose ${removed === 1 ? "file was" : "files were"} deleted. `
      : "";
  return `${removedPart}The Library was read again (${clipCount(total)}). LumaClip is still checking which drives are connected.`;
}

/** What to say after a delete was asked for in the Library. */
export function deleteClipMessage(title: string, outcome: DeleteClipOutcome): string {
  switch (outcome.result) {
    case "deleted":
      return `Deleted "${title}".`;
    case "entry_removed":
      return outcome.place.is_drive
        ? `Removed "${title}" from the Library. Its file was not deleted: ${outcome.place.place} is not connected.`
        : `Removed "${title}" from the Library. No file was deleted: its folder was not found.`;
    case "place_is_back":
      return `Nothing was removed: the place "${title}" was saved in can be reached again. Use the trash button once more if you want the clip deleted.`;
    case "place_is_away":
      return outcome.place.is_drive
        ? `Nothing was deleted: "${title}" is on ${outcome.place.place}, which is not connected. Use the trash button once more to take it out of the Library only.`
        : `Nothing was deleted: the folder of "${title}" was not found. Use the trash button once more to take it out of the Library only.`;
    case "not_found":
      return `"${title}" was already gone from the Library.`;
  }
}

/** What to say after the clips that cannot be reached were taken out of the Library. */
export function removeOfflineMessage(asked: number, removed: number): string {
  if (removed <= 0) {
    return `Nothing was removed: ${
      asked === 1 ? "that clip" : "those clips"
    } can be reached again or ${asked === 1 ? "was" : "were"} already gone from the Library.`;
  }
  if (removed < asked) {
    const rest =
      asked - removed === 1
        ? "the other can be reached again or was already gone"
        : "the rest can be reached again or were already gone";
    return `Removed ${removed} of ${clipCount(asked)} from the Library; ${rest}. No file was deleted.`;
  }
  return `Removed ${clipCount(removed)} from the Library. No file was deleted.`;
}
