// Tests of what buttons and keys of the window do.
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const page = openPage();
const m = await loadWindow(`
  export { JobButton } from "./kit/controls";
  export { startKeys } from "./kit/keys";
  export { JobsButton } from "./kit/TopBar";
  export { copyRecordings } from "./library/actions";
  export { Bar } from "./library/Bar";
  export { Evening } from "./library/Evening";
  export { StitchDialog } from "./library/StitchDialog";
  export { markName } from "./editor/Overview";
  export { blocks, goTo, leaveShots, memory, move, openPile, pick, place, settle } from "./library/place";
  export { rowsOf, shelvesOf } from "./library/shelf";
  export { useLibraryKeys } from "./library/useLibraryKeys";
  export { hardware } from "./state/config";
  export { begin, jobChanged, jobs, readJobs, stitchClips } from "./state/jobs";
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
  await new Promise((go) => setImmediate(go));
  cards.again();
}
const said = () => m.toasts.get().map((t) => t.text);
const told = (command) => page.asked.filter(([c]) => c === command).map(([, args]) => args);

beforeEach(() => {
  page.asked.length = 0;
  page.answers = {
    list_clips: () => m.library.get().clips,
    list_screenshots: () => [],
    get_offline_state: () => m.library.get().offline,
    delete_clips: ({ clipIds }) => ({
      token: "t",
      clip_ids: clipIds,
      undo_secs: 10,
      undo_count: clipIds.length,
      for_good_count: 0,
      to_recycle_bin: true,
      kept: [],
    }),
    plan_discord_lengths: ({ seconds }) =>
      seconds.map((secs) => ({ secs, width: 1280, height: 720, fps: 60, estimated_size_bytes: 1000, fits: true, soft: false })),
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

test("from the screenshots of an evening the arrows lead to the clips above and below", () => {
  const on = (id, day) => clip(id, 0, 0, { recorded_at: new Date(2026, 11, day, 21, id.charCodeAt(0)).toISOString() });
  openLibrary(...["g", "f", "e", "d", "c", "b"].map((id) => on(id, 25)), on("y", 23), on("x", 23));
  const at = (evening, down, column) => (m.leaveShots(evening, down, column), document.activeElement.dataset.card);
  eq(at("2026-12-25", false, 0), "c", "the last row of its clips");
  eq(at("2026-12-25", false, 3), "b", "the card that stands nearest");
  eq(at("2026-12-25", true, 1), "x", "the evening after it");
  eq(at("2026-12-24", false, 1), "b", "an evening without clips");
  eq(at("2026-12-24", true, 0), "y");
  eq(at("2026-12-23", true, 0), "y", "nothing comes after the last one: it stays where it is");
});

test("a clip that was just deleted comes back with Ctrl+Z", async () => {
  openLibrary(clip("a", 50), clip("b", 40));
  eq(page.press("z", { ctrlKey: true }), false, "nothing was deleted yet");
  page.answers.undo_delete = () => 1;
  await m.removeClips(["a"]);
  eq(page.press("z", { ctrlKey: true }), true);
  await settled();
  same(told("undo_delete"), [{ token: "t" }]);
  same(said(), ["1 clip back in the Library."]);
  eq(page.press("z", { ctrlKey: true }), false, "once");
});

test("a clip that cannot be reached is not copied, and that is said", async () => {
  const [there, away, moved] = [clip("there", 50), clip("away", 40), clip("moved", 30)];
  openLibrary(there, away, moved);
  const clips = { away: { place: "F:\\", is_drive: true }, moved: { place: "D:\\Old", is_drive: false } };
  m.library.set((l) => ({ ...l, offline: { clips } }));
  /** Ctrl+C on a card: the menu it opens and what is said. */
  const copy = (id) => {
    m.goTo(id);
    page.press("c", { ctrlKey: true });
    return [m.place.get().menu, said().at(-1)];
  };
  same(copy("away"), [null, "This clip is on F:, which is not connected."], "its card has no button for the menu to stand at");
  same(copy("moved"), [null, "The folder of this clip was not found: D:\\Old"]);
  same(copy("there")[0], { key: "there", what: "copy" });

  const copyFiles = async (n, ...of) => {
    page.answers.copy_clip_files = () => n;
    await m.copyRecordings(of);
    return said().at(-1);
  };
  eq(await copyFiles(1, there), "The recording is on the clipboard, as a file.");
  eq(await copyFiles(3, there, away, moved), "3 recordings on the clipboard, as files.");
  eq(await copyFiles(2, there, away, moved), "2 recordings on the clipboard, as files. 1 could not be reached.");
  eq(await copyFiles(1, there, away, moved), "1 recording on the clipboard, as a file. 2 could not be reached.");
});

test("a name that is being typed is still there when a new clip moves its card on", async () => {
  // As many as are put on the page together: with one more the last card moves to the next block.
  const all = Array.from({ length: COLUMNS * 4 }, (_, i) => clip(`c${i}`, 50 - i));
  const { id } = all.at(-1);
  openLibrary(...all);
  const field = () => {
    m.move({ naming: id });
    cards.again();
    return cards.find("input")[0].props;
  };
  const press = async (key) => {
    page.press(key, { target: new HTMLInputElement() });
    await settled();
  };
  eq(field().defaultValue, "");
  field().onChange({ target: { value: "Boss fi" } });
  m.library.set((l) => ({ ...l, clips: [clip("new", 55), ...l.clips] }));
  eq(field().defaultValue, "Boss fi");
  await press("Enter");
  same(told("rename_clip"), [{ clipId: id, title: "Boss fi" }]);
  field().onChange({ target: { value: "Something else" } });
  await press("Escape");
  eq(field().defaultValue, "Boss fi", "what was given up does not come back");
  eq(told("rename_clip").length, 1);
});

const job = (id, state, more = {}) => ({
  id, kind: "copy_for_discord", clip_ids: ["a"], title: "A copy", state, stage: "Waiting", progress: null, result: null,
  error: null, can_retry: false, unsure: false, created_ms: Number(id), ...more,
});
/** One click with the mouse, the `nr`th in quick succession. */
const click = (button, nr = 1) => button.props.onClick({ detail: nr });

test("\"Try again\" does the failed job once more and leaves no failed one behind", async () => {
  openLibrary();
  let nr = 0;
  Object.assign(page.answers, {
    start_job: () => job(`${++nr}`, "waiting"),
    retry_job: ({ jobId }) => job(jobId, "waiting"),
  });
  const list = () => m.jobs.get().map((j) => `${j.id} ${j.state}`);
  let secs = 15;
  const button = m.draw(m.JobButton, {
    request: () => ({ kind: "copy_for_discord", clip_ids: ["a"], last_secs: secs }),
    icon: "copy", done: "Copied", children: "Copy",
  });
  const press = async (words) => {
    button.again();
    click(button.find("button", words)[0]);
    await settled();
    button.again();
  };
  /** The program says that the job did not work. */
  const fail = (id, can_retry) => m.jobChanged(job(id, "failed", { error: "The drive is full.", can_retry }));

  await press("Copy");
  fail("1", true);
  button.again();
  eq(button.find("p", "The drive is full.").length, 1, "without having to point at the button");
  await press("Did not work. Try again");
  same(told("retry_job"), [{ jobId: "1" }]);
  same(list(), ["1 waiting"], "no second one beside it");
  fail("1", true);
  secs = 30;
  await press("Did not work. Try again");
  eq(told("start_job").at(-1).request.last_secs, 30, "never what was wanted before");
  same(list(), ["2 waiting"], "in the place of the failed one");
  fail("2", false);
  await press("Did not work. Try again");
  same(list(), ["3 waiting"], "this one could not be done again");
  same([told("start_job").length, told("retry_job").length], [3, 1]);
  same(told("dismiss_job"), [{ jobId: "1" }, { jobId: "2" }], "what they left on the disk goes, too");
  m.jobChanged(job("3", "done"));
  button.again();
  eq(button.find("button", "Copied").length, 1);
  button.leave();
});

test("the last press on a copy counts while one is being made, and the same one goes on", async () => {
  openLibrary();
  m.jobs.set([]);
  let nr = 0;
  /** What the queue does: the same once more is the same job, something else takes its place. */
  let last = null;
  page.answers.start_job = ({ request }) => {
    const text = JSON.stringify(request);
    if (last?.text !== text) last = { text, job: job(`${++nr}`, "waiting") };
    return last.job;
  };
  const wanted = { kind: "copy_for_discord", clip_ids: ["a"], edit: { end_ms: 9000 } };
  let refuse = false;
  const button = m.draw(m.JobButton, {
    request: () => (refuse ? null : { ...wanted }),
    icon: "copy", done: "Copied", children: "Copy",
  });
  const press = async () => {
    click(button.find("button")[0]);
    await settled();
    button.again();
    button.again();
  };
  const says = () => button.find("button")[0].props.children[1];
  await press();
  m.jobChanged(job("1", "running", { stage: "Making the copy", progress: 0.4 }));
  button.again();
  await press();
  eq(says(), "Making the copy, 40 %", "the same: nothing is begun anew");
  wanted.edit = { end_ms: 7000 };
  await press();
  same(told("start_job").at(-1).request.edit, { end_ms: 7000 });
  m.jobChanged(job("1", "cancelled"));
  m.jobChanged(job("2", "running", { stage: "Making the copy", progress: 0.1 }));
  button.again();
  eq(says(), "Making the copy, 10 %", "the button is about the new one");

  // What was refused leaves the one that is under way alone.
  page.answers.start_job = () => Promise.reject("This clip is no longer in the Library.");
  wanted.edit = { end_ms: 5000 };
  await press();
  eq(says(), "Making the copy, 10 %");
  refuse = true;
  await press();
  eq(says(), "Making the copy, 10 %");
  m.jobChanged(job("2", "done"));
  button.again();
  eq(says(), "Copied");
  button.leave();

  // A second click does not post once more.
  page.answers.start_job = () => job("9", "waiting", { kind: "post_to_channel" });
  page.asked.length = 0;
  const post = m.draw(m.JobButton, { request: () => ({ kind: "post_to_channel", caption: "gg" }), icon: "send", done: "Posted", children: "Post" });
  for (let i = 0; i < 2; i++) {
    click(post.find("button")[0]);
    await settled();
    post.again();
  }
  eq(told("start_job").length, 1);
  post.leave();
});

test("a press that comes later is heard later, however long the one before it takes", async () => {
  openLibrary();
  m.jobs.set([]);
  let answer;
  page.answers.start_job = () => new Promise((go) => (answer = go));
  const [first, second] = ["a", "b"].map((id) => m.begin({ kind: "copy_for_discord", clip_ids: [id] }));
  await settled();
  same(told("start_job").map(({ request }) => request.clip_ids[0]), ["a"]);
  answer(job("1", "waiting"));
  await first;
  await settled();
  same(told("start_job").map(({ request }) => request.clip_ids[0]), ["a", "b"]);
  answer(job("2", "waiting"));
  await second;
});

test("no menu asks what to copy of clips whose copy is under way", async () => {
  openLibrary(clip("a", 50), clip("b", 40), clip("c", 30));
  const copying = (ids, more) => job("1", "running", { clip_ids: ids, stage: "Making the copy", progress: 0.42, ...more });
  const copy = () => {
    m.move({ menu: null });
    page.press("c", { ctrlKey: true });
    return [m.place.get().menu, said().at(-1)];
  };
  m.jobs.set([copying(["a"])]);
  m.goTo("a");
  same(copy(), [null, "Making the copy, 42 %."]);
  m.jobs.set([copying(["a"], { state: "waiting", progress: null })]);
  same(copy(), [null, "This copy is waiting for its turn."]);
  m.goTo("b");
  same(copy()[0], { key: "b", what: "copy" }, "another clip");
  m.goTo("a");
  m.jobs.set([copying(["a"], { kind: "post_to_channel" })]);
  same(copy()[0], { key: "a", what: "copy" }, "a post is no copy");

  // What is selected, in whatever order it was.
  m.jobs.set([copying(["b", "a"])]);
  m.pick(["a", "b"]);
  same(copy(), [null, "Making the copy, 42 %."]);
  const bar = m.draw(m.Bar);
  const jobButton = () => bar.find("button").find((b) => b.props.className.includes("job"));
  eq(bar.find("button", "Stitch together").length, 1, "multi-select shows Stitch together as primary");
  eq(bar.find("button", "Stitch together")[0].props.className, "btn main");
  eq(jobButton().props.children[1], "Making the copy, 42 %", "the bar goes on showing the active copy");
  m.pick(["a", "c"]);
  bar.again();
  eq(jobButton(), undefined, "multi-select hides idle Copy for Discord behind More");
  page.press("c", { ctrlKey: true });
  bar.again();
  same(m.place.get().menu, { key: "bar", what: "copy" });
  eq(bar.find("button", "All of each").length, 1, "Ctrl+C still mounts CopyMenu on multi-select");
  m.move({ menu: null });
  m.pick(["a"]);
  bar.again();
  eq(bar.find("button", "Stitch together").length, 0, "single-select hides Stitch together");
  eq(jobButton().props.children[1], "Copy for Discord", "single-select keeps Copy for Discord primary");
  m.move({ menu: null, picked: new Set() });
  bar.leave();
  m.jobs.set([]);
});

/** What came out of a copy of these clips. */
const made = (id, paths, more = {}) =>
  job(id, "done", {
    result: { paths, file_size_bytes: 1000, width: 1920, height: 1080, fps: 60, copied: true, link: null, clip: null, notes: [], ...more },
  });
const COPY = { kind: "copy_for_discord", clip_ids: ["a"] };
const COPIED = "Copied. Press Ctrl+V in Discord";
/** The list at the top: what its button says, and the buttons of each row. */
const list = (bar) => {
  bar.again();
  const shown = bar.find("button").find((b) => b.props.className.includes("jobsbtn"));
  if (shown && !shown.props["aria-expanded"]) shown.props.onClick();
  bar.again();
  const words = (el) => [el.props.children].flat().filter((c) => typeof c === "string").join("");
  return [shown?.props.children[1].props.children ?? null, ...bar.find("button").filter((b) => b.props.className === "link").map(words)];
};

test("a copy that is not on the clipboard is offered by its button, by the notice and in the list", async () => {
  openLibrary();
  m.jobs.set([]);
  let nr = 0;
  let wanted = { ...COPY, edit: 1 };
  page.answers.start_job = () => job(`${++nr}`, "waiting");
  const button = m.draw(m.JobButton, { request: () => wanted, icon: "copy", done: COPIED, children: "Copy" });
  const bar = m.draw(m.JobsButton);
  const says = () => (button.again(), button.find("button")[0].props.children[1]);
  const press = async () => {
    click(button.find("button")[0]);
    await settled();
    button.again();
    button.again();
  };
  const files = ["C:\\Clips\\Exports\\For Discord\\A.mp4"];
  const elsewhere = { copied: false, notes: ["You copied something else meanwhile."] };
  const text = "The copy is ready. You copied something else meanwhile.";
  await press();
  m.jobChanged(made("1", files, elsewhere));
  eq(says(), "Copy it now");
  same(m.toasts.get().map((t) => [t.text, t.action?.label]), [[text, "Copy it now"]], "the button cannot say why");
  same(list(bar), ["A copy is ready", "Copy it now", "Remove"]);
  eq(bar.find("small", text).length, 1);

  await press();
  same(told("copy_exported_file_to_clipboard"), [{ filePaths: files }]);
  eq(told("start_job").length, 1, "nothing is made again");
  eq(says(), COPIED);
  same([said(), list(bar)], [[], [null]], "it is not offered any more");
  same(told("dismiss_job"), [{ jobId: "1" }], "nor in a window that is opened later");

  // Something else is wanted by now: that is made, and takes its place.
  await press();
  m.jobChanged(made("2", files, elsewhere));
  says();
  wanted = { ...COPY, edit: 2 };
  await press();
  eq(told("start_job").length, 3);
  eq(told("copy_exported_file_to_clipboard").length, 1);
  same(m.jobs.get().map((j) => `${j.id} ${j.state}`), ["1 done", "3 waiting"]);

  // It cannot be copied now either, or is gone. The next press asks for it anew.
  m.jobChanged(made("3", files, elsewhere));
  says();
  page.answers.copy_exported_file_to_clipboard = () => Promise.reject("Another program is using the clipboard. Try again.");
  await press();
  eq(said().at(-1), "Not copied: Another program is using the clipboard. Try again.");
  eq(says(), "Copy");
  same(list(bar), ["A copy is ready", "Copy it now", "Remove"], "it is still there");
  await press();
  eq(told("start_job").length, 4);
  same(list(bar), ["1 waiting", "Stop"]);
  button.leave();
  bar.leave();
});

test("a copy that was finished while the window was closed can still be copied", async () => {
  openLibrary();
  const files = ["C:\\A.mp4", "C:\\B.mp4"];
  page.answers.list_jobs = () => [made("1", files, { copied: false, notes: ["Another program is using the clipboard."] })];
  m.jobs.set([]);
  await m.readJobs();
  const bar = m.draw(m.JobsButton);
  same(list(bar), ["A copy is ready", "Copy them now", "Remove"]);
  bar.find("button", "Copy them now")[0].props.onClick();
  await settled();
  same(told("copy_exported_file_to_clipboard"), [{ filePaths: files }]);
  same([said(), list(bar)], [["2 clips copied. One Ctrl+V in Discord sends them all."], [null]]);
  bar.leave();
});

test("that some clips could not be copied is said, also when a button follows the copy", async () => {
  openLibrary(clip("a", 50), clip("b", 40), clip("c", 30));
  m.jobs.set([]);
  m.pick(["a", "b", "c"]);
  const bar = m.draw(m.Bar);
  const says = () => {
    bar.again();
    bar.again();
    return bar.find("button").find((b) => b.props.className.includes("job")).props.children[1];
  };
  page.answers.start_job = ({ request }) => job("1", "waiting", { clip_ids: request.clip_ids });
  m.move({ menu: { key: "bar", what: "copy" } });
  bar.again();
  bar.find("button", "All of each")[0].props.onClick();
  await settled();
  eq(says(), "Waiting");
  const note = "1 of 3 could not be made: The video of \"B\" is not there any more.";
  m.jobChanged({ ...made("1", ["C:\\A.mp4", "C:\\C.mp4"], { notes: [note] }), clip_ids: ["a", "b", "c"] });
  eq(says(), "2 of 3 copied. Press Ctrl+V in Discord");
  same(said(), [`2 clips copied. One Ctrl+V in Discord sends them all. ${note}`]);

  // All is well: the button says it, and nothing else does.
  for (const { id } of m.toasts.get()) m.dismissToast(id);
  m.jobChanged({ ...made("1", ["C:\\A.mp4", "C:\\B.mp4", "C:\\C.mp4"]), clip_ids: ["a", "b", "c"], state: "running" });
  m.jobChanged({ ...made("1", ["C:\\A.mp4", "C:\\B.mp4", "C:\\C.mp4"]), clip_ids: ["a", "b", "c"] });
  same([says(), said()], [COPIED, []]);
  m.pick([]);
  bar.leave();
});

test("a post that may have arrived is only sent again by a click on Post", async () => {
  openLibrary();
  m.jobs.set([]);
  let nr = 0;
  page.answers.start_job = () => job(`${++nr}`, "waiting", { kind: "post_to_channel" });
  const why = "Discord did not confirm the post. Look in #clips before you post it again.";
  const arrived = (id) => job(id, "failed", { kind: "post_to_channel", title: "Post in #clips: A", unsure: true, error: why });
  const post = {
    request: () => ({ kind: "post_to_channel", clip_ids: ["a"], webhook_id: "c", caption: "gg" }),
    icon: "send", done: "Posted", children: "Post",
  };
  let button = m.draw(m.JobButton, post);
  const press = async (words, nr) => {
    click(button.find("button", words)[0], nr);
    await settled();
    button.again();
  };
  await press("Post");
  button.again();
  m.jobChanged(arrived("1"));
  button.again();
  eq(button.find("button")[0].props.children[1], "Not sure that it arrived");
  eq(button.find("p", why).length, 1, "to be read without pointing at anything");
  same(said(), [], "said once is enough");

  // A double click there does not post.
  await press("Not sure that it arrived");
  await press("Post", 2);
  eq(told("start_job").length, 1);
  eq(button.find("p").length, 0);
  await press("Post");
  eq(told("start_job").length, 2);
  eq(told("retry_job").length, 0);
  button.leave();

  // Nobody is looking at the button: the notice says it, and offers nothing.
  m.jobChanged(arrived("2"));
  same(m.toasts.get().map((t) => [t.text, t.action]), [[`Not sure that it arrived: ${why}`, null]]);
  const bar = m.draw(m.JobsButton);
  eq(bar.find("button", "1 may not have arrived").length, 1);
  bar.find("button", "1 may not have arrived")[0].props.onClick();
  bar.again();
  eq(bar.find("small", why).length, 1);
  same(bar.find("button").map((b) => b.props.children).filter((c) => typeof c === "string"), ["Remove"]);
  bar.leave();

  // The button goes on with it when it is there again.
  button = m.draw(m.JobButton, { ...post, known: "2" });
  eq(button.find("p", why).length, 1);
  await press("Not sure that it arrived");
  eq(button.find("button", "Post").length, 1);
  same(m.jobs.get(), []);
  button.leave();
});

test("the list of jobs that was open does not open by itself for the next job", () => {
  const bar = m.draw(m.JobsButton);
  /** Whether the list is open while these jobs are under way; null: there is no button for it. */
  const isOpen = (...jobs) => {
    m.jobs.set(jobs);
    bar.again();
    return bar.find("button").find((b) => b.props.className.includes("jobsbtn"))?.props["aria-expanded"] ?? null;
  };
  eq(isOpen(job("1", "running")), false);
  bar.find("button", "Waiting")[0].props.onClick();
  eq(isOpen(job("1", "running")), true);
  eq(isOpen(job("2", "waiting")), true, "it stays open while there is something in it");
  eq(isOpen(), null);
  eq(isOpen(job("3", "waiting")), false);
  bar.leave();
});

test("stitchClips invokes stitch_clips command, dialog defaults opt-ins off, and join markers keep readable names", async () => {
  const c1 = clip("a", 50, 0, { codec: "av110_bit", tracks: [{ index: 0, name: "Game", sample_rate: 48000, channels: 2 }] });
  const c2 = clip("b", 52, 0, { codec: "hevc10_bit", width: 1920, height: 1080, is_hdr: false, tracks: [{ index: 0, name: "Game", sample_rate: 48000, channels: 2 }] });
  openLibrary(c1, c2);
  m.jobs.set([]);

  document.body.children = [];
  let dialog;
  try {
    dialog = m.draw(m.StitchDialog, { clipIds: ["a", "b"], clips: [c1, c2], onClose: () => {} });
    const checks = dialog.find("input").filter((i) => i.props.type === "checkbox");
    eq(checks.length, 2, "Convert to match and Delete original clips after checkboxes");
    eq(checks[0].props.checked, false, "Convert to match defaults false");
    eq(checks[1].props.checked, false, "Delete original clips after defaults false");
    const removeButtons = dialog.find("button").filter((b) => String(b.props["aria-label"] ?? "").includes("Remove"));
    eq(removeButtons.every((b) => b.props.disabled === true), true, "cannot remove below 2 clips");
  } finally {
    dialog?.leave();
    delete document.body.children;
  }

  page.answers.stitch_clips = () =>
    job("77", "waiting", { kind: "stitch_clips", clip_ids: ["a", "b"], title: "My stitch" });
  await m.stitchClips({ clipIds: ["a", "b"], title: "  My stitch  ", allowConvert: false, deleteOriginals: false });
  same(told("stitch_clips"), [{ clipIds: ["a", "b"], title: "My stitch", allowConvert: false, deleteOriginals: false }]);

  const savedClip = clip("stitched", 53, 0, { title: "My stitch", origin: "edit" });
  m.jobChanged(
    job("77", "done", {
      kind: "stitch_clips",
      clip_ids: ["a", "b"],
      result: {
        paths: ["D:\\Clips\\stitched.mp4"],
        file_size_bytes: 2000,
        width: 2560,
        height: 1440,
        fps: 60,
        copied: false,
        link: null,
        clip: savedClip,
        notes: ["1 original moved to Recycle Bin.", "1 of 2 original clips could not be deleted: Locked."],
        deleted_originals: 1,
        failed_original_deletes: 1,
      },
    })
  );
  const toast = m.toasts.get().at(-1);
  eq(toast.text, "Stitched clip saved: My stitch. 1 original moved to Recycle Bin. 1 of 2 original clips could not be deleted: Locked.");
  eq(toast.bad, true, "partial delete failure highlights toast");
  eq(toast.action?.label, "Open", "completion toast opens stitched clip");

  eq(m.markName({ id: "j1", timestamp_ms: 60000, kind: "stitch_join", label: "Clip 2 — Boss" }), "Clip 2 — Boss");
  eq(m.markName({ id: "j2", timestamp_ms: 60000, kind: "stitch_join", label: null }), "Clip join");
  eq(m.markName({ id: "p1", timestamp_ms: 1000, kind: "manual_pin", label: null }), "Your mark");
  eq(m.markName({ id: "a1", timestamp_ms: 2000, kind: "auto_audio_spike", label: null }), "A loud moment");
});

test("the stitch dialog asks which clips need converting, starts nothing before the answer, and offers the conversion", async () => {
  const tracks = [{ index: 0, name: "Game", sample_rate: 48000, channels: 2 }];
  const c1 = clip("a", 50, 0, { codec: "av110_bit", tracks });
  const c2 = clip("b", 52, 0, { codec: "av110_bit", tracks });
  openLibrary(c1, c2);
  m.jobs.set([]);
  // b was trimmed without re-encoding: the same format as a, and its file hides footage.
  page.answers.stitch_preflight = () => ["b"];
  page.answers.stitch_clips = () => job("78", "waiting", { kind: "stitch_clips", clip_ids: ["a", "b"] });

  document.body.children = [];
  let dialog;
  try {
    dialog = m.draw(m.StitchDialog, { clipIds: ["a", "b"], clips: [c1, c2], onClose: () => {} });
    const checks = () => dialog.find("input").filter((i) => i.props.type === "checkbox");
    const start = (name) => dialog.find("button", name)[0];
    same(told("stitch_preflight"), [{ clipIds: ["a", "b"] }]);
    eq(checks().length, 1, "by the Library's list these two can be copied: only Delete original clips after");
    eq(start("Stitch together").props.disabled, true, "nothing starts before the answer");

    await new Promise((go) => setImmediate(go));
    dialog.again();
    eq(checks().length, 2, "Convert to match is offered for the trimmed clip");
    eq(checks()[0].props.checked, false, "and is not chosen for the user");
    eq(start("Stitch together").props.disabled, true, "not without the opt-in");
    eq(dialog.find("span", "Cannot stitch losslessly: 1 clip was trimmed without re-encoding.").length > 0, true);
    eq(dialog.find("span", "Trimmed without re-encoding — can only be joined by converting").length > 0, true, "the row says why");

    checks()[0].props.onChange({ target: { checked: true } });
    dialog.again();
    eq(start("Convert & stitch").props.disabled, false);
    eq(dialog.find("span", "Convert target: 1440p · 60 fps · SDR · HEVC · 1 track").length > 0, true, "no card with AV1 is known here");
    eq(dialog.find("span", "Will convert: 1440p SDR AV1 → 1440p SDR HEVC").length, 2, "both rows change format then");
    m.hardware.set({ card: { supports_av1_10bit: true }, problem: null });
    dialog.again();
    eq(dialog.find("span", "Convert target: 1440p · 60 fps · SDR · AV1 · 1 track").length > 0, true, "the format the job will write");
    eq(dialog.find("span", "Will convert: trimmed without re-encoding").length, 1, "only the trimmed clip is the reason");
    start("Convert & stitch").props.onClick();
    await new Promise((go) => setImmediate(go));
    same(told("stitch_clips"), [{ clipIds: ["a", "b"], title: null, allowConvert: true, deleteOriginals: false }]);
  } finally {
    m.hardware.set({ card: null, problem: null });
    dialog?.leave();
    delete document.body.children;
  }

  // When the program cannot say, the dialog is as it was: the job then refuses for itself.
  page.asked.length = 0;
  page.answers.stitch_preflight = () => {
    throw new Error("The catalogue is busy");
  };
  document.body.children = [];
  try {
    dialog = m.draw(m.StitchDialog, { clipIds: ["a", "b"], clips: [c1, c2], onClose: () => {} });
    await new Promise((go) => setImmediate(go));
    dialog.again();
    eq(dialog.find("button", "Stitch together")[0].props.disabled, false, "it can still be started");
    eq(dialog.find("input").filter((i) => i.props.type === "checkbox").length, 1);
  } finally {
    dialog?.leave();
    delete document.body.children;
  }
});
