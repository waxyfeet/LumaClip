// Tests of what the window tells about clips that go: the notices at the bottom, above all
// the one with Undo, and what the storage rule took.
import assert from "node:assert/strict";
import { beforeEach, mock, test } from "node:test";
import { loadTs } from "./load-ts.mjs";

/** What the program answers, by command. */
let answers = {};
globalThis.window = globalThis;
window.__TAURI_INTERNALS__ = { invoke: async (command, args) => answers[command]?.(args) };

const { dismissToast, toast, toasts } = await loadTs("src/state/toasts.ts");
const { library, receiptRead, refreshLibrary, removeClips } = await loadTs("src/state/library.ts");
const { goingText, keptText } = await loadTs("src/library/words.ts");
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const shown = () => toasts.get().map((t) => (t.action ? `${t.text} [${t.action.label}]` : t.text));
/** Everything that waits for an answer and not for a clock. */
const settled = async () => {
  for (let i = 0; i < 50; i++) await Promise.resolve();
};

beforeEach(() => {
  mock.timers.reset();
  mock.timers.enable({ apis: ["setTimeout", "Date"] });
  for (const { id } of toasts.get()) dismissToast(id);
  answers = { list_clips: () => [], list_screenshots: () => [], get_offline_state: () => ({ clips: {} }) };
});

test("a notice with a button stays when others come after it", () => {
  const undo = { label: "Undo", run() {} };
  toast("one");
  toast("2 clips go to the Recycle Bin.", { action: undo, ms: 10_000 });
  for (const text of ["two", "three", "four"]) toast(text);
  same(shown(), ["2 clips go to the Recycle Bin. [Undo]", "three", "four"]);
  // As many as have one, and what comes last is shown as well.
  for (const text of ["a", "b"]) toast(text, { action: undo, ms: 10_000 });
  toast("last");
  same(shown(), ["2 clips go to the Recycle Bin. [Undo]", "a [Undo]", "b [Undo]", "last"]);
  mock.timers.tick(10_000);
  same(shown(), [], "after its time it goes like any other");
});

const kept = (title, reason) => ({ clip_id: title, title, reason });

test("clips that stayed are told of in one notice", async () => {
  const away = "F:\\ is not connected";
  same(keptText([kept("Ace", away)]), `"Ace" was not deleted: ${away}.`);
  same(
    keptText([kept("Ace", away), kept("Clutch", "it is open in the editor"), kept("Win", away)]),
    `3 clips were not deleted. "Ace" and "Win": ${away}. "Clutch": it is open in the editor.`
  );
  same(
    keptText(["A", "B", "C", "D"].map((title) => kept(title, away))),
    `4 clips were not deleted. "A", "B" and 2 more: ${away}.`
  );

  answers.delete_clips = ({ clipIds }) => ({
    token: "t",
    clip_ids: clipIds.slice(0, 4),
    undo_secs: 10,
    undo_count: 4,
    for_good_count: 0,
    to_recycle_bin: true,
    kept: clipIds.slice(4).map((id) => kept(id, away)),
  });
  await removeClips(["a", "b", "c", "d", "e", "f", "g"]);
  same(shown(), [
    "4 clips go to the Recycle Bin. [Undo]",
    `3 clips were not deleted. "e", "f" and 1 more: ${away}.`,
  ]);
});

test("Undo is true for all clips that it names", async () => {
  const text = (undo_count, for_good_count) => goingText({ undo_count, for_good_count });
  same(text(1, 0), "1 clip goes to the Recycle Bin.");
  same(text(2, 2), "2 clips will be deleted for good: Windows cannot put them into the Recycle Bin.");
  same(text(5, 1), "5 clips will be deleted, 1 of them for good: Windows cannot put it into the Recycle Bin.");

  // As the program does it: what was deleted in the last ten seconds goes with this delete.
  let waiting = [];
  let goes = 0;
  answers.delete_clips = async ({ clipIds }) => {
    waiting = [...(Date.now() < goes - 2000 ? waiting : []), ...clipIds];
    goes = Date.now() + 12_000;
    // The first answer takes longer than the second.
    if (clipIds[0] === "a") for (let i = 0; i < 10; i++) await Promise.resolve();
    const all = waiting.length;
    return {
      token: clipIds.join(),
      clip_ids: clipIds,
      undo_secs: 10,
      undo_count: all,
      for_good_count: 0,
      to_recycle_bin: true,
      kept: [],
    };
  };
  const undone = [];
  answers.undo_delete = ({ token }) => {
    undone.push(token);
    return Date.now() < goes ? waiting.length : 0;
  };
  library.set((l) => ({ ...l, clips: ["a", "b", "c"].map((id) => ({ id, file_size_bytes: 1 })) }));
  await Promise.all([removeClips(["a"]), removeClips(["b"])]);
  same(shown(), ["2 clips go to the Recycle Bin. [Undo]"]);
  mock.timers.tick(8000);
  await removeClips(["c"]);
  mock.timers.tick(8000);
  same(shown(), ["3 clips go to the Recycle Bin. [Undo]"], "sixteen seconds after the first");
  toasts.get()[0].action.run();
  await settled();
  same(undone, ["c"]);
  same(shown(), ["3 clips back in the Library."]);
});

test("what the storage rule took is told until somebody has read it", async () => {
  const receipt = (...ids) => ({ removed: ids.map((id) => ({ id })) });
  const told = () => library.get().receipt?.removed.map((c) => c.id) ?? null;
  const read = [];
  let unread = receipt("while no window was open");
  answers.get_tidy_receipt = () => unread;
  answers.confirm_tidy_receipt = ({ clipIds }) => {
    read.push(...clipIds);
    unread = receipt("since then");
  };
  await refreshLibrary();
  await settled();
  same(told(), ["while no window was open"]);
  await receiptRead();
  await settled();
  same(read, ["while no window was open"], "only what was on screen");
  same(told(), ["since then"]);

  const asked = [];
  answers.get_tidy_receipt = () => new Promise((answer) => asked.push(answer));
  await refreshLibrary();
  await settled();
  await receiptRead();
  asked[0](receipt("since then"));
  await settled();
  same([asked.length, told()], [2, null], "an answer from before the click does not bring it back");
  asked[1](null);

  answers.get_tidy_receipt = () => receipt("a");
  answers.confirm_tidy_receipt = () => {
    throw "The list of clips is busy.";
  };
  await refreshLibrary();
  await settled();
  await receiptRead();
  same(told(), ["a"], "it is not taken for read");
  same(shown(), ["LumaClip will tell you this again: The list of clips is busy."]);
});
