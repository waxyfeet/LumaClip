// Tests of changing something on the first-start page: it counts at once, except where a
// game or clips would pay for it.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const program = openPage();
const m = await loadWindow(`
  export { useSettingsForm } from "./settings/form";
  export { NORMAL } from "./settings/normal";
  export { waitingText } from "./settings/words";
  export { storageCapClipsText, storageCapFootnote } from "./start/Choices";
  export { FirstStart, useSavedAtOnce } from "./start/FirstStart";
  export { config, hardware } from "./state/config";
  export { bytesAtMbps } from "./utils/recording";
  export { question } from "./state/question";
  export { telemetry } from "./state/recorder";
  export { toasts } from "./state/toasts";
  export { showStart, view } from "./state/view";
`);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
const answered = () => new Promise((go) => setImmediate(go));

const HEALTH = { lamp: "recording", ready_secs: 84, target_secs: 120, game: null, recording_secs: null, problems: [] };
const DESKTOP = HEALTH;
const GAME = { ...HEALTH, game: "Hades II" };

/** The page without its words, while this is being recorded. */
async function openStart(health, overLimit = 0) {
  const settings = structuredClone(m.NORMAL);
  Object.assign(settings.video, { ignored_game_executables: [], forced_game_executables: [] });
  Object.assign(settings.buffer, { clips_dir: "D:\\Videos\\LumaClip", max_unstarred_storage_gb: 200, replay_duration_secs: 120 });
  m.config.set(settings);
  m.telemetry.set({ health });
  m.toasts.set([]);
  program.asked.length = 0;
  program.answers = {
    get_config: () => m.config.get(),
    get_autostart: () => ({ on: false, blocked_by_windows: false }),
    get_storage_outlook: ({ capGb }) => ({
      used_bytes: 1.8e11, starred_bytes: 0, cap_bytes: capGb * 1024 ** 3, room_for: 0, next_ids: [], next_bytes: 0,
      over_count: overLimit, over_bytes: overLimit * 1e9, over_for_good: 0, for_good: null, elsewhere: 0,
      drive: "D:\\", drive_free_bytes: 3e11,
    }),
  };
  const page = { again: 0, restarting: null };
  const anew = async () => {
    page.again++;
    await page.restarting;
  };
  const drawn = m.draw(() => {
    const { form, save } = m.useSettingsForm();
    Object.assign(page, { form }, m.useSavedAtOnce(form, save, anew));
    return null;
  });
  Object.assign(page, {
    async set(edit) {
      page.form.change(edit);
      await page.settle();
    },
    async settle() {
      for (let i = 0; i < 3; i++) {
        await answered();
        drawn.again();
      }
    },
    written: () => program.asked.filter(([c]) => c === "update_config").map(([, a]) => a.config),
    saved: () => page.written().map((config) => config.buffer),
  });
  await page.settle();
  return page;
}

/** The page itself, with its words. */
async function drawStart(card, answers) {
  await openStart(DESKTOP);
  Object.assign(window, {
    setInterval: () => 0,
    clearInterval() {},
    localStorage: { getItem: () => null, setItem() {} },
    __TAURI_EVENT_PLUGIN_INTERNALS__: { unregisterListener() {} },
  });
  m.hardware.set({ card: { gpu_name: "RTX 3070", supports_av1_10bit: true, supports_hevc_10bit: true, ...card }, problem: null });
  const none = () => [];
  Object.assign(program.answers, { list_monitors: none, list_audio_input_devices: none, list_clips: none, list_screenshots: none });
  Object.assign(program.answers, { get_daemon_telemetry: () => ({ health: DESKTOP }), ...answers });
  m.showStart(true);
  const drawn = m.draw(m.FirstStart);
  const settle = async () => {
    for (let i = 0; i < 12; i++) {
      await answered();
      drawn.again();
    }
  };
  const press = async (type, text) => {
    drawn.find(type, text)[0].props.onClick();
    await settle();
  };
  await settle();
  return { ...drawn, settle, press };
}

