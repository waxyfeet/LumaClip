// What the user does with screenshots. As with clips it is shown at once, told to the
// program, and taken back on screen when that fails.
import { copyScreenshot, cropScreenshot, deleteScreenshot, renameScreenshot, undoDeleteScreenshots } from "../api";
import { historyOf, redo, undo, type History } from "../editor/history";
import { goingText, keptText } from "../library/words";
import type { PictureCrop, RecorderUiEvent, Screenshot } from "../types";
import { automaticName } from "../utils/clips";
import { sameCrop } from "../utils/crop";
import { count, formatBytes } from "../utils/format";
import { library, patchScreenshot, readScreenshots, tellingOfShot } from "./library";
import { createStore } from "./store";
import { dismissKey, sentence, toast, toastError, UNDO } from "./toasts";
import { openLibrary, openShot, view } from "./view";

/** What the program was told last about each screenshot. */
const last = new Map<string, Promise<unknown>>();

/**
 * What is about the same screenshot goes one after the other, or an older change could be
 * written last. Others do not wait: a drive that is away can take many seconds to say so.
 */
function inTurn<T>(ids: readonly string[], ask: () => Promise<T>): Promise<T> {
  const answer = Promise.allSettled(ids.map((id) => last.get(id))).then(ask);
  for (const id of ids) last.set(id, answer);
  return tellingOfShot(answer);
}

/** For an empty name the program gives it its automatic one back. */
export async function renameShot(shot: Screenshot, name: string) {
  const own = name.trim();
  const title = own || automaticName(shot);
  if (title === shot.title) return;
  patchScreenshot(shot.id, { title });
  try {
    await inTurn([shot.id], () => renameScreenshot(shot.id, own));
  } catch (e) {
    toastError("The name was not kept", e);
    void readScreenshots();
  }
}

// --- The part that is kept, with undo and redo ---

type Crop = PictureCrop | null;
const crops = historyOf<Crop>(sameCrop);

/** By the screenshot's id, for as long as the window is open. */
export const cropHistories = createStore<ReadonlyMap<string, History<Crop>>>(new Map());

/** The steps of a screenshot. In the end Undo leads back to all of it, whenever it was cropped. */
export function historyFor({ id, crop }: Pick<Screenshot, "id" | "crop">, all = cropHistories.get()): History<Crop> {
  const known = all.get(id);
  return known && sameCrop(known.now, crop) ? known : crops.start(crop, null);
}

async function put(id: string, next: History<Crop>) {
  cropHistories.set(new Map(cropHistories.get()).set(id, next));
  patchScreenshot(id, { crop: next.now });
  try {
    // With a key held down there are many of them, and those that were overtaken while they
    // waited need not be written at all.
    await inTurn([id], async () => {
      if (cropHistories.get().get(id) === next) await cropScreenshot(id, next.now);
    });
  } catch (e) {
    toastError("The crop was not kept", e);
    void readScreenshots();
  }
}

/** `more`: it goes on with the step before, as a key that is held down. */
export function cropShot(shot: Screenshot, crop: Crop, more = false) {
  const before = historyFor(shot);
  const next = crops.step(before, crop, more);
  if (next !== before) void put(shot.id, next);
}

/** Takes back what was done last: a step of this screenshot, or a delete. */
export function undoStep(shot: Screenshot) {
  const last = comesBack(shot);
  if (last) return void bringBack([last]);
  const before = historyFor(shot);
  if (before.past.length > 0) void put(shot.id, undo(before));
}

export function redoStep(shot: Screenshot) {
  const before = historyFor(shot);
  if (before.future.length > 0) void put(shot.id, redo(before));
}

// --- Deleting ---

interface Going {
  /** Which delete it was: a later one has a higher number. */
  nr: number;
  shot: Screenshot;
  /** How many steps back each screenshot had by then: Undo takes back first what came after. */
  steps: ReadonlyMap<string, number>;
}

