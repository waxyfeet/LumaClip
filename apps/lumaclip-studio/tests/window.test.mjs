// Tests of what buttons and keys of the window do.
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const page = openPage();
const m = await loadWindow(`
  export { startKeys } from "./kit/keys";
  export { Menu } from "./kit/Popover";
  export { Evening } from "./library/Evening";
  export { blocks, goTo, memory, move, openPile, pick, place, settle } from "./library/place";
  export { rowsOf, shelvesOf } from "./library/shelf";
  export { useLibraryKeys } from "./library/useLibraryKeys";
  export { library, removeClips } from "./state/library";
  export { dismissToast, toasts } from "./state/toasts";
`);
m.startKeys();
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
  m.blocks.set(new Set(m.memory.blocks.values()));
  return shelves;
}
m.library.subscribe(stand);

/** The cards and the keys of the Library. */
function Cards() {
  m.useLibraryKeys(() => {});
  return stand().map((shelf) => ({
    type: m.Evening,
    props: { shelf, name: "", beside: "", first: false, whole: false, columns: COLUMNS, open: m.place.get().pile },
  }));
}
let cards = null;
/** Opens the Library with these clips, newest first, and nothing else going on. */
function openLibrary(...clips) {
  cards?.leave();
  filter = () => true;
  m.move({ picked: new Set(), pile: null, current: null, menu: null, naming: null });
  m.library.set((l) => ({ ...l, clips, loaded: true, offline: { clips: {} } }));
  for (const { id } of m.toasts.get()) m.dismissToast(id);
  cards = m.draw(Cards);
}
/** The program has answered, and the change is on the page. */
async function settled() {
  await new Promise((go) => setTimeout(go, 5));
  cards.again();
}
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
    cards.again();
    const card = cards.find("li").find((li) => li.props["data-card"] === id);
    cards.find("button", "Keep only this one", card)[0].props.onClick();
    await settled();
  };
  const star = { starred: true };
  openLibrary(clip("c", 0, 16), clip("b", 0, 8, star), clip("a", 0, 0, star));
  m.openPile(stand()[0].cells[0]);
  filter = (c) => c.starred;
  await keep("a");
  same(told("delete_clips"), [{ clipIds: ["b"] }], "c has no star and is not shown");

  openLibrary(clip("c", 0, 50), clip("b", 0, 25), clip("a", 0, 0));
  const [shelf] = stand();
  same(shelf.cells.map((cell) => cell.key), ["c", "a"], "too long ago for one moment");
  m.openPile(shelf.cells[0]);
  await m.removeClips(["c"]);
  await keep("b");
  same(told("delete_clips").at(-1), { clipIds: ["a"] }, "a has come to the pile since it was opened");
});

test("a key that a menu shows works for what the menu belongs to, and no key goes past it", async () => {
  const three = [clip("a", 50), clip("b", 40), clip("c", 30)];
  /** The right mouse button on c. The menu has the keyboard then. */
  const openMenu = async () => {
    m.move({ current: "c", menu: { key: "c", what: "more", at: { x: 1, y: 1 } } });
    await settled();
    new HTMLElement().focus();
  };
  openLibrary(...three);
  m.pick(["a", "b"]);
  await openMenu();
  page.press("a", { ctrlKey: true });
  page.press("x");
  same([...m.place.get().picked], ["a", "b"], "keys of the list below");
  page.press("Delete", { repeat: true });
  await settled();
  same(told("delete_clips"), [], "a key that was held down before the menu was there");
  page.press("s");
  await settled();
  same(told("set_clips_starred"), [{ clipIds: ["c"], starred: true }], "not the clips that are selected");
  eq(m.place.get().menu, null, "chosen");
  await openMenu();
  page.press("Delete");
  await settled();
  same(told("delete_clips"), [{ clipIds: ["c"] }]);

  openLibrary(...three);
  await openMenu();
  page.press("Delete");
  await settled();
  same(told("delete_clips").at(-1), { clipIds: ["c"] }, "with nothing selected, too");

  openLibrary(...three);
  await openMenu();
  eq(page.press("Tab"), false, "Tab still leads on");
  eq(m.place.get().menu, null, "and closes the menu");
  await openMenu();
  page.press("Escape");
  eq(m.place.get().menu, null);
});

test("a key that is held down does its work once; only the arrows and what scrolls go on", async () => {
  openLibrary(clip("a", 50), clip("b", 40), clip("c", 30), clip("d", 20));
  const hold = async (key) => {
    page.press(key);
    for (let i = 0; i < 4; i++) {
      await settled();
      page.press(key, { repeat: true });
    }
    await settled();
  };
  const at = () => document.activeElement.dataset.card;
  m.goTo("a");
  await hold("Delete");
  same(told("delete_clips"), [{ clipIds: ["a"] }], "not the clips that come after it");
  eq(at(), "b", "the keyboard has moved on");
  await hold("s");
  same(told("set_clips_starred"), [{ clipIds: ["b"], starred: true }]);
  await hold("ArrowRight");
  eq(at(), "d");
  eq(page.press(" ", { repeat: true }), true, "Space does not scroll the page");
  eq(page.press("a", { ctrlKey: true, repeat: true }), true, "nor does Ctrl+A mark its text");
  same([...m.place.get().picked], []);
  for (const key of ["PageDown", "Tab"]) eq(page.press(key, { repeat: true }), false, `${key} is the browser's`);
  // A button hears Enter by itself, and again for as long as it is held.
  const button = Object.assign(new HTMLElement(), { closest: () => button });
  eq(page.press("Enter", { target: button }), false, "presses the button");
  eq(page.press("Enter", { target: button, repeat: true }), true, "does not press it again");
});