/** From now on a save is over when the test says so: `next()`, or `next("why")` when it fails. */
function slowSaves() {
  const open = [];
  program.answers.update_config = () => new Promise((go, no) => open.push((why) => (why ? no(why) : go())));
  return (why) => open.shift()(why);
}
const noSound = (d) => (d.sounds.enabled = false);
const noNotice = (d) => (d.show_save_toast = false);
const both = ({ sounds, show_save_toast }) => [sounds.enabled, show_save_toast];

test("one change is saved after the other, however long that takes", async () => {
  const page = await openStart(DESKTOP);
  const next = slowSaves();
  await page.set(noSound);
  await page.set(noNotice);
  same(page.written().map(both), [[false, true]], "the second one waits");
  same(both(page.form.draft), [false, false], "and is on the page");
  next();
  await page.settle();
  same(page.written().map(both), [[false, true], [false, false]]);
  next();
  await page.settle();
  same([both(m.config.get()), page.form.changed, page.written().length], [[false, false], [], 2]);
});

test("only the change that was not taken goes back, and why stays there to be read", async () => {
  const page = await openStart(DESKTOP);
  const next = slowSaves();
  await page.set(noSound);
  await page.set(noNotice);
  next("The drive is full.");
  await page.settle();
  same([both(page.form.draft), page.refused], [[true, false], "The drive is full."]);
  same(both(page.written()[1]), [true, false], "what came after it is saved without it");
  next();
  await page.settle();
  same([both(m.config.get()), page.refused], [[true, false], "The drive is full."], "that was changed before");
  await page.set(noSound);
  next();
  await page.settle();
  same([both(m.config.get()), page.refused], [[false, false], null], "it was taken after all");
  same(m.toasts.get(), [], "the page itself has said it");
});

test("what is put back while it is being saved stays put back", async () => {
  const switches = [
    [(c) => c.sounds.enabled, (d, on) => (d.sounds.enabled = on)],
    // Here Windows has the last word.
    [(c) => c.start_with_windows, (d, on) => (d.start_with_windows = on)],
  ];
  for (const [read, write] of switches) {
    const page = await openStart(DESKTOP);
    const next = slowSaves();
    const { get_autostart } = program.answers;
    program.answers.get_autostart = () => ({ ...get_autostart(), on: m.config.get().start_with_windows });
    const was = read(page.form.draft);
    await page.set((d) => write(d, !was));
    await page.set((d) => write(d, was));
    next();
    await page.settle();
    same([read(page.form.draft), page.written().map(read)], [was, [!was, was]]);
    next();
    await page.settle();
    same([read(page.form.draft), read(m.config.get()), page.form.changed], [was, was, []]);
  }
});

test("a start with Windows does not look refused until Windows has been asked", async () => {
  const page = await openStart(DESKTOP);
  let on = false, tell;
  program.answers.update_config = ({ config }) => void (on = config.start_with_windows);
  program.answers.get_autostart = () => new Promise((go) => (tell = () => go({ on, blocked_by_windows: true })));
  await page.set((d) => (d.start_with_windows = true));
  same([on, page.form.draft.start_with_windows, page.form.autostart.blocked_by_windows], [true, true, false], "it is written");
  tell();
  await page.settle();
  same([page.form.draft.start_with_windows, page.form.autostart.blocked_by_windows], [true, true], "Task Manager has it off");
  same([page.form.changed, page.written().length], [[], 1]);
});

