// The clips, and everything about them that more than one screen needs.
//
// The list is read again after everything that may have changed it. One read at a time:
// what is asked for while one runs is answered by one more read after it. A star that was
// set or a clip that was deleted here while a read was open is not in its answer yet; that
// answer is not shown, or the change would jump back for a moment.
import {
  confirmTidyReceipt,
  getMediaBase,
  getOfflineState,
  getStorageOutlook,
  getTidyReceipt,
  getUnsavedRecordings,
  listClips,
  listPlaySessions,
  listScreenshots,
  reconcileLibrary,
} from "../api";
import type {
  ClipRecord,
  OfflineState,
  PlaySession,
  Screenshot,
  StorageOutlook,
  TidyReceipt,
  UnsavedRecordingsInfo,
} from "../types";
import { momentOf } from "../utils/clips";
import { refreshedMessage, summarizeOfflineClips } from "../utils/offline";
import { clipsListed, type PendingSave } from "../utils/pendingSaves";
import { createStore, useStore } from "./store";
import { sentence, toast, toastError } from "./toasts";

export * from "./clipChanges";

export interface LibraryState {
  /** Newest first. Empty without meaning "no clips" while `loaded` is false. */
  clips: ClipRecord[];
  loaded: boolean;
  /** Newest first, without those whose file or drive is away. */
  screenshots: Screenshot[];
  /** They have been read: before that, none does not mean that there are none. */
  shotsLoaded: boolean;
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
  /** Clips that came in while the window was open and nobody has looked at yet. */
  fresh: ReadonlySet<string>;
  /** What the storage rule deleted, until somebody has read it. */
  receipt: TidyReceipt | null;
  /** Recordings that could not be saved and wait for another try; null until asked. */
  unsaved: UnsavedRecordingsInfo | null;
  /** Counts the new pictures of a clip, for its address. */
  pictures: Record<string, number>;
  /** Where the program serves pictures and films. */
  mediaBase: string;
}

export const library = createStore<LibraryState>({
  clips: [],
  loaded: false,
  screenshots: [],
  shotsLoaded: false,
  error: null,
  refreshing: false,
  offline: { clips: {} },
  outlook: null,
  sessions: [],
  saves: [],
  fresh: new Set(),
  receipt: null,
  unsaved: null,
  pictures: {},
  mediaBase: "",
});

/** Reads a part of it while drawing: `useLibrary((l) => l.clips)`. */
export const useLibrary = <S>(select: (state: LibraryState) => S): S => useStore(library, select);

const change = (part: Partial<LibraryState>) => library.set((now) => ({ ...now, ...part }));

/** What was read keeps its object when it says the same: nothing is drawn again for it. */
function changeWhenNew<K extends keyof LibraryState>(key: K, value: LibraryState[K]) {
  if (JSON.stringify(value) !== JSON.stringify(library.get()[key])) change({ [key]: value });
}

/** The newest evening in the Library can be some weeks ago. */
const SESSION_DAYS = 85;

export async function readMediaBase() {
  change({ mediaBase: await getMediaBase() });
}

/** The address of a clip's picture. It changes when the picture does. */
export function pictureOf(clip: ClipRecord, state = library.get()): string | null {
  if (!clip.thumbnail_path || !state.mediaBase) return null;
  const version = `${clip.file_size_bytes}-${momentOf(clip)}-${state.pictures[clip.id] ?? 0}`;
  return `${state.mediaBase}/thumb/${clip.id}?v=${version}`;
}

/** A screenshot as it was taken, and a small picture of it. Neither ever changes. */
export const wholeScreenshot = (id: string, { mediaBase } = library.get()) => mediaBase && `${mediaBase}/picture/${id}`;
export const smallScreenshot = (id: string, { mediaBase } = library.get()) => mediaBase && `${mediaBase}/shot/${id}?v=1`;

/**
 * A question whose answers can overtake each other: one that is older than what is on
 * screen is dropped. Says whether there was an answer; without one the last stays.
 */
