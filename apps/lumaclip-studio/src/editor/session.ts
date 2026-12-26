// The edit of the clip that is open: what is on screen of it, its undo steps, and keeping
// it with the clip. Nothing says "saved"; only a failure is told.
import { saveClipEdit } from "../api";
import { patchClips, telling } from "../state/library";
import { createStore, type Store } from "../state/store";
import { sentence, toast } from "../state/toasts";
import type { ClipEdit, ClipRecord, ToneMapParams } from "../types";
import { cutOut, editOf, newEdit, openEdit, sameEdit, storedEdit, tidy } from "../utils/edit";
import { redo, startHistory, step, undo, type History } from "./history";

/** After this long without a call a change is kept at once: the window may be closed next. */
const QUIET_MS = 500;
/** Of a quick series, as when a slider moves, the program gets no more than one in this time. */
const SERIES_MS = 200;
/** Changes of one kind that follow each other this quickly are one step. */
const SAME_STEP_MS = 900;

/** For each clip the last call that is not answered yet, also after the clip was left. */
const calls = new Map<string, Promise<void>>();

/**
 * On screen at once, and told to the program. One call after the other for each clip: two
 * at the same time could overtake each other, and the older edit would stay.
 */
function keep(id: string, edit: ClipEdit | null): Promise<void> {
  patchClips([id], { edit });
  const send = () => saveClipEdit(id, edit);
  const before = calls.get(id);
  const call = telling(before ? before.then(send, send) : send());
  calls.set(id, call);
  const over = () => {
    if (calls.get(id) === call) calls.delete(id);
  };
  call.then(over, over);
  return call;
}

/** The steps of the clips that were changed in this window, for when they are opened again. */
const histories = new Map<string, History>();

/** Undo goes on where the clip was left, if it is still the same file with the same edit. */
function historyOf(clip: ClipRecord, edit: ClipEdit, untouched: ClipEdit): History {
  const left = histories.get(clip.id);
  const fits = left && editOf({ ...clip, edit: left.now }) !== null && sameEdit(left.now, edit);
  return fits ? left : startHistory(edit, untouched);
}

/** A piece that is being chosen to be cut out; `to` is null while its end is awaited. */
export interface Marked {
  from: number;
  to: number | null;
}

export class EditSession {
  readonly history: Store<History>;
  /** What is on screen. While something is dragged it is ahead of the history. */
  readonly edit: Store<ClipEdit>;
  readonly marked = createStore<Marked | null>(null);
  /** The edit that changes nothing. */
  readonly untouched: ClipEdit;

  private unsaved = false;
  private timer = 0;
  private sentAt = 0;
  /** Is over when the newest edit has been kept, or could not be. */
  private kept: Promise<void> = Promise.resolve();
  private last = { kind: "", at: 0 };

  constructor(
    private readonly clip: ClipRecord,
    tone: ToneMapParams
  ) {
    const edit = openEdit(clip, tone);
    this.untouched = newEdit(clip, tone);
    this.history = createStore(historyOf(clip, edit, this.untouched));
    this.edit = createStore(this.now);
  }

  /** The edit that counts, without a drag that is still under way. */
  get now(): ClipEdit {
    return this.history.get().now;
  }

  /** One step. Changes of the same `kind` in quick succession are one step together. */
  change(next: ClipEdit, kind = "") {
    const at = Date.now();
    const more = kind !== "" && kind === this.last.kind && at - this.last.at < SAME_STEP_MS;
    this.last = { kind, at };
    this.put(step(this.history.get(), next, more));
  }

  /** While something is dragged: on screen only. `drop` makes a step of it. */
  drag(next: ClipEdit) {
    this.edit.set(next);
  }

  drop() {
    this.change(tidy(this.edit.get()));
  }

  undo() {
    this.last.kind = "";
    this.put(undo(this.history.get()));
  }

  redo() {
    this.last.kind = "";
    this.put(redo(this.history.get()));
  }

  /** Everything as it was recorded; Undo brings the work back. */
  startOver() {
    this.marked.set(null);
    this.change(this.untouched);
  }

  /**
   * "Cut out", at the place the film stands: takes the marked piece out, or marks where a
   * piece begins, or ends it. Says what is wrong when that is not possible.
   */
  cut(at: number): string | null {
    const marked = this.marked.get();
    if (!marked) {
      this.marked.set({ from: at, to: null });
      return null;
    }
    const next = cutOut(this.now, marked.from, marked.to ?? at);
    // An end that is too close to the beginning: go on waiting for it.
    if (!next) return "That is too short to cut out, or nothing would be left.";
    this.marked.set(null);
    this.change(next);
    return null;
  }

  /** Keeps what has not been kept yet, now. Is over when the program has all of it. */
  save(): Promise<void> {
    window.clearTimeout(this.timer);
    this.timer = 0;
    if (!this.unsaved) return this.kept;
    this.unsaved = false;
    this.sentAt = Date.now();
    const kept: Promise<void> = keep(this.clip.id, storedEdit(this.now, this.untouched)).catch((e) => {
      // A newer one is on its way, with everything that this one had.
      if (this.kept !== kept) return;
      this.unsaved = true;
      toast(`Your changes to this clip could not be kept: ${sentence(e)}`, {
        bad: true,
        key: "edit",
        action: { label: "Try again", run: () => void this.save() },
      });
    });
    this.kept = kept;
    return kept;
  }

  private put(history: History) {
    const changed = history.now !== this.history.get().now;
    histories.set(this.clip.id, history);
    this.history.set(history);
    this.edit.set(history.now);
    if (!changed) return;
    this.unsaved = true;
    if (Date.now() - this.sentAt >= QUIET_MS) void this.save();
    else this.timer ||= window.setTimeout(() => void this.save(), SERIES_MS);
  }
}
