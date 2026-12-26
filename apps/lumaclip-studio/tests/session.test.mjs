// Tests of keeping what is done in the editor: right away, in the right order, and not
// undone by a list of the clips that was read meanwhile.
import assert from "node:assert/strict";
import { beforeEach, mock, test } from "node:test";
import { loadTs } from "./load-ts.mjs";

/** What the program answers, by command, and what it was told to keep. */
let answers = {};
let kept = [];
globalThis.window = globalThis;
window.__TAURI_INTERNALS__ = { invoke: async (command, args) => answers[command]?.(args) };

const { EditSession } = await loadTs("src/editor/session.ts");
const { library, refreshLibrary } = await loadTs("src/state/library.ts");
const { dismissToast, toasts } = await loadTs("src/state/toasts.ts");
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

/** The clip of this test, as the Library has it. */
const clip = () => library.get().clips[0];
const open = () => new EditSession(clip(), { target_peak_nits: 203 });
/** One step: the clip begins here. */
const start = (session, start_ms) => session.change({ ...session.now, start_ms });
/** Everything that waits for an answer and not for a clock. */
const settled = () => new Promise((go) => setImmediate(go));
/** An answer that comes when it is told to. */
function answer() {
  let give;
  const promise = new Promise((yes, no) => (give = { yes, no }));
  return Object.assign(promise, give);
}

let tests = 0;
beforeEach(() => {
  mock.timers.reset();
  mock.timers.enable({ apis: ["setTimeout", "Date"], now: 1e12 });
  for (const { id } of toasts.get()) dismissToast(id);
  kept = [];
  answers = {
    save_clip_edit: ({ edit }) => void kept.push(edit.start_ms),
    get_offline_state: () => ({ clips: {} }),
    list_screenshots: () => [],
  };
  const fresh = {
    id: `clip ${++tests}`, duration_ms: 60000, file_size_bytes: 500, width: 2560, height: 1440, is_hdr: false,
    sdr_white_nits: null, nit_timeline: [], tracks: [{ index: 0, name: "Game" }], edit: null,
  };
  library.set((l) => ({ ...l, clips: [fresh] }));
});

test("a change is kept at once, and a quick series after 200 ms at the latest", async () => {
  const session = open();
  start(session, 1000);
  same(kept, [1000], "the window can be closed right after it");
  for (let i = 1; i <= 9; i++) {
    mock.timers.tick(50);
    start(session, 1000 + i);
    await settled();
  }
  same(kept, [1000, 1004, 1008], "the series begins after 50 ms");
  mock.timers.tick(200);
  await settled();
  same(kept.at(-1), 1009, "all of it");
  mock.timers.tick(500);
  start(session, 2000);
  same(kept.at(-1), 2000, "after a pause at once again");
  mock.timers.tick(100);
  session.undo();
  await session.save();
  same(kept, [1000, 1004, 1008, 1009, 2000, 1009], "nothing waits when the clip is left");
  mock.timers.tick(1000);
  await settled();
  same(kept.length, 6, "and nothing is told twice");
});

test("Undo goes all the way back, whenever the clip was changed", async () => {
  answers.save_clip_edit = ({ edit }) => void kept.push(edit && edit.start_ms);
  // As the window finds a clip that was changed before it was opened.
  library.set((l) => ({ ...l, clips: [{ ...clip(), edit: { ...open().now, start_ms: 45000 } }] }));
  const session = open();
  same(session.now.start_ms, 45000);
  start(session, 50000);
  // The clip is left and opened again: the steps are still there, one by one.
  const again = open();
  same(again.now.start_ms, 50000);
  again.undo();
  same(again.now.start_ms, 45000, "the last step");
  again.undo();
  same(again.now, again.untouched, "the recording as it was made");
  mock.timers.tick(500);
  await settled();
  same(kept.at(-1), null, "and nothing is kept with it any more");
  const third = open();
  third.redo();
  third.redo();
  same(third.now.start_ms, 50000, "also Redo is still there");
});

test("the steps go with the file they were made for", () => {
  const session = open();
  start(session, 1000);
  // Its recording was made smaller. The program has kept the edit with the new one.
  const stamp = { file_size_bytes: 300, duration_ms: 60000 };
  library.set((l) => ({ ...l, clips: [{ ...clip(), file_size_bytes: 300, edit: { ...session.now, stamp } }] }));
  const smaller = open();
  smaller.undo();
  same([smaller.now.start_ms, smaller.now.stamp], [0, stamp], "back to the new file, not to the old one");
  // Somebody else has changed it meanwhile: another window, or a copy of the catalogue.
  start(session, 2000);
  library.set((l) => ({ ...l, clips: [{ ...clip(), file_size_bytes: 500, edit: { ...session.now, start_ms: 7000 } }] }));
  const other = open();
  same(other.now.start_ms, 7000);
  other.undo();
  same(other.now.start_ms, 0, "steps that do not lead to it are of no use");
});

test("the newest edit is the last one the program gets, however long it takes", async () => {
  const slow = [];
  answers.save_clip_edit = ({ edit }) => {
    kept.push(edit.start_ms);
    slow.push(answer());
    return slow.at(-1);
  };
  const session = open();
  start(session, 1000);
  mock.timers.tick(100);
  start(session, 2000);
  let over = false;
  void session.save().then(() => (over = true));
  // The clip is left and opened again.
  const again = open();
  same(again.now.start_ms, 2000);
  start(again, 3000);
  await settled();
  same(kept, [1000], "one after the other");
  slow[0].yes();
  await settled();
  same([kept, over], [[1000, 2000], false], "whoever waits for it waits for all of it");
  slow[1].no("The drive is full.");
  await settled();
  same([kept, over], [[1000, 2000, 3000], true], "the next goes out though this one failed");
  slow[2].yes();
  await settled();
  mock.timers.tick(500);
  start(again, 4000);
  same(kept.at(-1), 4000, "nobody is waited for any more");
  slow[3].yes();
});

test("a list that was read meanwhile does not bring the old edit back", async () => {
  const [lists, saving, before] = [[], answer(), clip()];
  answers.list_clips = () => (lists.push(answer()), lists.at(-1));
  answers.save_clip_edit = () => saving;
  void refreshLibrary();
  await settled();
  const session = open();
  start(session, 1000);
  same(clip().edit.start_ms, 1000);
  lists[0].yes([before]);
  await settled();
  same(clip().edit?.start_ms, 1000, "the program did not have it yet when it was asked");
  saving.yes();
  await settled();
  same(lists.length, 2, "it is asked again");
  lists[1].yes([{ ...before, edit: session.now }]);
  await settled();
  same(clip().edit.start_ms, 1000);
});

test("what could not be kept is told, and tried again", async () => {
  const session = open();
  const works = answers.save_clip_edit;
  answers.save_clip_edit = () => Promise.reject("The drive is full.");
  start(session, 1000);
  await settled();
  same(toasts.get().map((t) => t.text), ["Your changes to this clip could not be kept: The drive is full."]);
  answers.save_clip_edit = works;
  const [{ id, action }] = toasts.get();
  dismissToast(id);
  action.run();
  await settled();
  same(kept, [1000]);

  const first = answer();
  mock.timers.tick(500);
  answers.save_clip_edit = () => first;
  start(session, 2000);
  answers.save_clip_edit = works;
  start(session, 3000);
  void session.save();
  first.no("The drive is full.");
  await settled();
  same([kept, toasts.get()], [[1000, 3000], []], "the newer one has everything: nothing is lost, nothing is said");
});
