// What can be done with clips, wherever it is asked for: card, menu, selection, key.
import { copyClipFiles, showInFolder } from "../api";
import { jobStage } from "../kit/controls";
import { forgetOffline, library, removeClips, star } from "../state/library";
import { ask, type Question } from "../state/question";
import { begin, copyUnderWay, jobs } from "../state/jobs";
import { toast, toastError } from "../state/toasts";
import { openClip } from "../state/view";
import type { ClipRecord, JobRequest, ShrinkStrength } from "../types";
import { count } from "../utils/format";
import { summarizeOfflineClips, takeOutQuestion } from "../utils/offline";
import { pilesOf } from "../utils/piles";
import { giveKeyboard, move, nothingHasKeyboard, place, type Place } from "./place";

/** Discord takes this many files in one message. */
export const AT_ONCE = 10;

export const idsOf = (clips: readonly ClipRecord[]) => clips.map((c) => c.id);

export function open(clip: ClipRecord) {
  move({ current: clip.id, menu: null, naming: null });
  openClip(clip.id);
}

/** One star or all: when some have none yet, all get one. */
export const toggleStar = (clips: readonly ClipRecord[]) =>
  void star(idsOf(clips), clips.some((c) => !c.starred));

/** Copies those that can be reached, and says how many could not. */
export async function copyRecordings(clips: readonly ClipRecord[]) {
  try {
    const n = await copyClipFiles(idsOf(clips));
    const away = clips.length - n;
    const text =
      clips.length === 1
        ? "The recording is on the clipboard, as a file."
        : `${count(n, "recording")} on the clipboard, as ${n === 1 ? "a file" : "files"}.`;
    toast(away > 0 ? `${text} ${away} could not be reached.` : text, { bad: away > 0 });
  } catch (e) {
    toastError("Not copied", e);
  }
}

export const showFile = (clip: ClipRecord) =>
  void showInFolder(clip.file_path).catch((e) => toastError("Not shown", e));

/** Those that can be reached are deleted, with Undo; the program names the others. */
export const remove = (clips: readonly ClipRecord[]) => removeClips(idsOf(clips));

/** Asks, and gives the keyboard back: the button that asked may have left the page meanwhile. */
async function askHere(q: Question): Promise<boolean> {
  const yes = await ask(q);
  window.setTimeout(() => {
    const { current } = place.get();
    if (current && nothingHasKeyboard()) giveKeyboard(current);
  });
  return yes;
}

/**
 * Takes clips that are away out of the Library. Asks: it cannot be taken back. The answer
 * counts for the clips that are still away then; the file of one that has come back stays
 * too, because this never deletes a file.
 */
export async function takeOut(ids: readonly string[]) {
  const away = () => {
    const { clips, offline } = library.get();
    return summarizeOfflineClips(clips.filter((c) => ids.includes(c.id)), offline.clips);
  };
  const asked = away();
  if (asked.ids.length === 0 || !(await askHere(takeOutQuestion(asked)))) return;
  const now = away().ids;
  if (now.length > 0) await forgetOffline(now);
}

/** Writes the recordings again in fewer bytes. Asks first: the recording itself changes. */
export async function shrink(clips: readonly ClipRecord[], strength: ShrinkStrength) {
  const what = count(clips.length, "recording");
  const how =
    strength === "light"
      ? "About a third smaller, with hardly any difference to see."
      : "About half the size. Fast scenes get softer.";
  const yes = await askHere({
    title: `Make ${what} smaller?`,
    text: `${how} The ${clips.length === 1 ? "recording is" : "recordings are"} written again, and the ${
      clips.length === 1 ? "file as it is now is" : "files as they are now are"
    } gone after that.`,
    yes: clips.length === 1 ? "Make it smaller" : "Make them smaller",
    danger: true,
  });
  if (yes) await begin({ kind: "shrink", clip_ids: idsOf(clips), strength });
}

export const copyRequest = (clips: readonly ClipRecord[], lastSecs: number | null): JobRequest => ({
  kind: "copy_for_discord",
  clip_ids: idsOf(clips),
  last_secs: lastSecs,
});

/** Of several saves of one moment only the best is sent: the first of its pile. */
export const toSend = (clips: readonly ClipRecord[]): ClipRecord[] => pilesOf(clips).map((pile) => pile[0]);

/**
 * Opens the menu that asks how much of these clips to copy: that of a card, or of the
 * selection. While their copy is being made it says how far that is.
 */
export function askWhatToCopy(clips: readonly ClipRecord[], menu: Omit<NonNullable<Place["menu"]>, "what">) {
  const job = copyUnderWay(jobs.get(), idsOf(clips));
  if (job) toast(job.state === "waiting" ? "This copy is waiting for its turn." : `${jobStage(job)}.`, { key: "copying" });
  move({ menu: job ? null : { ...menu, what: "copy" } });
}

/** In the order they stand in the Library. */
export const clipsById = (ids: ReadonlySet<string>): ClipRecord[] =>
  ids.size === 0 ? [] : library.get().clips.filter((c) => ids.has(c.id));
export const pickedClips = () => clipsById(place.get().picked);

/** Keeps one save of a moment; the others on the pile are deleted, with Undo. */
export const keepOnly = (clip: ClipRecord, pile: readonly ClipRecord[]) => remove(pile.filter((c) => c.id !== clip.id));
