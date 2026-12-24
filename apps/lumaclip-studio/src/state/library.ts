// The clips, and everything about them that more than one screen needs.
//
// Questions to the program overlap (a save, coming back to the window and an event can
// each ask for the list), so answers can arrive out of order. Each question is numbered,
// and an answer that is older than the one on screen is dropped.
import {
  deleteClips,
  getMediaBase,
  getOfflineState,
  getStorageOutlook,
  listClips,
  listPlaySessions,
  reconcileLibrary,
  removeOfflineClips,
  renameClip,
  setClipMoment,
  setClipsStarred,
  undoDelete,
} from "../api";
import type {
  ClipRecord,
  OfflineState,
  PlaySession,
  StorageOutlook,
  TidyReceipt,
} from "../types";
import { automaticName, momentOf } from "../utils/clips";
import { count } from "../utils/format";
import {
  libraryRefreshMessage,
  libraryRefreshPendingMessage,
  removeOfflineMessage,
  summarizeOfflineClips,
} from "../utils/offline";
import type { PendingSave } from "../utils/pendingSaves";
import { createStore, useStore } from "./store";
import { toast, toastError, sentence } from "./toasts";

export interface LibraryState {
  /** Newest first. Empty without meaning "no clips" while `loaded` is false. */
  clips: ClipRecord[];
  loaded: boolean;
  /** Why the newest try to read the list failed. The list before it stays on screen. */
  error: string | null;
  /** A refresh that the user asked for is running. */
  refreshing: boolean;
  /** Which clips cannot be reached now, and whether the drive for new ones is away. */
  offline: OfflineState;
  /** The storage rule in figures; null until it has been read. */
  outlook: StorageOutlook | null;
  /** When games were played, for the nights on screen. Oldest first. */
  sessions: PlaySession[];
  /** Saves under way or just over (see utils/pendingSaves.ts). */
  saves: PendingSave[];
  /** What the storage rule removed last, until the user has read it. */
  receipt: TidyReceipt | null;
  /** Counts the new pictures of a clip, for its address. */
  pictures: Record<string, number>;
  /** Where the program serves pictures and films. */
  mediaBase: string;
}

export const library = createStore<LibraryState>({
  clips: [],
  loaded: false,
  error: null,
  refreshing: false,
  offline: { clips: {} },
  outlook: null,
  sessions: [],
  saves: [],
  receipt: null,
  pictures: {},
  mediaBase: "",
});

/** Reads a part of it while drawing: `useLibrary((l) => l.clips)`. */
export const useLibrary = <S>(select: (state: LibraryState) => S): S => useStore(library, select);

const change = (part: Partial<LibraryState>) => library.set((now) => ({ ...now, ...part }));

/** The nights that the Library's map shows. */
const SESSION_DAYS = 85;

const list = { asked: 0, shown: 0, failed: 0 };
const drives = { asked: 0, shown: 0, open: 0 };
const outlook = { asked: 0, shown: 0 };

export async function readMediaBase() {
  change({ mediaBase: await getMediaBase() });
}

/** The address of a clip's picture. It changes when the picture does. */
export function pictureOf(clip: ClipRecord, state = library.get()): string | null {
  if (!clip.thumbnail_path || !state.mediaBase) return null;
  const version = `${clip.file_size_bytes}-${momentOf(clip)}-${state.pictures[clip.id] ?? 0}`;
  return `${state.mediaBase}/thumb/${clip.id}?v=${version}`;
}

/**
 * Finds out which clips cannot be reached. Asks Windows about drives, which can take many
 * seconds with a share that is switched off. Null when it could not be found out.
 */
async function readDrives(): Promise<OfflineState | null> {
  const nr = ++drives.asked;
  drives.open += 1;
  try {
    const now = await getOfflineState();
    if (nr > drives.shown) {
      drives.shown = nr;
      if (JSON.stringify(now) !== JSON.stringify(library.get().offline)) change({ offline: now });
    }
    return library.get().offline;
  } catch (e) {
    console.error(e);
    return null;
  } finally {
    drives.open -= 1;
  }
}

