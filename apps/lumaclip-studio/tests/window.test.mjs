// Tests of what buttons and keys of the window do.
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const page = openPage();
const m = await loadWindow(`
  export { Evening } from "./library/Evening";
  export { blocks, move, openPile, place, settle } from "./library/place";
  export { rowsOf, shelvesOf } from "./library/shelf";
  export { library, removeClips } from "./state/library";
  export { dismissToast, toasts } from "./state/toasts";
`);
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const clip = (id, minute, second = 0, more = {}) => {
  const when = new Date(2026, 11, 25, 21, minute, second).toISOString();
  return {
    id, title: "Hades II", game_name: "Hades II", game_exe: "hades2.exe", starred: false, origin: "replay",
    created_at: when, recorded_at: when, reviewed_at: null, duration_ms: 60_000, width: 2560, height: 1440, fps: 60,
    codec: "av1", is_hdr: false, file_size_bytes: 1000, file_path: `D:\\Clips\\${id}.mp4`, markers: [], edit: null,
    moment_ms: null, thumbnail_path: null, ...more,
  };
};

const COLUMNS = 4;
/** What is looked for. */
let filter = () => true;
/** The cards stand anew, as after every change in Library.tsx. */
function stand() {
  const shelves = m.shelvesOf(m.library.get().clips.filter(filter), []);
  page.stand(m.rowsOf(shelves, COLUMNS, m.place.get().pile).flatMap((row) => row.keys));
  m.settle(shelves, COLUMNS);
  return shelves;
}
m.library.subscribe(stand);

/** The Library with these clips, newest first, and nothing else going on. */
function openLibrary(clips) {
  filter = () => true;
  m.move({ picked: new Set(), pile: null, current: null, menu: null, naming: null });
  m.library.set((l) => ({ ...l, clips, loaded: true, offline: { clips: {} } }));
  for (const { id } of m.toasts.get()) m.dismissToast(id);
}
/** Lets the program answer. */
const settled = () => new Promise((go) => setTimeout(go, 5));
const told = (command) => page.asked.filter(([c]) => c === command).map(([, args]) => args);

beforeEach(() => {
  page.asked.length = 0;
  page.answers = {
    list_clips: () => m.library.get().clips,
    get_offline_state: () => m.library.get().offline,
    delete_clips: ({ clipIds }) => ({ token: "t", clip_ids: clipIds, undo_secs: 10, to_recycle_bin: true, kept: [] }),
  };
});

test("\"Keep only this one\" deletes the others of the pile as it is shown", async () => {
  /** Presses the button on this clip of the open pile. */
  const keep = async (id) => {
    const [shelf] = stand();
    const evening = m.draw(m.Evening, {
      shelf, name: "Tonight", beside: "", first: false, whole: false, columns: COLUMNS, open: m.place.get().pile,
    });
    const card = evening.find("li").find((li) => li.props["data-card"] === id);
    evening.find("button", "Keep only this one", card)[0].props.onClick();
    await settled();
  };
  const star = { starred: true };
  openLibrary([clip("c", 0, 16), clip("b", 0, 8, star), clip("a", 0, 0, star)]);
  m.openPile(stand()[0].cells[0]);
  filter = (c) => c.starred;
  await keep("a");
  same(told("delete_clips"), [{ clipIds: ["b"] }], "c has no star and is not shown");

  openLibrary([clip("c", 0, 50), clip("b", 0, 25), clip("a", 0, 0)]);
  const [shelf] = stand();
  same(shelf.cells.map((cell) => cell.key), ["c", "a"], "too long ago for one moment");
  m.openPile(shelf.cells[0]);
  await m.removeClips(["c"]);
  await keep("b");
  same(told("delete_clips").at(-1), { clipIds: ["a"] }, "a has come to the pile since it was opened");
});