/** Deleted here, for as long as Undo can bring them back. The newest is the last. */
export const going = createStore<readonly Going[]>([]);

/** The same by the program's answers, which come later. `forGood`: not to the Recycle Bin. */
export const deleted = createStore<readonly (Going & { forGood: boolean })[]>([]);

const byNr = (a: Going, b: Going) => a.nr - b.nr;

/** Counts the deletes and undos. */
let asked = 0;
/** Which of them was the last about this screenshot. */
const newest = new Map<string, number>();

/** The delete that Undo takes back next; null: next is a step of this screenshot. */
export function comesBack(shot: Screenshot, all = going.get(), histories = cropHistories.get()): Going | null {
  const last = all.at(-1);
  const isLast = last && historyFor(shot, histories).past.length <= (last.steps.get(shot.id) ?? 0);
  return isLast ? last : null;
}

/** The program lets all of them wait equally long: until then, from the newest delete on. */
let until = 0;
let timer = 0;

function waitFor(seconds: number) {
  until = Date.now() + seconds * 1000;
  window.clearTimeout(timer);
  timer = window.setTimeout(() => {
    // Not those that it has not answered yet.
    const over = deleted.get().map((g) => g.nr);
    going.set((all) => all.filter((g) => !over.includes(g.nr)));
    deleted.set([]);
  }, seconds * 1000);
}

const NOTICE = "delete-shot";

/** Says what goes. The Undo of the notice brings back all that it names. */
function sayGoing() {
  // Neither what the program has not answered yet, nor what Undo was just pressed for.
  const named = deleted.get().filter((d) => going.get().some((g) => g.nr === d.nr));
  if (named.length === 0) return dismissKey(NOTICE);
  const what = { undo_count: named.length, for_good_count: named.filter((g) => g.forGood).length };
  const undoAll = { label: UNDO, run: () => void bringBack(named) };
  toast(goingText(what, "screenshot"), { key: NOTICE, ms: until - Date.now(), action: undoAll });
}

/** Back where they were in the list, which is sorted by when they were taken. */
const putBack = (shots: readonly Screenshot[]) =>
  library.set((l) => {
    const away = shots.filter((s) => !l.screenshots.some((there) => there.id === s.id));
    const all = [...l.screenshots, ...away].sort((a, b) => Date.parse(b.created_at) - Date.parse(a.created_at));
    return { ...l, screenshots: all };
  });

const takeOut = (these: readonly Going[]) =>
  library.set((l) => {
    const rest = l.screenshots.filter((s) => !these.some((g) => g.shot.id === s.id));
    return rest.length === l.screenshots.length ? l : { ...l, screenshots: rest };
  });

/**
 * Asks the program; `done` notes what its answer changes. After the answer to the last
 * question about a screenshot the screen goes by what the program has: that is something
 * else when it failed, and Undo can be tried again then.
 */
async function ask<T>(nr: number, ids: readonly string[], question: () => Promise<T>, done: (answer: T) => void): Promise<T> {
  for (const id of ids) newest.set(id, nr);
  try {
    const answer = await inTurn(ids, question);
    done(answer);
    return answer;
  } finally {
    const isAnswered = ({ shot }: Going) => newest.get(shot.id) === nr;
    const still = deleted.get().filter(isAnswered);
    going.set((all) => [...all.filter((g) => !isAnswered(g)), ...still].sort(byNr));
    takeOut(still);
    sayGoing();
  }
}