test("a limit that is no longer wanted is neither asked about nor saved", async () => {
  const page = await openStart(DESKTOP, 214);
  const { get_storage_outlook } = program.answers;
  const open = [];
  program.answers.get_storage_outlook = (asked) => new Promise((tell) => open.push(() => tell(get_storage_outlook(asked))));
  const limit = (gb) => (d) => (d.buffer.max_unstarred_storage_gb = gb);
  const counted = async () => {
    open.shift()();
    await page.settle();
    return [m.question.get(), page.saved(), page.form.draft.buffer.max_unstarred_storage_gb];
  };
  await page.set(limit(25));
  await page.set(limit(200));
  same(await counted(), [null, [], 200], "it is as it was");

  await page.set(limit(25));
  await page.set(limit(100));
  same(await counted(), [null, [], 100]);
  // At this very moment the first one is wanted again.
  await page.set(limit(50));
  open.shift()();
  await answered();
  await page.set(limit(100));
  await counted();
  assert.match(m.question.get().title, /at most 100 GB/);
  m.question.get().answer(true);
  await page.settle();
  same([page.saved().map((b) => b.max_unstarred_storage_gb), open], [[100], []]);
});

test("a change made while the question about the limit comes up is not lost with its answer", async () => {
  const page = await openStart(DESKTOP, 214);
  const { get_storage_outlook } = program.answers;
  let go;
  program.answers.get_storage_outlook = (asked) => new Promise((tell) => (go = () => tell(get_storage_outlook(asked))));
  await page.set((d) => (d.buffer.max_unstarred_storage_gb = 25));
  await page.set(noNotice);
  go();
  await page.settle();
  m.question.get().answer(false);
  await page.settle();
  same(page.written().map((c) => [c.buffer.max_unstarred_storage_gb, c.show_save_toast]), [[200, false]]);
});

test("a \"no\" to the limit takes back the limit, not what was changed with it", async () => {
  const page = await openStart(DESKTOP, 214);
  const next = slowSaves();
  await page.set(noSound);
  await page.set(noNotice);
  await page.set((d) => (d.buffer.max_unstarred_storage_gb = 25));
  next();
  await page.settle();
  m.question.get().answer(false);
  await page.settle();
  next();
  await page.settle();
  const all = (c) => [...both(c), c.buffer.max_unstarred_storage_gb];
  same(page.written().map(all), [[false, true, 200], [false, false, 200]]);
  same([all(page.form.draft), page.form.changed, page.refused], [[false, false, 200], [], null]);
});

test("whoever leaves waits for the last change, and for the recorder", async () => {
  const page = await openStart(DESKTOP);
  const next = slowSaves();
  let restarted;
  page.restarting = new Promise((go) => (restarted = go));
  let hasLeft = false;
  const settle = async () => {
    await page.settle();
    return hasLeft;
  };
  await page.set((d) => (d.buffer.replay_duration_secs = 300));
  await page.set(noNotice);
  void page.settled().then(() => (hasLeft = true));
  same(await settle(), false);
  next();
  same([await settle(), page.written().length, page.again], [false, 2, 1], "the second one is being saved");
  next();
  same(await settle(), false, "the recorder is still starting");
  restarted();
  same(await settle(), true);
  hasLeft = false;
  void page.settled().then(() => (hasLeft = true));
  same(await settle(), true, "nothing is under way");
});

test("a page that is being left takes no more changes: they would come too late", async () => {
  let restarted;
  const page = await drawStart({}, { restart_recorder: () => new Promise((go) => (restarted = go)) });
  const now = () => [page.find("div").find((d) => d.props.className === "fs").props.inert, m.view.get().start];
  await page.press("span", "the last 2 minutes");
  await page.press("button", "5 minutes");
  same([typeof restarted, now()], ["function", [false, true]]);
  await page.press("button", "Skip the test");
  same(now(), [true, true], "the recorder is still starting");
  restarted();
  await page.settle();
  same(now(), [true, false]);
  page.leave();
});

test("a format that the card does not have is changed once, also when that cannot be saved", async () => {
  const page = await drawStart({ supports_av1_10bit: false }, { update_config: () => Promise.reject("The drive is full.") });
  const written = program.asked.filter(([c]) => c === "update_config").map(([, a]) => a.config.video.codec);
  same([written, page.find("p", "This could not be changed: The drive is full.").length], [["hevc10_bit"], 1]);
  page.leave();
});

