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
  export { useSavedAtOnce } from "./start/FirstStart";
  export { config } from "./state/config";
  export { question } from "./state/question";
  export { telemetry } from "./state/recorder";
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
  const page = { again: 0 };
  const anew = async () => void page.again++;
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
    saved: () => program.asked.filter(([c]) => c === "update_config").map(([, a]) => a.config.buffer),
  });
  await page.settle();
  return page;
}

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
