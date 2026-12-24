// The edit of the clip that is open: what is on screen of it, its undo steps, and keeping
// it with the clip. Nothing says "saved"; only a failure is told.
import { saveClipEdit } from "../api";
import { patchClips } from "../state/library";
import { createStore, type Store } from "../state/store";
import { sentence, toast } from "../state/toasts";
import type { ClipEdit, ClipRecord, ToneMapParams } from "../types";
import { cutOut, newEdit, openEdit, storedEdit, tidy } from "../utils/edit";
import { redo, startHistory, step, undo, type History } from "./history";

const KEEP_AFTER_MS = 500;
/** Changes of one kind that follow each other this quickly are one step. */
const SAME_STEP_MS = 900;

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
  private last = { kind: "", at: 0 };

  constructor(
    private readonly clip: ClipRecord,
    tone: ToneMapParams
  ) {
    const edit = openEdit(clip, tone);
    this.untouched = newEdit(clip, tone);
    this.history = createStore(startHistory(edit));
    this.edit = createStore(edit);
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

  /** Keeps what has not been kept yet, now: the screen or the window goes away. */
  async save() {
    window.clearTimeout(this.timer);
    if (!this.unsaved) return;
    this.unsaved = false;
    const edit = storedEdit(this.now, this.untouched);
    patchClips([this.clip.id], { edit });
    try {
      await saveClipEdit(this.clip.id, edit);
    } catch (e) {
      this.unsaved = true;
      toast(`Your changes to this clip could not be kept: ${sentence(e)}`, {
        bad: true,
        key: "edit",
        action: { label: "Try again", run: () => void this.save() },
      });
    }
  }

  private put(history: History) {
    const changed = history.now !== this.history.get().now;
    this.history.set(history);
    this.edit.set(history.now);
    if (!changed) return;
    this.unsaved = true;
    window.clearTimeout(this.timer);
    this.timer = window.setTimeout(() => void this.save(), KEEP_AFTER_MS);
  }
}
