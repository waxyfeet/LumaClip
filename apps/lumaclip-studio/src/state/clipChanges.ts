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
import type { ClipRecord, DeleteBatch } from "../types";
import { automaticName } from "../utils/clips";
import { count } from "../utils/format";
import { takenOutMessage } from "../utils/offline";
import { library, patchClips, putClip, readOutlook, refreshLibrary, seen, telling } from "./library";
import { toast, toastError } from "./toasts";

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

/** An empty name gives the clip its automatic one back. */
export async function rename(clip: ClipRecord, name: string) {
  const title = name.trim() || automaticName(clip);
  if (title === clip.title) return;
  await tryChange([clip.id], { title }, () => renameClip(clip.id, title), "The name was not kept");
}

export async function setMoment(clip: ClipRecord, ms: number | null) {
  try {
    putClip(await telling(setClipMoment(clip.id, ms)));
  } catch (e) {
    toastError("The moment was not kept", e);
  }
}

/** Deletes that can still be taken back. Several in a row are taken back together. */
let undoable: { token: string; clips: number; until: number; forGood: boolean }[] = [];

function offerUndo({ token, clip_ids, undo_secs, to_recycle_bin }: DeleteBatch) {
  const now = Date.now();
  undoable = [
    ...undoable.filter((b) => b.until > now),
    { token, clips: clip_ids.length, until: now + undo_secs * 1000, forGood: !to_recycle_bin },
  ];
  const n = undoable.reduce((sum, b) => sum + b.clips, 0);
  const what = count(n, "clip");
  toast(
    undoable.some((b) => b.forGood)
      ? `${what} will be deleted for good: that drive has no Recycle Bin.`
      : `${what} ${n === 1 ? "goes" : "go"} to the Recycle Bin.`,
    { key: "delete", ms: undo_secs * 1000, action: { label: "Undo", run: () => void bringBack() } }
  );
}

async function bringBack() {
  const batches = undoable;
  undoable = [];
  const wanted = batches.reduce((sum, b) => sum + b.clips, 0);
  let back = 0;
  try {
    for (const { token } of batches) back += await telling(undoDelete(token));
    toast(
      back === 0
        ? "Too late: already in the Recycle Bin."
        : back < wanted
          ? `${back} of ${count(wanted, "clip")} back in the Library. The rest is in the Recycle Bin already.`
          : `${count(back, "clip")} back in the Library.`,
      { key: "delete" }
    );
  } catch (e) {
    toastError("Not undone", e);
  }
  await refreshLibrary();
}

/**
 * Takes clips out of the Library, with Undo for a few seconds; their files go to the
 * Recycle Bin after that.
 */
export async function removeClips(ids: string[]) {
  if (ids.length === 0) return;
  try {
    const batch = await telling(deleteClips(ids));
    const gone = new Set(batch.clip_ids);
    library.set((state) => ({ ...state, clips: state.clips.filter((c) => !gone.has(c.id)) }));
    if (gone.size > 0) offerUndo(batch);
    for (const kept of batch.kept) toast(`"${kept.title}" was not deleted: ${kept.reason}.`, { bad: true });
    if (batch.kept.length > 0) await refreshLibrary();
    else void readOutlook();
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