function question<T>(ask: () => Promise<T>, show: (answer: T) => void) {
  const nr = { asked: 0, shown: 0, open: 0 };
  const run = async (): Promise<boolean> => {
    const mine = ++nr.asked;
    nr.open += 1;
    try {
      const answer = await ask();
      if (mine > nr.shown) {
        nr.shown = mine;
        show(answer);
      }
      return true;
    } catch (e) {
      console.error(e);
      return false;
    } finally {
      nr.open -= 1;
    }
  };
  return Object.assign(run, { nr });
}

/** Asks Windows about drives, which can take many seconds with a share that is switched off. */
const readDrives = question(getOfflineState, (now) => changeWhenNew("offline", now));
export const readOutlook = question(getStorageOutlook, (now) => changeWhenNew("outlook", now));
/** Also what the storage rule did while no window was open. */
const readReceipt = question(getTidyReceipt, (now) => changeWhenNew("receipt", now));
const readSessions = question(
  () => listPlaySessions(SESSION_DAYS),
  (now) => changeWhenNew("sessions", now)
);
export const readUnsaved = question(getUnsavedRecordings, (now) => changeWhenNew("unsaved", now));

/**
 * Changes made here that the program has not confirmed yet, and a number that is another one
 * after each beginning and end of a change, and after what the program told about by itself.
 */
const told = { open: new Set<Promise<unknown>>(), made: 0 };
/** The same for screenshots. Neither list waits for changes of the other. */
const toldOfShots: typeof told = { open: new Set(), made: 0 };

/** Every change of clips goes through here, so that the list is not read past it. */
export async function telling<T>(what: Promise<T>, of = told): Promise<T> {
  of.made += 1;
  of.open.add(what);
  try {
    return await what;
  } finally {
    of.open.delete(what);
    // A list that was asked for before this can be from before the change.
    of.made += 1;
  }
}

/** Every change of screenshots, likewise. */
export const tellingOfShot = <T>(what: Promise<T>) => telling(what, toldOfShots);

/** A clip that did not change keeps its object, so that its card is not drawn again. */
function keepUnchanged<T extends { id: string }>(before: T[], now: T[]): T[] {
  const known = new Map(before.map((c) => [c.id, c]));
  const next = now.map((clip) => {
    const old = known.get(clip.id);
    return old && JSON.stringify(old) === JSON.stringify(clip) ? old : clip;
  });
  const same = next.length === before.length && next.every((c, i) => c === before[i]);
  return same ? before : next;
}

let readingShots: Promise<boolean> | null = null;
let readShotsAgain = false;

async function readShotList(): Promise<boolean> {
  let worked = false;
  while (readShotsAgain) {
    readShotsAgain = false;
    const { made } = toldOfShots;
    try {
      const now = await listScreenshots();
      if (toldOfShots.open.size > 0 || toldOfShots.made !== made) {
        await Promise.allSettled([...toldOfShots.open]);
        readShotsAgain = true;
        continue;
      }
      changeWhenNew("screenshots", keepUnchanged(library.get().screenshots, now));
      changeWhenNew("shotsLoaded", true);
      worked = true;
    } catch (e) {
      console.error(e);
      worked = false;
    }
  }
  readingShots = null;
  return worked;
}

/**
 * Reads the screenshots again, and says whether that worked. Apart from the clips: the
 * program looks for the file of each, which can take long, and the clips do not wait for that.
 */
export function readScreenshots(): Promise<boolean> {
  readShotsAgain = true;
  readingShots ??= readShotList();
  return readingShots;
}

/** Changes a screenshot on screen at once; the program is told by whoever calls this. */
export const patchScreenshot = (id: string, patch: Partial<Screenshot>) =>
  change({ screenshots: library.get().screenshots.map((s) => (s.id === id ? { ...s, ...patch } : s)) });

const inList = (clips: readonly ClipRecord[]) => (id: string) => clips.some((c) => c.id === id);

let reading: Promise<ClipRecord[] | null> | null = null;
let readAgain = false;

