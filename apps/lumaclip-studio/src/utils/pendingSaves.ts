// What the window knows about saves that are under way or were over a moment ago: the
// "Saving..." card in the Library, the busy Save Replay button, the mark on a clip that
// has just come in. No imports besides types, and no clock of its own (the time is always
// passed in), so that tests/pendingSaves.test.mjs can load and run it as it is.
//
// Every function that changes the list gives back the list it was given when nothing
// changed, so that a caller can tell by identity.
import type { SaveInProgress, SaveKind } from "../types";

/** A save the window knows about. */
export interface PendingSave {
  id: string;
  kind: SaveKind;
  /** Empty when the window only heard of the save's end. */
  gameName: string;
  /** When the window learned of it. */
  startedAtMs: number;
  /** When it was over; null while it is under way. */
  endedAtMs: number | null;
  /** The clip it made; null while it is under way, and when it made none. */
  clipId: string | null;
  /**
   * When its clip was first in the clip list; null until then. From then on the save has
   * no card, whatever becomes of the clip (it may be deleted a moment later).
   */
  listedAtMs: number | null;
  /**
   * When its clip was first in front of the user: listed, the Library on screen, the
   * window in use. Null until then. The "New" mark is counted from here. This is about
   * the Library as a whole, not the clip's card: a card that a filter or a search leaves
   * out, or that is scrolled out of view, counts as shown all the same.
   */
  shownAtMs: number | null;
}

/**
 * A save that the recorder no longer lists and whose end the window never heard is taken
 * to be over once the window has known it for this long. Shorter, and a status that was
 * read just before the save started would end the save it does not know about yet.
 */
export const MISSED_END_AFTER_MS = 5_000;
/**
 * How long a save that is over keeps its "Saving..." card while its clip is not in the
 * list yet. The list is read again right after a save; this is for the read that fails.
 */
export const WAIT_FOR_LIST_MS = 15_000;
/** How long a clip stays marked as new once it has been in front of the user. */
export const NEW_CLIP_MS = 12_000;
/**
 * How long a clip that has not been in front of the user yet stays marked as new. Clips
 * saved from inside a game are looked at when the game is over; a day covers that. All of
 * this is the memory of a window that was open during the save (behind the game, or
 * minimised): a window opened afterwards starts with nothing to mark.
 */
export const UNSEEN_CLIP_MS = 24 * 60 * 60 * 1000;
/**
 * How long a save that is over is remembered at the least. As long as it is, a status
 * that was read while it was still under way cannot bring it back.
 */
export const REMEMBER_ENDED_MS = 30_000;

/** The recorder said a save has started. */
export function saveStarted(
  pending: PendingSave[],
  save: SaveInProgress,
  nowMs: number
): PendingSave[] {
  if (pending.some((p) => p.id === save.save_id)) return pending;
  return [
    ...pending,
    {
      id: save.save_id,
      kind: save.kind,
      gameName: save.game_name,
      startedAtMs: nowMs,
      endedAtMs: null,
      clipId: null,
      listedAtMs: null,
      shownAtMs: null,
    },
  ];
}

/**
 * The recorder said a save is over; `clipId` is the clip it made, null when it made none.
 * A save the window never saw start is remembered as over all the same (it may still be
 * waiting for its clip to be listed, and a late status must not show it as under way).
 */
export function saveEnded(
  pending: PendingSave[],
  saveId: string,
  clipId: string | null,
  nowMs: number
): PendingSave[] {
  const known = pending.find((p) => p.id === saveId);
  if (!known) {
    return [
      ...pending,
      {
        id: saveId,
        kind: "replay",
        gameName: "",
        startedAtMs: nowMs,
        endedAtMs: nowMs,
        clipId,
        listedAtMs: null,
        shownAtMs: null,
      },
    ];
  }
  if (known.endedAtMs === null) {
    return pending.map((p) => (p.id === saveId ? { ...p, endedAtMs: nowMs, clipId } : p));
  }
  // Over already. That is either this same message again, or an end the window worked out
  // for itself from the recorder's status (`savesSeenInStatus`), which could not know the
  // clip: the status can get here a moment before the message does. Then the clip is
  // taken from the message.
  if (known.clipId !== null || clipId === null) return pending;
  return pending.map((p) => (p.id === saveId ? { ...p, clipId } : p));
}

/**
 * Brings the list in line with the saves the recorder says are under way (`inProgress`,
 * from its status). A save the window did not know is added: the window was opened, or
 * reloaded, while it ran. A save the window still shows as under way that the recorder
 * no longer lists has ended without the window hearing of it: `missedEnds` counts those,
 * and the caller should read the clip list again, since such a save may have made a clip.
 */
export function savesSeenInStatus(
  pending: PendingSave[],
  inProgress: readonly SaveInProgress[],
  nowMs: number
): { pending: PendingSave[]; missedEnds: number } {
  let next = pending;
  for (const save of inProgress) next = saveStarted(next, save, nowMs);
  const listed = new Set(inProgress.map((s) => s.save_id));
  let missedEnds = 0;
  const checked = next.map((p) => {
    if (p.endedAtMs !== null || listed.has(p.id)) return p;
    if (nowMs - p.startedAtMs < MISSED_END_AFTER_MS) return p;
    missedEnds += 1;
    return { ...p, endedAtMs: nowMs, clipId: null };
  });
  return { pending: missedEnds > 0 ? checked : next, missedEnds };
}