async function readOutlook() {
  const nr = ++outlook.asked;
  try {
    const now = await getStorageOutlook();
    if (nr < outlook.shown) return;
    outlook.shown = nr;
    change({ outlook: now });
  } catch (e) {
    // The figures that were read last stay.
    console.error(e);
  }
}

async function readSessions() {
  try {
    const now = await listPlaySessions(SESSION_DAYS);
    if (JSON.stringify(now) !== JSON.stringify(library.get().sessions)) change({ sessions: now });
  } catch (e) {
    console.error(e);
  }
}

/** A clip that did not change keeps its object, so that its card is not drawn again. */
function keepUnchanged(before: ClipRecord[], now: ClipRecord[]): ClipRecord[] {
  const known = new Map(before.map((c) => [c.id, c]));
  const next = now.map((clip) => {
    const old = known.get(clip.id);
    return old && JSON.stringify(old) === JSON.stringify(clip) ? old : clip;
  });
  const same = next.length === before.length && next.every((c, i) => c === before[i]);
  return same ? before : next;
}

/**
 * Reads the clip list again. Gives the list that is on screen afterwards, or null when it
 * could not be read. Drives, storage figures and nights follow by themselves.
 */
export async function refreshLibrary(): Promise<ClipRecord[] | null> {
  // One question about drives at a time: with a share that is off each takes long.
  if (drives.open === 0) void readDrives();
  void readOutlook();
  void readSessions();
  const nr = ++list.asked;
  try {
    const now = await listClips();
    if (nr < list.shown) return library.get().clips;
    list.shown = nr;
    library.set((state) => ({
      ...state,
      clips: keepUnchanged(state.clips, now),
      loaded: true,
      // A newer try has failed already: this list may be out of date, so that stays said.
      error: list.failed < nr ? null : state.error,
    }));
    return library.get().clips;
  } catch (e) {
    console.error(e);
    list.failed = Math.max(list.failed, nr);
    if (nr > list.shown) change({ error: sentence(e) });
    return null;
  }
}

/**
 * Drops entries whose files were deleted elsewhere, and reads the list again when there is
 * a reason to (`always`: in any case).
 */
async function reconcile(force: boolean, always: boolean) {
  let removed = 0;
  let checked = true;
  try {
    removed = await reconcileLibrary(force);
  } catch (e) {
    console.warn("The Library could not be checked against the files:", e);
    checked = false;
  }
  if (removed > 0 || force || always || library.get().error !== null) await refreshLibrary();
  return { removed, checked };
}

let lastReturn = 0;

/**
 * The user came back to the window: a drive may have been taken out or put back, and
 * nothing else tells. Not more than every few seconds; a click into the window counts as
 * coming back too.
 */
export function refreshOnReturn() {
  const now = Date.now();
  const always = now - lastReturn >= 3000;
  if (always) lastReturn = now;
  void reconcile(false, always);
}

/** The Refresh button and F5. Always says something, or it looks as if it did nothing. */
export async function refreshByHand() {
  if (library.get().refreshing) return;
  change({ refreshing: true });
  try {
    // Asked now, so that the answer is from after the click.
    const reachable = readDrives();
    const { removed, checked } = await reconcile(true, true);
    // A list that could not be read is on screen as an error already.
    if (list.failed > list.shown) return;
    if (!checked) {
      toast("The Library was read again, but could not be checked against the files on disk.", {
        key: "refresh",
      });
      return;
    }
    const answer = await Promise.race([
      reachable,
      new Promise<"slow">((r) => window.setTimeout(() => r("slow"), 4000)),
    ]);
    if (list.failed > list.shown) return;
    const { clips } = library.get();
    toast(
      answer === "slow"
        ? libraryRefreshPendingMessage(clips.length, removed)
        : libraryRefreshMessage(
            clips.length,
            removed,
            answer ? summarizeOfflineClips(clips, answer.clips) : null
          ),
      { key: "refresh" }
    );
  } finally {
    change({ refreshing: false });
  }
}