test("whoever leaves is told that a change could not be made: the page is gone by then", async () => {
  const page = await openStart(DESKTOP);
  const next = slowSaves();
  await page.set(noSound);
  void page.settled();
  await page.settle();
  next("The drive is full.");
  await page.settle();
  same(m.toasts.get().map((t) => t.text), ["A change could not be made: The drive is full."]);
});

test("a lower limit asks before clips go because of it", async () => {
  const page = await openStart(DESKTOP, 214);
  await page.set((d) => (d.buffer.max_unstarred_storage_gb = 25));
  same(page.saved(), [], "nothing before the answer");
  assert.match(m.question.get().text, /214 clips/);
  m.question.get().answer(false);
  await page.settle();
  same([page.saved(), page.form.draft.buffer.max_unstarred_storage_gb, page.refused], [[], 200, null], "it stays as it was");
  await page.set((d) => (d.buffer.max_unstarred_storage_gb = 25));
  m.question.get().answer(true);
  await page.settle();
  same(page.saved().map((b) => b.max_unstarred_storage_gb), [25]);

  const roomy = await openStart(DESKTOP, 0);
  await roomy.set((d) => (d.buffer.max_unstarred_storage_gb = 25));
  same([m.question.get(), roomy.saved().length], [null, 1], "no clip goes: nothing to ask");
});

test("another length begins at once with the test, and with the next game when one is recorded", async () => {
  const longer = (d) => (d.buffer.replay_duration_secs = 300);
  const trial = await openStart(DESKTOP);
  await trial.set(longer);
  same([trial.saved().length, trial.again, trial.waiting], [1, 1, null], "the test goes on with it");

  for (const health of [GAME, { ...GAME, lamp: "closed" }, { ...DESKTOP, recording_secs: 30 }]) {
    const page = await openStart(health);
    const before = page.form.saved;
    await page.set(longer);
    same([page.saved().length, page.again], [1, 0], "saved, and nothing of this game is lost");
    same(page.waiting, { game: health.game, before });
    await page.set((d) => (d.video.fps = 120));
    same(page.waiting.before, before, "both wait");
    await page.set((d) => (d.audio.capture_mic_track = !d.audio.capture_mic_track));
    same([page.saved().length, page.again], [3, 0]);
  }
});

test("what waits is said in the words of Settings, until this game is over", async () => {
  const page = await openStart(GAME);
  const said = () => page.waiting && m.waitingText(page.waiting.before, page.form.saved, m.telemetry.get().health);
  const now = async (health) => {
    m.telemetry.set({ health });
    await page.settle();
  };
  await page.set((d) => (d.buffer.replay_duration_secs = 300));
  same(said(), "The new length counts from the next game, so that the last 1:24 stay.");
  await page.set((d) => (d.buffer.replay_duration_secs = 120));
  same(said(), null, "it is as it was");
  await page.set((d) => (d.buffer.replay_duration_secs = 300));
  await now(DESKTOP);
  same(said(), null, "the game is gone");
  await now(GAME);
  same(said(), null, "started again, it is recorded with the new length");
});

test("storage cap copy shows approximate clip counts and neutral footnote", () => {
  const clipBytes = m.bytesAtMbps(20, 120);
  same(
    [25, 50, 100, 200, 500].map((gb) => m.storageCapClipsText(gb, clipBytes)),
    ["~89 clips", "~178 clips", "~357 clips", "~715 clips", "~1,789 clips"]
  );
  same(
    m.storageCapFootnote(30),
    "Estimated for 30-second clips (calm scenes fit more). A clip with a star is never touched and does not count."
  );
  same(
    m.storageCapFootnote(60),
    "Estimated for 1-minute clips (calm scenes fit more). A clip with a star is never touched and does not count."
  );
  same(
    m.storageCapFootnote(90),
    "Estimated with clips of 1 minute 30 seconds (calm scenes fit more). A clip with a star is never touched and does not count."
  );
  same(
    m.storageCapFootnote(120),
    "Estimated for 2-minute clips (calm scenes fit more). A clip with a star is never touched and does not count."
  );
});
