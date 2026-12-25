// Clips whose drive or folder cannot be reached right now: who they are and what to say.
//
// A drive that is away comes back by itself, and its clips wait for it. A folder that is
// gone from a drive that is there was moved, renamed or deleted: somebody has to put it
// back. The words keep the two apart.
import type { ClipRecord, OfflineState, UnreachablePlace } from "../types";
import { count } from "./format";

/** The listed clips that cannot be reached right now, and where they are. */
export interface OfflineClips {
  /** Their ids, in list order. */
  ids: string[];
  /** Drives and shares that are away, each once, in the order first seen. */
  drives: string[];
  /** Folders that were not found on a drive that is there, each once. */
  folders: string[];
}

/** Where the clip `id` is when it cannot be reached right now, else null. */
export const unreachablePlaceOf = (
  unreachable: OfflineState["clips"],
  id: string
): UnreachablePlace | null => (Object.hasOwn(unreachable, id) ? unreachable[id] : null);

/** Windows does not tell `F:\` from `f:\`: the same place written two ways is one place. */
const hasPlace = (places: string[], place: string) =>
  places.some((p) => p.toLowerCase() === place.toLowerCase());

export function summarizeOfflineClips(
  clips: readonly Pick<ClipRecord, "id">[],
  unreachable: OfflineState["clips"]
): OfflineClips {
  const out: OfflineClips = { ids: [], drives: [], folders: [] };
  for (const c of clips) {
    const where = unreachablePlaceOf(unreachable, c.id);
    if (!where) continue;
    out.ids.push(c.id);
    const places = where.is_drive ? out.drives : out.folders;
    if (!hasPlace(places, where.place)) places.push(where.place);
  }
  return out;
}

/** "F:" as people call it; a share or a folder with its whole path. */
export const placeName = (place: string): string =>
  /^[a-z]:\\?$/i.test(place) ? place.slice(0, 2).toUpperCase() : place;

/** "F:", "F: and G:", "3 drives". */
export function placesText(places: readonly string[], many: string): string {
  if (places.length > 2) return `${places.length} ${many}`;
  return places.map(placeName).join(" and ");
}

const are = (n: number) => (n === 1 ? "is" : "are");

/** What stands under the picture of a clip that is away. */
export const awayText = (where: UnreachablePlace): string =>
  where.is_drive
    ? `On ${placeName(where.place)}, which is not connected`
    : `Folder not found: ${where.place}`;

/** Said when something was to be done with a clip that is away. */
export const awaySentence = (where: UnreachablePlace): string =>
  where.is_drive
    ? `This clip is on ${placeName(where.place)}, which is not connected.`
    : `The folder of this clip was not found: ${where.place}`;

/** The line above the evenings about clips that are away; null when all are there. */
export function awayLine({ ids, drives, folders }: OfflineClips): string | null {
  if (ids.length === 0) return null;
  const clips = count(ids.length, "clip");
  const [they, them] = ids.length === 1 ? ["It opens", "it opens"] : ["They open", "they open"];
  if (folders.length === 0) {
    const back = drives.length === 1 ? "the drive is back" : "the drives are back";
    return `${clips} ${are(ids.length)} on ${placesText(drives, "drives")}, which ${are(
      drives.length
    )} not connected. ${they} again when ${back}.`;
  }
  if (drives.length === 0) {
    const [was, it] = folders.length === 1 ? ["was", "the folder"] : ["were", "the folders"];
    return `${clips} cannot be opened: ${placesText(folders, "folders")} ${was} not found. Put ${it} back, with the clips inside, and ${them} again.`;
  }
  return `${clips} cannot be opened: ${placesText(drives, "drives")} ${are(
    drives.length
  )} not connected, and ${placesText(folders, "folders")} ${folders.length === 1 ? "was" : "were"} not found.`;
}

/** Said when the drive that new clips go to is away. */
export const clipsDriveLine = (place: string): string =>
  `${placeName(place)} is not connected, so new clips cannot be saved.`;

/** The question before clips that are away are taken out of the Library. */
export function takeOutQuestion({ ids, drives, folders }: OfflineClips) {
  const one = ids.length === 1;
  const files = one ? "Its file stays" : "Their files stay";
  const where = folders.length === 0 ? `${files} on ${placesText(drives, "drives")}.` : "No file is deleted.";
  return {
    title: `Take ${count(ids.length, "clip")} out of the Library?`,
    text: `${where} The Library forgets ${
      one ? "the clip with its name, star and marks" : "the clips with their names, stars and marks"
    }, also when ${folders.length === 0 ? "the drive" : "the place"} is there again.`,
    yes: one ? "Take it out" : "Take them out",
    danger: true,
  };
}

const goneText = (removed: number) =>
  removed > 0
    ? `${count(removed, "clip")} left the Library: ${removed === 1 ? "its file is" : "their files are"} gone. `
    : "";

/**
 * What to say after the user asked for a refresh. Said every time: a refresh that changes
 * nothing on screen otherwise looks like a key that does nothing. `offline` is null when it
 * could not be found out which clips can be reached, "asking" when Windows has not answered
 * yet (a share that is switched off keeps it waiting).
 */
export function refreshedMessage(
  total: number,
  removed: number,
  offline: OfflineClips | null | "asking"
): string {
  const gone = goneText(removed);
  if (offline === "asking") return `${gone}Up to date: ${count(total, "clip")}. Windows is still looking for a drive.`;
  if (offline === null) {
    return `${gone}The list is up to date: ${count(total, "clip")}. Which drives are connected could not be checked.`;
  }
  const away = awayLine(offline);
  if (away) return gone + away;
  return gone.trim() || (total === 0 ? "Up to date: no clips yet." : `Up to date: ${count(total, "clip")}.`);
}

/** What to say after clips that are away were taken out of the Library. */
export function takenOutMessage(asked: number, removed: number): string {
  if (removed <= 0) return `Nothing was taken out: ${asked === 1 ? "the clip" : "the clips"} can be reached again.`;
  if (removed < asked) {
    return `${removed} of ${count(asked, "clip")} taken out of the Library. The rest can be reached again.`;
  }
  return `${count(removed, "clip")} taken out of the Library. No file was deleted.`;
}
