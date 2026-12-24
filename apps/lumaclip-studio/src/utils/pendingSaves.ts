// What the window knows about saves that are under way or were over a moment ago: the
// "Saving" card in the Library. It has no clock of its own: the time is always passed in,
// so that tests can say what time it is.
//
// Every function that changes the list gives back the list it was given when nothing
// changed, so that a caller can tell by identity.
import type { SaveInProgress, SaveKind } from "../types";
import { clock } from "./format";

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
   * It has a card in the Library: from its start until its clip is in the list. Never
   * again after that, whatever becomes of the clip (it may be deleted a moment later).
   */
  card: boolean;
}

/**
 * A save that the recorder no longer lists and whose end the window never heard is taken
 * to be over once the window has known it for this long. Shorter, and a status that was
 * read just before the save started would end the save it does not know about yet.
 */
export const MISSED_END_AFTER_MS = 5_000;
/**
 * How long a save that is over keeps its card while its clip is not in the list yet. The
 * list is read again right after a save; this is for the read that fails.
 */
export const WAIT_FOR_LIST_MS = 15_000;
/**
 * How long a save that is over is remembered. As long as it is, a status that was read
 * while it was still under way cannot bring it back.
 */
export const REMEMBER_ENDED_MS = 30_000;

/** The recorder said a save has started. */
export function saveStarted(
  pending: PendingSave[],
  save: SaveInProgress,
  nowMs: number
): PendingSave[] {
  if (pending.some((p) => p.id === save.save_id)) return pending;
  const started = { startedAtMs: nowMs, endedAtMs: null, clipId: null, card: true };
  return [...pending, { id: save.save_id, kind: save.kind, gameName: save.game_name, ...started }];
}

/**
 * The recorder said a save is over; `clipId` is the clip it made, null when it made none.
 * A save the window never saw start is remembered as over all the same: a late status must
 * not show it as under way.
 */
export function saveEnded(
  pending: PendingSave[],
  saveId: string,
  clipId: string | null,
  nowMs: number
): PendingSave[] {
  const known = pending.find((p) => p.id === saveId);
  if (!known) {
    const ended = { startedAtMs: nowMs, endedAtMs: nowMs, clipId, card: false };
    return [...pending, { id: saveId, kind: "replay", gameName: "", ...ended }];
  }
  if (known.endedAtMs === null) {
    return pending.map((p) =>
      p.id === saveId ? { ...p, endedAtMs: nowMs, clipId, card: clipId !== null } : p
    );
  }
  // Over already. That is either this same message again, or an end the window worked out
  // for itself from the recorder's status (`savesSeenInStatus`), which could not know the
  // clip: the status can get here a moment before the message does. Then the clip is
  // taken from the message.
  if (known.clipId !== null || clipId === null) return pending;
  return pending.map((p) => (p.id === saveId ? { ...p, clipId, card: true } : p));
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
    return { ...p, endedAtMs: nowMs, card: false };
  });
  return { pending: missedEnds > 0 ? checked : next, missedEnds };
}

/** The clip list as it is now: a save whose clip is in it has no card any more. */
export function clipsListed(
  pending: PendingSave[],
  isListed: (clipId: string) => boolean
): PendingSave[] {
  const done = (p: PendingSave) => p.card && p.clipId !== null && isListed(p.clipId);
  return pending.some(done) ? pending.map((p) => (done(p) ? { ...p, card: false } : p)) : pending;
}

/** Forgets the saves that have been over for a while, and first the cards of those that never came. */
export function forgetOldSaves(pending: PendingSave[], nowMs: number): PendingSave[] {
  const over = (p: PendingSave, ms: number) => p.endedAtMs !== null && nowMs - p.endedAtMs >= ms;
  const kept = pending.filter((p) => !over(p, REMEMBER_ENDED_MS));
  if (kept.some((p) => p.card && over(p, WAIT_FOR_LIST_MS))) {
    return kept.map((p) => (p.card && over(p, WAIT_FOR_LIST_MS) ? { ...p, card: false } : p));
  }
  return kept.length === pending.length ? pending : kept;
}

/** The saves that have a card, newest first, like the clips they turn into. */
export const savesToShow = (pending: readonly PendingSave[]): PendingSave[] =>
  pending.filter((p) => p.card).reverse();

/** Whether a replay is being saved right now. */
export const replaySaveUnderWay = (pending: readonly PendingSave[]): boolean =>
  pending.some((p) => p.endedAtMs === null && p.kind === "replay");

/** What kind of save made this clip, when the window still remembers that save. */
export const kindOfSavedClip = (
  pending: readonly PendingSave[],
  clipId: string
): SaveKind | null => pending.find((p) => p.clipId === clipId)?.kind ?? null;

/** The notice for a clip that was saved: "Replay saved: Elden Ring, 2:00". */
export function savedMessage(kind: SaveKind, gameName: string, durationMs: number, notes: string[]): string {
  const what = kind === "recording" ? "Recording saved" : "Replay saved";
  // The recorder's notes are short pieces without a full stop, the most important first.
  return [`${what}: ${gameName}`, clock(durationMs), ...notes].join(", ");
}