/** Changes clips on screen at once; the program is told by whoever calls this. */
export function patchClips(ids: readonly string[], patch: Partial<ClipRecord>) {
  const wanted = new Set(ids);
  library.set((state) => ({
    ...state,
    clips: state.clips.map((c) => (wanted.has(c.id) ? { ...c, ...patch } : c)),
  }));
}

/** Puts a clip that the program just changed on screen. */
export const putClip = (clip: ClipRecord) => patchClips([clip.id], clip);

/** A new picture of a clip is there (`path`), or its old one was made again. */
export function pictureReady(id: string, path: string) {
  library.set((state) => ({
    ...state,
    clips: state.clips.map((c) => (c.id === id ? { ...c, thumbnail_path: path } : c)),
    pictures: { ...state.pictures, [id]: (state.pictures[id] ?? 0) + 1 },
  }));
}

/** Shows a change at once, tells the program, and takes it back when that fails. */
async function tryChange(
  ids: readonly string[],
  patch: Partial<ClipRecord>,
  tell: () => Promise<unknown>,
  failed: string
) {
  patchClips(ids, patch);
  try {
    await tell();
  } catch (e) {
    toastError(failed, e);
    await refreshLibrary();
  }
}

export async function star(ids: string[], starred: boolean) {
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
    putClip(await setClipMoment(clip.id, ms));
  } catch (e) {
    toastError("The moment was not kept", e);
  }
}

/**
 * Takes clips out of the Library, with Undo for a few seconds; their files go to the
 * Recycle Bin after that.
 */
export async function removeClips(ids: string[]) {
  if (ids.length === 0) return;
  try {
    const batch = await deleteClips(ids);
    const gone = new Set(batch.clip_ids);
    library.set((state) => ({ ...state, clips: state.clips.filter((c) => !gone.has(c.id)) }));
    if (gone.size > 0) {
      const what = count(gone.size, "clip");
      const where = batch.to_recycle_bin
        ? `${what} ${gone.size === 1 ? "goes" : "go"} to the Recycle Bin.`
        : `${what} will be deleted for good: that drive has no Recycle Bin.`;
      toast(where, {
        key: "delete",
        ms: batch.undo_secs * 1000,
        action: { label: "Undo", run: () => void bringBack(batch.token) },
      });
    }
    for (const kept of batch.kept) toast(`"${kept.title}" was not deleted: ${kept.reason}.`, { bad: true });
    if (batch.kept.length > 0) await refreshLibrary();
    else void readOutlook();
  } catch (e) {
    toastError("Nothing was deleted", e);
    await refreshLibrary();
  }
}

async function bringBack(token: string) {
  try {
    const n = await undoDelete(token);
    toast(n > 0 ? `${count(n, "clip")} back in the Library.` : "Too late: already in the Recycle Bin.", {
      key: "delete",
    });
  } catch (e) {
    toastError("Not undone", e);
  }
  await refreshLibrary();
}

/** Forgets clips whose drive or folder is away. Their files stay where they are. */
export async function forgetOffline(ids: string[]) {
  try {
    toast(removeOfflineMessage(ids.length, await removeOfflineClips(ids)));
  } catch (e) {
    toastError("The clips were not taken out", e);
  }
  await refreshLibrary();
}

export const showReceipt = (receipt: TidyReceipt) => change({ receipt });
export const receiptRead = () => change({ receipt: null });

/** Every change of the saves under way goes through here. */
export function changeSaves(next: (saves: PendingSave[]) => PendingSave[]) {
  library.set((state) => {
    const saves = next(state.saves);
    return saves === state.saves ? state : { ...state, saves };
  });
}