async function readList(): Promise<ClipRecord[] | null> {
  let worked = false;
  while (readAgain) {
    readAgain = false;
    // One question about drives at a time: with a share that is off each takes long.
    if (readDrives.nr.open === 0) void readDrives();
    void readOutlook();
    void readReceipt();
    void readSessions();
    const made = told.made;
    try {
      const now = await listClips();
      if (told.open.size > 0 || told.made !== made) {
        await Promise.allSettled([...told.open]);
        readAgain = true;
        continue;
      }
      library.set((state) => {
        const clips = keepUnchanged(state.clips, now);
        // In the same step, so that a clip and the card of its save are never both there.
        return { ...state, clips, saves: clipsListed(state.saves, inList(clips)), loaded: true, error: null };
      });
      worked = true;
    } catch (e) {
      console.error(e);
      change({ error: sentence(e) });
      worked = false;
    }
  }
  reading = null;
  return worked ? library.get().clips : null;
}

/**
 * Reads the clip list again. Gives the list that is on screen afterwards, or null when it
 * could not be read. Drives, storage figures and nights follow by themselves.
 */
export function refreshLibrary(): Promise<ClipRecord[] | null> {
  readAgain = true;
  void readScreenshots();
  reading ??= readList();
  return reading;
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

/** The window has just opened and read the list: what was deleted elsewhere meanwhile goes. */
export function checkAfterStart() {
  lastReturn = Date.now();
  void reconcile(false, false);
}

/**
 * The user came back to the window: a drive may have been taken out or put back, and
 * nothing else tells. Not more than every few seconds; a click into the window counts as
 * coming back too.
 */
export function refreshOnReturn() {
  const now = Date.now();
  const always = now - lastReturn >= 3000;
  if (always) {
    lastReturn = now;
    void readUnsaved();
  }
  void reconcile(false, always);
}

/** F5 and "Try again". Always says something, or it looks as if it did nothing. */
export async function refreshByHand() {
  if (library.get().refreshing) return;
  change({ refreshing: true });
  try {
    // Asked now, so that the answer is from after the key.
    const reachable = readDrives();
    const { removed, checked } = await reconcile(true, true);
    // A list that could not be read is on screen as an error already.
    if (library.get().error !== null) return;
    if (!checked) {
      toast("The list was read again, but not compared with the files on the drive.", { key: "refresh" });
      return;
    }
    const slow = new Promise<"asking">((r) => window.setTimeout(() => r("asking"), 4000));
    const answer = await Promise.race([reachable, slow]);
    const { clips, offline } = library.get();
    const away = answer === true ? summarizeOfflineClips(clips, offline.clips) : answer || null;
    toast(refreshedMessage(clips.length, removed, away), { key: "refresh" });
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
export function putClip(clip: ClipRecord) {
  told.made += 1;
  patchClips([clip.id], clip);
}

/** A new picture of a clip is there (`path`), or its old one was made again. */
export function pictureReady(id: string, path: string) {
  told.made += 1;
  library.set((state) => ({
    ...state,
    clips: state.clips.map((c) => (c.id === id ? { ...c, thumbnail_path: path } : c)),
    pictures: { ...state.pictures, [id]: (state.pictures[id] ?? 0) + 1 },
  }));
}

/** A clip came in while the window was open: it is marked as new. */
export const cameIn = (id: string) =>
  library.set((state) => (state.fresh.has(id) ? state : { ...state, fresh: new Set(state.fresh).add(id) }));

/** These clips have been opened, played or starred: they are not new any more. */
export function seen(ids: readonly string[]) {
  const { fresh } = library.get();
  if (ids.some((id) => fresh.has(id))) change({ fresh: new Set([...fresh].filter((id) => !ids.includes(id))) });
}

/** The receipt on screen has been read. What went since then is told next. */
export async function receiptRead() {
  const { receipt } = library.get();
  try {
    await confirmTidyReceipt(receipt?.removed.map((c) => c.id) ?? []);
  } catch (e) {
    toastError("LumaClip will tell you this again", e);
    return;
  }
  // An answer that is still on its way is from before.
  readReceipt.nr.shown = readReceipt.nr.asked;
  change({ receipt: null });
  void readReceipt();
}

/** Every change of the saves under way goes through here. */
export function changeSaves(next: (saves: PendingSave[]) => PendingSave[]) {
  library.set((state) => {
    const saves = clipsListed(next(state.saves), inList(state.clips));
    return saves === state.saves ? state : { ...state, saves };
  });
}