async function bringBack(these: readonly Going[]) {
  const shots = these.map((g) => g.shot);
  const ids = shots.map((s) => s.id);
  const isOther = (g: Going) => !ids.includes(g.shot.id);
  const from = view.get().screen;
  going.set((all) => all.filter(isOther));
  putBack(shots);
  // It is shown again, unless the user has left the screenshots by now.
  if (from.name === "shot") openShot(ids[ids.length - 1]);
  const { screen } = view.get();
  sayGoing();
  try {
    let back = await ask(
      ++asked,
      ids,
      () => undoDeleteScreenshots(ids),
      () => deleted.set((all) => all.filter(isOther))
    );
    // Also for a crop or a name that was not kept while they were gone.
    const read = readScreenshots();
    if (back < ids.length && (await read)) {
      // It was too late for some, or they could not be deleted in the first place.
      back = library.get().screenshots.filter((s) => ids.includes(s.id)).length;
    }
    // While others are still going, the notice about those is what matters.
    const isOver = going.get().length === 0;
    if (back === ids.length && !isOver) return;
    const some = `${back < ids.length ? `${back} of ` : ""}${count(ids.length, "screenshot")}`;
    toast(back === 0 ? "Nothing to bring back." : `${some} back in the Library.`, { key: isOver ? NOTICE : undefined });
  } catch (e) {
    // Back to where the user was, unless they have gone on to something else.
    if (from.name === "shot" && view.get().screen === screen) openShot(from.id);
    toastError("Not undone", e);
    void readScreenshots();
  }
}

/**
 * Takes a screenshot out of the Library and shows the `next` one in its place, with Undo for
 * a few seconds; its files go to the Recycle Bin after that.
 */
export async function removeShot(shot: Screenshot, next: Screenshot | undefined) {
  const { id } = shot;
  const nr = ++asked;
  // Those that are going already can come back before this one does.
  const all = [...library.get().screenshots, ...going.get().map((g) => g.shot)];
  const mine: Going = { nr, shot, steps: new Map(all.map((s) => [s.id, historyFor(s).past.length])) };
  going.set((others) => [...others, mine]);
  if (next) openShot(next.id);
  else openLibrary();
  takeOut([mine]);
  const { screen } = view.get();
  try {
    await ask(
      nr,
      [id],
      () => deleteScreenshot(id),
      ({ undo_secs, for_good }) => {
        deleted.set((others) => [...others, { ...mine, forGood: for_good }].sort(byNr));
        waitFor(undo_secs);
      }
    );
  } catch (e) {
    // It is there, unless it was going already and could not be brought back before this.
    if (!deleted.get().some((g) => g.shot.id === id)) {
      putBack([shot]);
      // Back to it, unless the user has gone on to something else.
      if (view.get().screen === screen) openShot(id);
    }
    toastError("Nothing was deleted", e);
    void readScreenshots();
  }
}

/** These were to be deleted, and are still there. */
export function sayShotsKept({ kept }: Extract<RecorderUiEvent, { kind: "screenshots_kept" }>) {
  toast(keptText(kept, "screenshot"), { bad: true });
  void readScreenshots();
}

// --- Sending ---

let copies = 0;
let before: Promise<unknown> = Promise.resolve();

/**
 * Puts the part that is kept on the clipboard, and says whether that worked; the button shows
 * it. One after the other: what was asked for last is what is on the clipboard in the end.
 */
export function copyShot(shot: Screenshot): Promise<boolean> {
  const nr = ++copies;
  const isNewest = () => nr === copies;
  const answer = before.then(() => isNewest() && copyNow(shot, isNewest));
  before = answer;
  return answer;
}

async function copyNow({ id, crop }: Screenshot, isNewest: () => boolean): Promise<boolean> {
  try {
    const { bytes, as_jpeg } = await copyScreenshot(id, crop);
    // The next one takes its place at once.
    if (!isNewest()) return false;
    dismissKey("copy-shot");
    if (as_jpeg) {
      const why = "the picture as it was taken is too large for Discord";
      toast(`Copied as a JPEG of ${formatBytes(bytes)}: ${why}.`, { key: "copy-shot" });
    }
    return true;
  } catch (e) {
    if (isNewest()) toast(`Not copied: ${sentence(e)}`, { key: "copy-shot", bad: true });
    return false;
  }
}
