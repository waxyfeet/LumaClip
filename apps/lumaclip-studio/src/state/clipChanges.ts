// What the user does with clips: shown at once, told to the program, and taken back on
// screen when that fails.
import {
  deleteClips,
  removeOfflineClips,
  renameClip,
  setClipMoment,
  setClipsStarred,
  undoDelete,
} from "../api";
import { goingText, keptText } from "../library/words";
import type { ClipRecord, DeleteBatch, NotDeleted } from "../types";
import { automaticName } from "../utils/clips";
import { count } from "../utils/format";
import { takenOutMessage } from "../utils/offline";
import { library, patchClips, putClip, readOutlook, refreshLibrary, seen, telling } from "./library";
import { toast, toastError, UNDO } from "./toasts";

/** Shows a change at once, tells the program, and takes it back when that fails. */
async function tryChange(
  ids: readonly string[],
  patch: Partial<ClipRecord>,
  tell: () => Promise<unknown>,
  failed: string
) {
  patchClips(ids, patch);
  try {
    await telling(tell());
  } catch (e) {
    toastError(failed, e);
    await refreshLibrary();
  }
}

export async function star(ids: string[], starred: boolean) {
  if (starred) seen(ids);
  await tryChange(ids, { starred }, () => setClipsStarred(ids, starred), "The star was not kept");
  // What the storage rule removes next depends on the stars.
  void readOutlook();
}

/** For an empty name the program gives the clip its automatic one back. */
export async function rename(clip: ClipRecord, name: string) {
  const own = name.trim();
  const title = own || automaticName(clip);
  if (title === clip.title) return;
  await tryChange([clip.id], { title }, () => renameClip(clip.id, own), "The name was not kept");
}

export async function setMoment(clip: ClipRecord, ms: number | null) {
  try {
    putClip(await telling(setClipMoment(clip.id, ms)));
  } catch (e) {
    toastError("The moment was not kept", e);
  }
}

let before: Promise<unknown> = Promise.resolve();

/** One after the other: the answer to a delete is also about the ones before it. */
function inTurn<T>(ask: () => Promise<T>): Promise<T> {
  const answer = before.then(ask, ask);
  before = answer;
  return telling(answer);
}

async function bringBack({ token, undo_count: wanted }: DeleteBatch) {
  try {
    const back = await inTurn(() => undoDelete(token));
    toast(
      back === 0
        ? "Nothing to bring back."
        : `${back < wanted ? `${back} of ` : ""}${count(wanted, "clip")} back in the Library.`,
      { key: "delete" }
    );
  } catch (e) {
    toastError("Not undone", e);
  }
  await refreshLibrary();
}

/** These clips were to be deleted and are still there. */
export const sayKept = (kept: readonly NotDeleted[]) => toast(keptText(kept), { bad: true });

/**
 * Takes clips out of the Library, with Undo for a few seconds; their files go to the
 * Recycle Bin after that. What was deleted just before waits with them, and one Undo
 * brings all of it back.
 */
export async function removeClips(ids: string[]) {
  if (ids.length === 0) return;
  try {
    const batch = await inTurn(() => deleteClips(ids));
    const gone = new Set(batch.clip_ids);
    library.set((state) => ({ ...state, clips: state.clips.filter((c) => !gone.has(c.id)) }));
    if (gone.size > 0) {
      const undo = { label: UNDO, run: () => void bringBack(batch) };
      toast(goingText(batch), { key: "delete", ms: batch.undo_secs * 1000, action: undo });
    }
    if (batch.kept.length > 0) {
      sayKept(batch.kept);
      await refreshLibrary();
    } else {
      void readOutlook();
    }
  } catch (e) {
    toastError("Nothing was deleted", e);
    await refreshLibrary();
  }
}

/** Forgets clips whose drive or folder is away. Their files stay where they are. */
export async function forgetOffline(ids: string[]) {
  try {
    toast(takenOutMessage(ids.length, await telling(removeOfflineClips(ids))));
  } catch (e) {
    toastError("The clips were not taken out", e);
  }
  await refreshLibrary();
}