/**
 * The clip list as it is now (`listedClipIds`): remembers for each save whether its clip
 * has been in the list, and whether it has been in front of the user. `inFront` says
 * whether it is right now: the Library on screen and the window in use.
 */
export function clipsListed(
  pending: PendingSave[],
  listedClipIds: ReadonlySet<string>,
  inFront: boolean,
  nowMs: number
): PendingSave[] {
  let changed = false;
  const next = pending.map((p) => {
    if (p.clipId === null || !listedClipIds.has(p.clipId)) return p;
    const listedAtMs = p.listedAtMs ?? nowMs;
    const shownAtMs = p.shownAtMs ?? (inFront ? nowMs : null);
    if (listedAtMs === p.listedAtMs && shownAtMs === p.shownAtMs) return p;
    changed = true;
    return { ...p, listedAtMs, shownAtMs };
  });
  return changed ? next : pending;
}

/**
 * Forgets the saves that have nothing left to show: over for a while, and their clip, if
 * they made one, no longer marked as new.
 */
export function forgetOldSaves(pending: PendingSave[], nowMs: number): PendingSave[] {
  const kept = pending.filter((p) => {
    if (p.endedAtMs === null || nowMs - p.endedAtMs < REMEMBER_ENDED_MS) return true;
    return p.clipId !== null && clipIsNew(p, nowMs);
  });
  return kept.length === pending.length ? pending : kept;
}

/** Whether the clip of a save that is over still counts as new. */
function clipIsNew(p: PendingSave, nowMs: number): boolean {
  if (p.endedAtMs === null) return false;
  return p.shownAtMs === null
    ? nowMs - p.endedAtMs < UNSEEN_CLIP_MS
    : nowMs - p.shownAtMs < NEW_CLIP_MS;
}

/**
 * The saves that get a "Saving..." card: those under way, and those that are over and
 * whose clip has not been in the list yet (`listedClipIds` is the list on screen). Never
 * a save whose clip is listed, so a clip is never on screen twice; and never again once
 * its clip has been listed, so deleting a clip does not bring its card back.
 */
export function savesToShow(
  pending: readonly PendingSave[],
  listedClipIds: ReadonlySet<string>,
  nowMs: number
): PendingSave[] {
  return pending
    .filter((p) => {
      if (p.endedAtMs === null) return true;
      if (p.clipId === null || p.listedAtMs !== null || listedClipIds.has(p.clipId)) {
        return false;
      }
      return nowMs - p.endedAtMs < WAIT_FOR_LIST_MS;
    })
    // Newest first, like the clips they turn into.
    .reverse();
}

/**
 * The clips to mark as new: saved a moment ago, or saved while nobody was looking (the
 * window behind a game, minimised, or showing the editor). Such a clip keeps its mark
 * until it has been in front of the user for a few seconds. Clips saved while there was
 * no window (closed to the tray) are not in here: nothing remembers their saves.
 */
export function newClipIds(pending: readonly PendingSave[], nowMs: number): Set<string> {
  const ids = new Set<string>();
  for (const p of pending) {
    if (p.clipId !== null && clipIsNew(p, nowMs)) ids.add(p.clipId);
  }
  return ids;
}

/** Whether a replay is being saved right now (the Save Replay button is busy then). */
export function replaySaveUnderWay(pending: readonly PendingSave[]): boolean {
  return pending.some((p) => p.endedAtMs === null && p.kind === "replay");
}

/** What kind of save made this clip, when the window still remembers that save. */
export function kindOfSavedClip(
  pending: readonly PendingSave[],
  clipId: string
): SaveKind | null {
  return pending.find((p) => p.clipId === clipId)?.kind ?? null;
}

/**
 * Whether a save's card belongs in the Library as it is filtered right now. Only what is
 * known before the clip exists can be matched: its game. Under "HDR" and "Starred" it is
 * left out (not known yet, and never starred). A replay being saved is still shown by
 * the Save Replay button then; a recording being saved has only its notices.
 */
export function pendingSaveMatchesView(
  save: PendingSave,
  selectedFilter: string,
  search: string
): boolean {
  if (selectedFilter === "hdr" || selectedFilter === "starred") return false;
  if (selectedFilter !== "all" && save.gameName !== selectedFilter) return false;
  const q = search.trim().toLowerCase();
  return q === "" || save.gameName.toLowerCase().includes(q);
}

/** "Saving replay..." */
export function savingMessage(kind: SaveKind): string {
  return kind === "recording" ? "Saving recording..." : "Saving replay...";
}

/** The notice for a clip that was saved: "Replay saved: Elden Ring (120.0s)". */
export function savedMessage(kind: SaveKind, gameName: string, durationMs: number): string {
  const what = kind === "recording" ? "Recording saved" : "Replay saved";
  return `${what}: ${gameName} (${(durationMs / 1000).toFixed(1)}s)`;
}
