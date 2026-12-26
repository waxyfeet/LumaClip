// Tests of the screenshots: the part that is kept with its undo, deleting, copying, and
// their row in the Library.
import assert from "node:assert/strict";
import { beforeEach, mock, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const page = openPage();
const m = await loadWindow(`
  export { startKeys } from "./kit/keys";
  export { Toasts } from "./kit/Toasts";
  export { Evening } from "./library/Evening";
  export { blocks } from "./library/place";
  export { mainOf, shelvesOf } from "./library/shelf";
  export { useLibraryKeys } from "./library/useLibraryKeys";
  export { Frame } from "./shot/Frame";
  export { Shot } from "./shot/Shot";
  export { library, readScreenshots, refreshLibrary, removeClips, telling } from "./state/library";
  export { cropHistories, cropShot, deleted, going, renameShot, sayShotsKept } from "./state/shots";
  export { hear } from "./state/start";
  export { act, dismissToast, toasts } from "./state/toasts";
  export { openClip, openLibrary, openNight, openSettings, openShot, showStart, view } from "./state/view";
  export { cropOf, cropView, frameOf, pull } from "./utils/crop";
`);
m.startKeys();
// Time passes only when a test says so: how busy the computer is makes no difference.
mock.timers.enable({ apis: ["setTimeout", "Date"], now: new Date(2026, 11, 25, 22) });
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const ALL = { width: 2560, height: 1440 };
const box = (x, y, width, height) => ({ x, y, width, height });
const LEFT = box(0, 0, 1280, 1440);
const CORNER = box(1280, 720, 1280, 720);

const shot = (id, minute, more = {}) => ({
  id, title: `Hades II — Dec 25 21:${minute}:00`, game_name: "Hades II", game_exe: "hades2.exe", starred: false,
  file_path: `D:\\Clips\\${id}.png`, created_at: new Date(2026, 11, 25, 21, minute).toISOString(), ...ALL, is_hdr: false,
  crop: null, picture_bytes: 6_400_000, has_original: false, ...more,
});

/** So many clips of one evening in December, some minutes apart. */
const clipsOf = (day, n) =>
  Array.from({ length: n }, (_, i) => {
    const when = new Date(2026, 11, day, 21, 10 * i).toISOString();
    return {
      id: `clip-${day}-${i}`, title: "Hades II", game_name: "Hades II", game_exe: "hades2.exe", starred: false, origin: "replay",
      created_at: when, recorded_at: when, reviewed_at: null, duration_ms: 60_000, width: 2560, height: 1440, fps: 60,
      codec: "av1", is_hdr: false, file_size_bytes: 1000, file_path: `D:\\Clips\\${day}-${i}.mp4`, markers: [], edit: null,
      moment_ms: null, thumbnail_path: null,
    };
  });

/** The program behind the window, as far as it knows about screenshots. */
let program;
const known = (id) => program.shots.find((s) => s.id === id) ?? assert.fail(`${id} is not in the list`);
Object.assign(page.answers, {
  list_clips: () => [],
  list_play_sessions: () => [],
  list_screenshots: () => structuredClone(program.shots),
  crop_screenshot: ({ id, crop }) => void (known(id).crop = crop),
  rename_screenshot: ({ id, title }) => void (known(id).title = title),
  copy_screenshot: () => ({ bytes: 6_400_000, as_jpeg: false }),
  delete_screenshot({ id }) {
    program.gone.push(known(id));
    program.shots = program.shots.filter((s) => s.id !== id);
    return { undo_secs: 10, for_good: id === "too-large" };
  },
  undo_delete_screenshots({ ids }) {
    const back = program.gone.filter((s) => ids.includes(s.id));
    program.gone = program.gone.filter((s) => !ids.includes(s.id));
    program.shots = [...back, ...program.shots].sort((a, b) => (a.created_at < b.created_at ? 1 : -1));
    return back.length;
  },
});
const ANSWERS = { ...page.answers };
const asked = (command) => page.asked.filter(([c]) => c === command).map(([, args]) => args);
const failing = async (command, why, run) => {
  page.answers[command] = () => Promise.reject(why);
  await run();
  page.answers[command] = ANSWERS[command];
};
/** The program answers this command only when `run` is over, or when that calls `next`. */
const late = async (command, run) => {
  const waiting = [];
  page.answers[command] = (args) => new Promise((go) => waiting.push(() => go(ANSWERS[command](args))));
  const next = () => (waiting.shift()(), settled());
  try {
    await run(next);
  } finally {
    // Also when it went wrong, or everything after it would wait for these answers.
    page.answers[command] = ANSWERS[command];
    while (waiting.length > 0) await next();
  }
};

/** Says "Library", or shows the screenshot that is open, as App.tsx does. */
function Screen() {
  const { screen } = m.view.get();
  return [screen.name === "shot" ? { type: m.Shot, key: screen.id, props: { id: screen.id } } : { type: "main", props: { children: "Library" } }];
}
let screen = null;
/** All that has been answered by now is on screen. */
async function settled() {
  await new Promise((go) => setImmediate(go));
  screen?.again();
}
const later = (seconds) => (mock.timers.tick(seconds * 1000), settled());
/** These are in the Library, newest first; the first one is open. */
function begin(...shots) {
  screen?.leave();
  program = { shots: structuredClone(shots), gone: [] };
  m.library.set((l) => ({ ...l, clips: [], screenshots: shots, loaded: true, mediaBase: "http://here" }));
  m.openShot(shots[0].id);
  screen = m.draw(Screen);
}
const press = async (key, more) => {
  const used = page.press(key, more);
  await settled();
  return used;
};
const button = (label) => screen.find("button").find((b) => (b.props["aria-label"] ?? "") === label) ?? screen.find("button", label)[0];
const now = (id = "a") => m.library.get().screenshots.find((s) => s.id === id)?.crop;
const isOpen = () => m.view.get().screen.id ?? m.view.get().screen.name;
const told = () => m.toasts.get().map((t) => t.text);
const CTRL = { ctrlKey: true };

beforeEach(() => {
  screen?.leave();
  screen = null;
  page.asked.length = 0;
  Object.assign(page.answers, ANSWERS);
  m.cropHistories.set(new Map());
  m.going.set([]);
  m.deleted.set([]);
  for (const { id } of m.toasts.get()) m.dismissToast(id);
});

test("the frame goes where it is pulled, and stays in the picture", () => {
  const frame = box(400, 300, 800, 600);
  const pull = (grip, dx, dy) => m.pull(frame, grip, dx, dy, ALL);
  same(pull("inside", 100, -50), box(500, 250, 800, 600));
  same(pull("inside", -9999, 9999), box(0, 840, 800, 600), "its size stays at the edge");
  same(pull("nw", 100, 50), box(500, 350, 700, 550), "the corner across from it stays");
  same(pull("se", 100, 50), box(400, 300, 900, 650));
  same(pull("n", 100, 50), box(400, 350, 800, 550), "a side only goes one way");
  same(pull("e", 9999, 50), box(400, 300, 2160, 600));
  same(pull("w", 9999, 0), box(1168, 300, 32, 600), "it does not go through the other side");
  same(pull("s", 0, -9999), box(400, 300, 800, 32));
  same(pull("sw", 0.4, 0.6), box(400, 300, 800, 601), "whole pixels");
});

test("a new frame is drawn in every direction, and is never too small to see", () => {
  const draw = (x, y, dx, dy, all = ALL) => m.pull(box(x, y, 0, 0), "new", dx, dy, all);
  same(draw(400.4, 300.2, 800, 600), box(400, 300, 800, 600));
  same(draw(1200, 900, -800, -600), box(400, 300, 800, 600), "to the left and up");
  same(draw(400, 300, 5, 3), box(400, 300, 32, 32));
  same(draw(2559, 1439, 5, 3), box(2528, 1408, 32, 32), "also in the corner");
  same(draw(2000, 100, 9999, -9999), box(2000, 0, 560, 100));
  same(draw(5, 5, 100, 100, { width: 20, height: 1440 }), box(0, 5, 20, 100), "a picture narrower than that");
});

test("all of the picture is no crop", () => {
  eq(m.cropOf(box(0, 0, 2560, 1440), ALL), null);
  same(m.cropOf(LEFT, ALL), LEFT);
  same(m.frameOf({ ...ALL, crop: null }), box(0, 0, 2560, 1440));
  eq(m.cropView({ ...ALL, crop: null }), undefined);
  same(m.cropView({ ...ALL, crop: box(256, 0, 1280, 720) }), { objectViewBox: "inset(0% 40% 50% 10%)" }, "top, right, bottom, left");
});

test("Undo leads back to the screenshot as it was taken, and Redo on again", async () => {
  begin(shot("a", 14));
  eq(button("Undo").props.disabled, true, "nothing was done yet");
  m.cropShot(m.library.get().screenshots[0], LEFT);
  m.cropShot(m.library.get().screenshots[0], CORNER);
  await settled();
  same([now(), known("a").crop], [CORNER, CORNER], "on screen and with the program");
  eq(screen.find("span", "1280 x 720 of 2560 x 1440").length, 1);

  button("Undo").props.onClick();
  await settled();
  same([now(), known("a").crop], [LEFT, LEFT]);
  await press("z", CTRL);
  same([now(), known("a").crop], [null, null], "all of it");
  eq(button("Undo").props.disabled, true);
  eq(await press("z", CTRL), true, "further back there is nothing");
  eq(now(), null);

  await press("y", CTRL);
  button("Redo").props.onClick();
  await settled();
  same([now(), known("a").crop], [CORNER, CORNER]);
  eq(button("Redo").props.disabled, true);
  await press("z", CTRL);
  await press("z", { ...CTRL, shiftKey: true });
  same(now(), CORNER, "the other key for Redo");
});

test("a screenshot that was cropped some other time can be had back whole", async () => {
  begin(shot("a", 14, { crop: LEFT }), shot("b", 12));
  eq(button("Undo").props.disabled, false);
  await press("z", CTRL);
  same([now(), known("a").crop], [null, null]);
  // Off to another one and back again: the steps are still there.
  await press("ArrowRight");
  eq(isOpen(), "b");
  eq(button("Redo").props.disabled, true, "each has steps of its own");
  await press("ArrowLeft");
  await press("y", CTRL);
  same(now(), LEFT);
});

test("a crop that was not kept is taken back on screen, and that is said", async () => {
  begin(shot("a", 14, { crop: LEFT }));
  await failing("crop_screenshot", "The catalogue is in use by another program.", async () => {
    m.cropShot(m.library.get().screenshots[0], CORNER);
    same(now(), CORNER, "at once");
    await settled();
  });
  await settled();
  same(now(), LEFT);
  same(told(), ["The crop was not kept: The catalogue is in use by another program."]);
  await press("z", CTRL);
  eq(now(), null, "Undo goes on from what is there");
});

/** The frame over a picture that is shown at half its size. */
function openFrame() {
  const state = { moving: null, ended: [] };
  const Cropping = () => [
    {
      type: m.Frame,
      props: {
        shot: m.library.get().screenshots[0], scale: 0.5, moving: state.moving,
        setMoving: (frame) => void (state.moving = frame), end: (keep) => state.ended.push(keep),
      },
    },
  ];
  const drawn = m.draw(Cropping);
  const mouse = (what, grip, x, y, more = {}) => {
    const target = { dataset: { grip }, setPointerCapture() {} };
    const currentTarget = { getBoundingClientRect: () => ({ left: 100, top: 50 }) };
    const area = drawn.find("div").find((el) => el.props.className === "shot-cropping");
    area.props[what]({ button: 0, clientX: x, clientY: y, target, currentTarget, preventDefault() {}, ...more });
    drawn.again();
  };
  return Object.assign(state, { drawn, mouse });
}

test("a key that is held moves the frame in one step, and only its last place is written", async () => {
  begin(shot("a", 14, { crop: LEFT }));
  screen.leave();
  const frame = openFrame();
  const arrow = (key, more) => (page.press(key, more), frame.drawn.again());
  arrow("ArrowRight");
  for (let i = 0; i < 5; i++) arrow("ArrowRight", { repeat: true });
  arrow("ArrowUp", { shiftKey: true });
  await settled();
  same(now(), box(156, 0, 1280, 1414), "26 pixels at a time; with Shift it is sized");
  eq(asked("crop_screenshot").length, 1);
  same(known("a").crop, now());
  same(m.cropHistories.get().get("a").past, [null, LEFT, box(156, 0, 1280, 1440)]);
  page.press("Enter", { repeat: true });
  same(frame.ended, [], "held down since it pressed the button that began this");
  page.press("Enter");
  page.press("Escape");
  page.press("Escape", { repeat: true });
  same(frame.ended, [true, false], "Enter keeps it, Escape does not");
  frame.drawn.leave();
});

test("the mouse draws, moves and sizes the frame, one step each time", async () => {
  begin(shot("a", 14));
  screen.leave();
  const { drawn, mouse, ...frame } = openFrame();
  // On the whole picture there is nothing to move: it draws a new frame, from 200, 100 on.
  mouse("onPointerDown", "inside", 200, 100);
  mouse("onPointerMove", "inside", 202, 101);
  mouse("onPointerUp", "inside", 202, 101);
  eq(now(), null, "a click is no frame");
  mouse("onPointerDown", "inside", 200, 100);
  mouse("onPointerMove", "inside", 300, 150);
  eq(now(), null, "nothing is kept while it is moved");
  mouse("onPointerUp", "inside", 600, 300);
  same(now(), box(200, 100, 800, 400));
  mouse("onPointerDown", "inside", 300, 200);
  mouse("onPointerUp", "inside", 350, 250);
  same(now(), box(300, 200, 800, 400), "now its inside moves it");
  mouse("onPointerDown", "se", 0, 0);
  mouse("onPointerUp", "se", -100, -50);
  same(now(), box(300, 200, 600, 300));
  mouse("onPointerDown", "new", 100, 50, { button: 2 });
  mouse("onPointerUp", "new", 900, 600);
  same(now(), box(300, 200, 600, 300), "only the left button");
  mouse("onPointerDown", "inside", 0, 0);
  mouse("onPointerMove", "inside", 50, 50);
  page.press("Escape");
  mouse("onPointerUp", "inside", 50, 50);
  same(now(), box(300, 200, 600, 300), "Escape lets go of it");
  same(frame.ended, []);
  eq(m.cropHistories.get().get("a").past.length, 3);
  drawn.leave();
});

test("cropping begins with C and ends with it; one step for each part", async () => {
  begin(shot("a", 14));
  await press("c");
  eq(button("Done") !== undefined, true);
  eq(button("Whole picture").props.disabled, true, "it is whole");
  m.cropShot(m.library.get().screenshots[0], LEFT);
  await settled();
  button("Whole picture").props.onClick();
  await settled();
  eq(now(), null);
  await press("z", CTRL);
  same(now(), LEFT, "that is a step as well");
  await press("c");
  eq(button("Crop") !== undefined, true);
  same(now(), LEFT);
});

const listed = () => m.library.get().screenshots.map((s) => s.id);
/** What Undo asked the program to bring back. */
const broughtBack = () => asked("undo_delete_screenshots").map(({ ids }) => ids);

test("a button that was clicked does not keep Space, wherever it is on the screen", () => {
  begin(shot("a", 14));
  const everything = screen.find("div")[0];
  /** Whether the button that gets the keyboard now keeps it. */
  const keeps = (isInside = true) => {
    let kept = true;
    const target = Object.assign(new HTMLButtonElement(), { blur: () => void (kept = false) });
    everything.props.onFocus({ target, currentTarget: { contains: (it) => isInside && it === target } });
    return kept;
  };
  page.point();
  eq(keeps(), false);
  eq(keeps(false), true, "a menu in front of it needs the keyboard");
  page.press("Tab");
  eq(keeps(), true, "whoever goes there with Tab wants to press it");
});

test("deleted screenshots come back with Undo one by one, and are open again", async () => {
  begin(shot("a", 14), shot("b", 12, { crop: LEFT }), shot("c", 10));
  await press("Delete");
  same([isOpen(), listed()], ["b", ["b", "c"]], "the next one is shown");
  same(told(), ["1 screenshot goes to the Recycle Bin."]);
  eq(button("Undo").props.title, "Bring back the deleted screenshot (Ctrl+Z)");
  await press("Delete", { repeat: true });
  eq(isOpen(), "b", "a key that is held does not go on with it");
  await press("Delete");
  same([isOpen(), told()], ["c", ["2 screenshots go to the Recycle Bin."]]);
  eq(button("Undo").props.disabled, false);

  await press("z", CTRL);
  same([isOpen(), listed()], ["b", ["b", "c"]], "the one that was deleted last");
  same(told(), ["1 screenshot goes to the Recycle Bin."], "the other one still does");
  await press("z", CTRL);
  same([isOpen(), listed()], ["a", ["a", "b", "c"]]);
  same(told(), ["1 screenshot back in the Library."]);
  same([broughtBack(), known("a").id], [[["b"], ["a"]], "a"]);
  same([now("b"), asked("crop_screenshot")], [LEFT, []], "no crop was touched by that");
  eq(button("Undo").props.disabled, true);
});

test("the notice brings back all that it names", async () => {
  begin(shot("a", 14), shot("too-large", 12), shot("c", 10));
  await press("Delete");
  await press("Delete");
  const why = "Windows cannot put it into the Recycle Bin.";
  same(told(), [`2 screenshots will be deleted, 1 of them for good: ${why}`]);
  m.act(m.toasts.get()[0]);
  await settled();
  same([isOpen(), listed(), broughtBack()], ["too-large", ["a", "too-large", "c"], [["a", "too-large"]]]);
  same(told(), ["2 screenshots back in the Library."]);

  // The one that was deleted last is open again, whichever was answered first.
  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  let answerFirst;
  page.answers.delete_screenshot = (which) =>
    which.id === "a"
      ? new Promise((go) => (answerFirst = () => go(ANSWERS.delete_screenshot(which))))
      : ANSWERS.delete_screenshot(which);
  await press("Delete");
  await press("Delete");
  answerFirst();
  await settled();
  m.act(m.toasts.get().find((t) => t.action));
  await settled();
  same([isOpen(), listed()], ["b", ["a", "b", "c"]]);
});

test("Undo takes back what was done last, be it a crop, a Redo or a delete", async () => {
  begin(shot("a", 14), shot("b", 12, { crop: LEFT }));
  m.openShot("b");
  screen.again();
  await press("z", CTRL);
  eq(now("b"), null);
  m.openShot("a");
  screen.again();
  await press("Delete");
  await press("y", CTRL);
  same([isOpen(), now("b")], ["b", LEFT], "Redo");
  m.cropShot(m.library.get().screenshots[0], CORNER);
  await settled();
  eq(button("Undo").props.title, "Undo (Ctrl+Z)");

  await press("z", CTRL);
  same([isOpen(), now("b")], ["b", LEFT], "the crop");
  await press("z", CTRL);
  same([isOpen(), now("b")], ["b", null], "the Redo");
  same(broughtBack(), []);
  eq(button("Undo").props.title, "Bring back the deleted screenshot (Ctrl+Z)");
  await press("z", CTRL);
  same([isOpen(), broughtBack()], ["a", [["a"]]], "the delete");
});

test("the key that brought a screenshot back does not go on with its crops while it is held", async () => {
  begin(shot("a", 14, { crop: LEFT }), shot("b", 12));
  await press("Delete");
  await press("z", CTRL);
  for (let i = 0; i < 3; i++) await press("z", { ...CTRL, repeat: true });
  same([isOpen(), now("a")], ["a", LEFT]);
  await press("z", CTRL);
  eq(now("a"), null, "pressed once more it does");
});

test("what is on screen does not wait for the program to delete", async () => {
  begin(shot("a", 14, { crop: LEFT }), shot("b", 12), shot("c", 10));
  await late("delete_screenshot", async () => {
    await press("Delete");
    same([isOpen(), told()], ["b", []], "at once; what becomes of it is not known yet");
    await press("z", CTRL);
    same([isOpen(), listed()], ["a", ["a", "b", "c"]]);
  });
  same([program.shots.map((s) => s.id), program.gone], [["a", "b", "c"], []]);
  same([now("a"), known("a").crop], [LEFT, LEFT], "Undo was for the delete, not for the crop");
  same(told(), ["1 screenshot back in the Library."]);

  await late("delete_screenshot", async () => {
    await press("Delete");
    await press("ArrowRight");
    eq(isOpen(), "c");
    await press("Delete");
    await press("Delete");
    eq(isOpen(), "library", "never at one that is gone");
  });
  same([isOpen(), listed(), told()], ["library", [], ["3 screenshots go to the Recycle Bin."]]);

  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  m.going.set([]);
  m.deleted.set([]);
  await press("Delete");
  await press("Delete");
  await late("undo_delete_screenshots", async () => {
    await press("z", CTRL);
    same([isOpen(), listed(), told()], ["b", ["b", "c"], ["1 screenshot goes to the Recycle Bin."]]);
    await press("z", CTRL);
    same([isOpen(), listed(), told()], ["a", ["a", "b", "c"], []], "the notice names nothing that is there");
  });
});

test("Undo goes on in the order of the deletes while only some of them are answered", async () => {
  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  await late("delete_screenshot", async (next) => {
    await press("Delete");
    await press("Delete");
    await next();
    same([isOpen(), listed(), told()], ["c", ["c"], ["1 screenshot goes to the Recycle Bin."]]);
    await press("z", CTRL);
    same([isOpen(), listed()], ["b", ["b", "c"]], "the newest, which the program does not even know of");
  });
  same([program.gone.map((s) => s.id), m.going.get().map((g) => g.shot.id)], [["a"], ["a"]]);
});

test("a delete that takes long holds up nothing else", async () => {
  const [clip] = clipsOf(25, 1);
  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  Object.assign(page.answers, {
    list_clips: () => [clip],
    delete_clips: () => ({ token: "t", clip_ids: [clip.id], undo_secs: 10, undo_count: 1, for_good_count: 0, kept: [] }),
    undo_delete: () => 1,
  });
  await press("Delete");
  await late("delete_screenshot", async () => {
    await press("Delete");
    m.act(m.toasts.get()[0]);
    await settled();
    same([program.shots.map((s) => s.id), listed()], [["a", "b", "c"], ["a", "c"]], "the other one is back in the program, too");

    // Clips have nothing to do with it.
    same(await m.refreshLibrary(), [clip]);
    void m.removeClips([clip.id]);
    await settled();
    m.act(m.toasts.get().find((t) => t.text.includes("clip")));
    await settled();
    same(asked("undo_delete"), [{ token: "t" }]);
  });
  same([listed(), m.going.get().map((g) => g.shot.id)], [["a", "c"], ["b"]]);
});

test("the time of a delete ends while the next one is not answered yet", async () => {
  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  await press("Delete");
  await later(6);
  await late("delete_screenshot", async () => {
    await press("Delete");
    await later(5);
    same([m.going.get().map((g) => g.shot.id), told()], [["b"], []]);
  });
  same(told(), ["1 screenshot goes to the Recycle Bin."], "the files of the first one may be gone");
});

test("Undo brings back the newest one first, also after another one came back by the notice", async () => {
  begin(shot("b", 14, { crop: LEFT }), shot("a", 12), shot("c", 10));
  await press("Delete");
  await late("delete_screenshot", async () => {
    await press("Delete");
    m.act(m.toasts.get()[0]);
    await settled();
    eq(isOpen(), "b");
    await press("z", CTRL);
    same([isOpen(), now("b")], ["a", LEFT], "its crop is from before the other delete");
  });
});

test("what the program did not keep is not on screen after Undo either", async () => {
  begin(shot("a", 14), shot("b", 12));
  let refuse;
  page.answers.crop_screenshot = () => new Promise((_, no) => (refuse = no));
  m.cropShot(m.library.get().screenshots[0], LEFT);
  await settled();
  await press("Delete");
  refuse("The catalogue is locked.");
  await settled();
  await press("z", CTRL);
  same([isOpen(), now("a"), known("a").crop], ["a", null, null]);
});

test("what is about the same screenshot is written one after the other", async () => {
  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  const first = () => m.library.get().screenshots[0];
  const n = (...commands) => commands.map((command) => asked(command).length);
  await late("crop_screenshot", async (next) => {
    m.cropShot(first(), LEFT);
    await settled();
    m.cropShot(first(), CORNER);
    void m.renameShot(first(), "Boss down");
    await settled();
    same(n("crop_screenshot", "rename_screenshot"), [1, 0]);
    await next();
    same(n("crop_screenshot", "rename_screenshot"), [2, 0]);
    await next();
    same(n("crop_screenshot", "rename_screenshot"), [2, 1]);
  });
  same([known("a").crop, known("a").title], [CORNER, "Boss down"]);

  await press("Delete");
  await press("Delete");
  await late("undo_delete_screenshots", async (next) => {
    m.act(m.toasts.get()[0]);
    await settled();
    eq(isOpen(), "b");
    await press("Delete");
    same(n("delete_screenshot"), [2], "both of them are being brought back");
    await next();
    same(n("delete_screenshot"), [3]);
  });
  same(listed(), ["a", "c"]);
});

test("those deleted before wait as long as the newest one", async () => {
  begin(shot("a", 14), shot("b", 12), shot("c", 10));
  const offered = () => m.going.get().map((g) => g.shot.id);
  await press("Delete");
  await later(6);
  await press("Delete");
  await later(6);
  same([offered(), told()], [["a", "b"], ["2 screenshots go to the Recycle Bin."]], "the time of the first one would be over");
  await later(3.9);
  same([offered(), button("Undo").props.disabled], [["a", "b"], false]);
  await later(0.2);
  same([offered(), told(), button("Undo").props.disabled], [[], [], true]);
});

test("the last screenshot of an evening leads back to the Library, where Ctrl+Z works too", async () => {
  begin(shot("a", 14));
  await press("Delete");
  eq(isOpen(), "library");
  screen.leave();
  const keys = m.draw(() => (m.useLibraryKeys(() => {}), null));
  eq(page.press("z", CTRL), true);
  await settled();
  same(listed(), ["a"]);
  eq(isOpen(), "library", "nothing opens by itself there");
  same(told(), ["1 screenshot back in the Library."]);
  eq(page.press("z", CTRL), false, "there is nothing more to undo");
  keys.leave();
});

test("a screenshot that could not be deleted is there again, and that is said", async () => {
  begin(shot("a", 14), shot("b", 12));
  const why = "Drive D: is not connected.";
  await late("list_screenshots", async () => {
    await failing("delete_screenshot", why, () => press("Delete"));
    same([isOpen(), listed(), told()], ["a", ["a", "b"], [`Nothing was deleted: ${why}`]], "at once");
  });
  await failing("delete_screenshot", why, async () => {
    page.press("Delete");
    m.openShot("b");
    await settled();
  });
  same([isOpen(), listed()], ["b", ["a", "b"]], "the user has gone on, and stays there");
  same(m.going.get(), []);
  m.sayShotsKept({ kind: "screenshots_kept", kept: [{ title: "Boss", reason: "it is open in another program" }] });
  eq(told().at(-1), '"Boss" was not deleted: it is open in another program.');
});

test("Undo that did not work can be tried again, and the screen is where it was", async () => {
  begin(shot("a", 14), shot("b", 12), shot("c", 10), shot("d", 8));
  await press("Delete");
  await press("Delete");
  const locked = "The catalogue is locked.";
  const two = "2 screenshots go to the Recycle Bin.";
  await late("list_screenshots", async () => {
    await failing("undo_delete_screenshots", locked, () => press("z", CTRL));
    same([isOpen(), listed(), told()], ["c", ["c", "d"], [two, `Not undone: ${locked}`]], "at once");
  });
  await failing("undo_delete_screenshots", locked, async () => {
    page.press("z", CTRL);
    m.openShot("d");
    await settled();
  });
  same([isOpen(), listed()], ["d", ["c", "d"]], "the user has gone on, and stays there");
  await press("z", CTRL);
  await press("z", CTRL);
  same([isOpen(), listed()], ["a", ["a", "b", "c", "d"]], "in the order they went");
  same([m.going.get(), m.deleted.get()], [[], []]);

  // By the notice, in the Library.
  await press("Delete");
  m.openLibrary();
  await failing("undo_delete_screenshots", locked, async () => (m.act(m.toasts.get().find((t) => t.action)), await settled()));
  same([isOpen(), listed()], ["library", ["b", "c", "d"]]);
  m.act(m.toasts.get().find((t) => t.action));
  await settled();
  same(listed(), ["a", "b", "c", "d"]);
});

test("deleted again before the program has said that Undo did not work, it still comes back", async () => {
  begin(shot("a", 14), shot("b", 12));
  await press("Delete");
  page.answers.delete_screenshot = ({ id }) =>
    program.shots.some((s) => s.id === id) ? ANSWERS.delete_screenshot({ id }) : Promise.reject("It is not there.");
  await failing("undo_delete_screenshots", "The catalogue is locked.", async () => {
    page.press("z", CTRL);
    screen.again();
    eq(isOpen(), "a");
    page.press("Delete");
    await settled();
  });
  same([isOpen(), listed(), m.going.get().map((g) => g.shot.id)], ["b", ["b"], ["a"]]);
  await press("z", CTRL);
  same([isOpen(), listed(), m.going.get()], ["a", ["a", "b"], []]);
});

test("where a screenshot cannot be found, Ctrl+Z brings back what the notice tells of", async () => {
  begin(shot("a", 14), shot("b", 12));
  await press("Delete");
  // The file of the one that is open now is gone.
  program.shots = [];
  await m.readScreenshots();
  screen.again();
  eq(screen.find("main").length, 0);
  eq(await press("z", CTRL), true);
  same([isOpen(), listed()], ["a", ["a"]]);
  m.openShot("b");
  screen.again();
  eq(await press("z", CTRL), false, "nothing more to bring back");
});

test("Undo that comes too late says so, and later it is not offered", async () => {
  begin(shot("a", 14), shot("b", 12));
  await press("Delete");
  program.gone = [];
  await press("z", CTRL);
  await settled();
  same([told(), listed()], [["Nothing to bring back."], ["b"]]);
  eq(screen.find("h2", "This screenshot cannot be found").length, 1);

  begin(shot("a", 14), shot("b", 12));
  await press("Delete");
  program.gone = [];
  await failing("list_screenshots", "The catalogue is locked.", () => press("z", CTRL));
  same(told(), ["Nothing to bring back."], "and not that it is there, because it is on screen");

  begin(shot("a", 14), shot("b", 12));
  await press("Delete");
  await later(9.9);
  eq(button("Undo").props.disabled, false);
  await later(0.2);
  same([button("Undo").props.disabled, m.going.get(), m.deleted.get()], [true, [], []]);
});

test("a list that was asked for during a change is not from before it", async () => {
  // The program reads its catalogue first, and then looks for the files.
  const lists = [];
  const slowly = () => {
    const read = ANSWERS.list_screenshots();
    return new Promise((go) => lists.push(() => go(read)));
  };
  const answered = async () => (lists.shift()(), await settled());
  const during = async (command, change, isRight) => {
    for (const first of ["the change", "the list"]) {
      begin(shot("a", 14), shot("b", 12));
      page.answers.list_screenshots = slowly;
      page.asked.length = 0;
      await late(command, async () => {
        change();
        void m.readScreenshots();
        await settled();
        if (first === "the list") await answered();
        eq(isRight(), true, `${command}: ${first} was there first`);
      });
      while (lists.length > 0) {
        await answered();
        eq(isRight(), true, `${command}: ${first} was there first`);
      }
      eq(asked("list_screenshots").length, 2, "it is asked for again");
    }
  };
  await during("delete_screenshot", () => page.press("Delete"), () => listed().join() === "b");
  const crop = () => m.cropShot(m.library.get().screenshots[0], LEFT);
  await during("crop_screenshot", crop, () => now("a")?.width === LEFT.width);
});

test("the screenshots are read one at a time, and once more for all who asked meanwhile", async () => {
  begin(shot("a", 14));
  const reads = () => asked("list_screenshots").length;
  await late("list_screenshots", async (next) => {
    const all = Promise.all([m.readScreenshots(), m.readScreenshots(), m.readScreenshots()]);
    await settled();
    eq(reads(), 1);
    await next();
    eq(reads(), 2);
    await next();
    same([await all, reads()], [[true, true, true], 2]);
  });
  // The clips are read until nothing changes while they are; that is no reason to read these again.
  page.asked.length = 0;
  let done;
  void m.telling(new Promise((go) => (done = go)));
  void m.refreshLibrary();
  await settled();
  done();
  await settled();
  same([asked("list_clips").length, reads()], [2, 1]);
});

test("a new screenshot is not shown behind Settings, nor in the middle of a round", () => {
  m.openLibrary();
  m.hear({ kind: "screenshot_saved", screenshot_id: "a", game_name: "Hades II", is_hdr: true });
  const notices = m.draw(m.Toasts);
  const offered = () => (notices.again(), notices.find("button", "Show it").length === 1);
  same(told(), ["Screenshot saved: Hades II, in HDR"]);
  eq(offered(), true);
  m.openSettings();
  eq(offered(), false);
  m.showStart(true);
  eq(offered(), false);
  m.showStart(false);
  m.openNight("2026-12-25");
  eq(offered(), false, "what was decided in it would be lost");
  m.openClip("c");
  eq(offered(), true, "an edit is kept with its clip");
  m.act(m.toasts.get()[0]);
  eq(isOpen(), "a");
  notices.leave();
});

test("the part that is kept is copied, and what is different about the copy is said", async () => {
  begin(shot("a", 14, { crop: LEFT }));
  await press("c", CTRL);
  same(asked("copy_screenshot"), [{ id: "a", crop: LEFT }]);
  eq(screen.find("button", "Copied. Press Ctrl+V in Discord").length, 1);
  same(told(), [], "the button says it");

  page.answers.copy_screenshot = () => ({ bytes: 8_900_000, as_jpeg: true });
  await press("c", CTRL);
  same(told(), ["Copied as a JPEG of 8.5 MB: the picture as it was taken is too large for Discord."]);
  m.cropShot(m.library.get().screenshots[0], null);
  await failing("copy_screenshot", "Another program is using the clipboard. Try again.", () => press("c", CTRL));
  same(told(), ["Not copied: Another program is using the clipboard. Try again."]);
  eq(screen.find("button", "Copy for Discord").length, 1, "it can be tried again");
});

test("what was copied last is on the clipboard, and the button never says so of anything else", async () => {
  begin(shot("a", 14), shot("b", 12));
  const says = (text) => screen.find("button", text).length === 1;
  const DONE = "Copied. Press Ctrl+V in Discord";
  let clipboard = null;
  const open = [];
  page.answers.copy_screenshot = (what) =>
    new Promise((go, no) => {
      const answer = () => ((clipboard = what), go({ bytes: 1, as_jpeg: what.id === "a" }));
      open.push((why) => (why ? no(why) : answer()));
    });
  const made = () => asked("copy_screenshot").map(({ id }) => id).join("");
  const ready = async (why) => (open.shift()(why), await settled());

  m.openShot("b");
  screen.again();
  await press("c", CTRL);
  await press("c", CTRL);
  eq(says("Copying"), true);
  await ready();
  same([says(DONE), made(), open.length], [true, "b", 0], "once is enough");
  m.openShot("a");
  screen.again();
  page.asked.length = 0;

  await press("c", CTRL);
  m.cropShot(m.library.get().screenshots[0], LEFT);
  await settled();
  eq(says("Copy for Discord"), true, "this part has not been copied");
  await press("c", CTRL);
  await ready();
  same([says("Copying"), made(), told()], [true, "aa", []], "that was all of it, and nobody wants it any more");
  await ready();
  same([says(DONE), clipboard], [true, { id: "a", crop: LEFT }]);
  await press("z", CTRL);
  eq(says(DONE), false, "all of it is another part again");

  await press("c", CTRL);
  await press("ArrowRight");
  await press("c", CTRL);
  await press("ArrowLeft");
  await press("ArrowRight");
  await press("c", CTRL);
  await ready();
  eq(made(), "aaab", "one that was overtaken is not made at all");
  await ready();
  same([isOpen(), says(DONE), clipboard], ["b", true, { id: "b", crop: null }]);

  await press("c", CTRL);
  await press("ArrowLeft");
  await press("c", CTRL);
  const before = told();
  await ready("Another program is using the clipboard.");
  same(told(), before, "nobody wants the one that did not work any more");
  await ready();
  eq(says(DONE), true);
});

test("an emptied name is the automatic one again", async () => {
  begin(shot("a", 14, { title: "Boss down" }));
  await m.renameShot(m.library.get().screenshots[0], "  ");
  eq(m.library.get().screenshots[0].title, "Hades II — Dec 25 21:14");
  same(asked("rename_screenshot"), [{ id: "a", title: "" }], "the program makes it up");
  page.asked.length = 0;
  await m.renameShot(shot("a", 14, { title: "Boss down" }), " Boss down ");
  same(asked("rename_screenshot"), [], "it is the same");
});

test("a screenshot that is not in the list is looked for once more", async () => {
  begin(shot("a", 14));
  program.shots.push(shot("new", 20));
  m.openShot("new");
  screen.again();
  eq(screen.find("h2").length, 0, "nothing is said before that");
  await settled();
  eq(screen.find("h1", "Hades II").length, 1);
  m.openShot("gone");
  screen.again();
  await settled();
  eq(screen.find("h2", "This screenshot cannot be found").length, 1);
  await press("Escape");
  eq(isOpen(), "library");
});

/** An evening of the Library with four cards in a row. */
const evening = (shelf) => m.draw(m.Evening, { shelf, name: "Tonight", beside: "Friday 25 December", first: true, whole: true, columns: 4, open: null });

test("the first evening with clips has the main button, whatever stands above it", () => {
  const Shelves = ({ shelves }) =>
    shelves.map((shelf, i) => ({
      type: m.Evening,
      props: { shelf, name: shelf.evening, beside: "", first: i === 0, main: i === m.mainOf(shelves), whole: true, columns: 4, open: null },
    }));
  const buttons = (shelves) => {
    const drawn = m.draw(Shelves, { shelves });
    const all = drawn.find("button", "Go through").map((b) => [b.props.className, b.props.children]);
    drawn.leave();
    return all;
  };
  const clips = [...clipsOf(23, 2), ...clipsOf(22, 2)];
  const [main, other] = [["btn main", "Go through the night"], ["btn plain", "Go through it"]];
  same(buttons(m.shelvesOf(clips, [])), [main, other]);
  same(buttons(m.shelvesOf(clips, [], [], [shot("a", 14)])), [main, other], "one with nothing but screenshots");
  eq(m.mainOf(m.shelvesOf([], [], [], [shot("a", 14)])), -1);
});

test("the Library shows one row of an evening's screenshots, and all of them after a click", () => {
  const shots = Array.from({ length: 21 }, (_, i) => shot(`s${i}`, 50 - i));
  m.library.set((l) => ({ ...l, clips: [], screenshots: shots, mediaBase: "http://here" }));
  const [shelf] = m.shelvesOf([], [], [], shots);
  const drawn = evening(shelf);
  eq(drawn.find("span", "Friday 25 December, 21 screenshots").length, 1);
  const small = () => drawn.find("button").filter((b) => b.props["data-shot"]);
  eq(small().length, 7, "eight in a row, the last of them is the button");
  eq(drawn.find("img")[0].props.src, "http://here/shot/s0?v=1");
  drawn.find("button", "Show all 21")[0].props.onClick();
  drawn.again();
  eq(small().length, 21);
  small()[20].props.onClick();
  eq(isOpen(), "s20");
  drawn.find("button", "Show fewer")[0].props.onClick();
  drawn.again();
  eq(small().length, 7);
  drawn.leave();

  const eight = evening(m.shelvesOf([], [], [], shots.slice(0, 8))[0]);
  eq(eight.find("button", "Show").length, 0, "a full row needs no button");
  eight.leave();
});
