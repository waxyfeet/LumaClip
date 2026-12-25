// Tests of Save in Settings, pressed while a program that was typed is still being looked at.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const program = openPage();
const { config, draw, NORMAL, useSaveButton, useSettingsForm } = await loadWindow(`
  export { useSaveButton, useSettingsForm } from "./settings/form";
  export { NORMAL } from "./settings/normal";
  export { config } from "./state/config";
`);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
const answered = () => new Promise((go) => setImmediate(go));

/** The dialog without its rows: Save, a changed setting, and what looks at a typed program. */
function openSettings() {
  const settings = structuredClone(NORMAL);
  Object.assign(settings.video, { ignored_game_executables: [], forced_game_executables: [] });
  settings.buffer.clips_dir = "D:\\Videos\\LumaClip";
  config.set(settings);
  program.asked.length = 0;
  program.answers = { get_config: () => config.get(), get_autostart: () => ({ on: false, blocked_by_windows: false }) };
  const page = { pressed: [] };
  const drawn = draw(() => {
    const { form, save } = useSettingsForm();
    const button = useSaveButton(form.isChecking, (now, waited) => {
      page.pressed.push({ now, waited, missing: form.checkFailed });
      void save();
    });
    Object.assign(page, { form, button });
    return null;
  });
  return Object.assign(page, {
    /** As the list of programs does it; `answer` is what Windows says about the path. */
    async look(path, answer) {
      try {
        await page.form.checkWith(answer);
        page.form.change((d) => d.video.forced_game_executables.push(path));
      } catch {
        // The list says why.
      }
    },
    async redraw() {
      await answered();
      drawn.again();
      await answered();
    },
    saved: () => program.asked.filter(([c]) => c === "update_config").map(([, a]) => a.config.video),
  });
}
/** What Windows says, when it is told to. */
function answer() {
  let give;
  const promise = new Promise((yes, no) => (give = { yes, no }));
  return Object.assign(promise, give);
}

test("Save waits for a look that ends well, and has the program then", async () => {
  const page = openSettings();
  const windows = answer();
  page.form.change((d) => (d.video.fps = 120));
  void page.look("D:\\Games\\cloud.exe", windows);
  await page.redraw();
  page.button.press(true);
  await page.redraw();
  same([page.button.waits, page.pressed], [true, []], "still looking");
  windows.yes();
  await page.redraw();
  same(page.pressed, [{ now: true, waited: true, missing: null }], "with \"now\"");
  same(page.saved().map((v) => [v.fps, v.forced_game_executables]), [[120, ["D:\\Games\\cloud.exe"]]]);
  await page.redraw();
  same([page.button.waits, page.pressed.length], [false, 1], "once");
  page.button.press(false);
  same(page.pressed.length, 2, "at once when nothing is looked at");
  await answered();
});

test("Save comes after a look that ends badly, too, and knows why", async () => {
  const page = openSettings();
  const [first, second] = [answer(), answer()];
  page.form.change((d) => (d.video.fps = 120));
  void page.look("D:\\Games\\clod.exe", first);
  void page.look("D:\\Games\\cloud.exe", second);
  await page.redraw();
  page.button.press(false);
  first.no("No program was found.");
  await page.redraw();
  same(page.pressed, [], "one is still being looked at");
  second.yes();
  await page.redraw();
  same(page.pressed, [{ now: false, waited: true, missing: "No program was found." }], "what is missing is not forgotten");
  same(page.saved().map((v) => [v.fps, v.forced_game_executables]), [[120, ["D:\\Games\\cloud.exe"]]]);
});

test("whoever leaves while Save waits has not saved", async () => {
  const page = openSettings();
  const windows = answer();
  void page.look("D:\\Games\\cloud.exe", windows);
  await page.redraw();
  page.button.press(false);
  page.button.forget();
  windows.yes();
  await page.redraw();
  same([page.pressed, page.saved()], [[], []]);
});
