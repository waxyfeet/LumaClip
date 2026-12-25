// Tests of what the program makes only while somebody waits for it: the film for normal
// screens and the sound tracks. Making them takes from the game that is being played.
import assert from "node:assert/strict";
import { mock, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const program = openPage();
const m = await loadWindow(`
  export { Preparing } from "./night/prepare";
  export { usePlayable } from "./night/usePlayable";
  export { waitForFilm, waitForSound } from "./state/making";
  export { telemetry } from "./state/recorder";
`);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

mock.timers.enable({ apis: ["setTimeout"] });
const heard = {};
document.addEventListener = (what, tell) => void (heard[what] = tell);
window.setTimeout = (f, ms) => setTimeout(f, ms);
window.clearTimeout = (timer) => clearTimeout(timer);
/** Lets this much time pass, and everybody hear what was said until then. */
async function pass(ms) {
  mock.timers.tick(ms);
  await new Promise((go) => setImmediate(go));
}
async function see(isSeen) {
  document.hidden = !isSeen;
  heard.visibilitychange?.();
  await pass(0);
}
async function play(game, lamp = "recording") {
  m.telemetry.set({ health: { lamp, game } });
  await pass(0);
}

/** What was asked of the program since the last look: "film a", "stop film a". */
function told() {
  const names = { generate_hdr_preview_proxy: "film", prepare_editor_audio: "sound" };
  return program.asked.splice(0).map(([c, { what, clipId }]) => `${names[c] ?? `stop ${what}`} ${clipId}`);
}
/** What the program is making: how to be done with it, and how it fails. */
const making = {};
const make = (what) => ({ clipId }) =>
  new Promise((done, fail) => (making[`${what} ${clipId}`] = { done, fail: () => fail("Export cancelled") }));
program.answers = { generate_hdr_preview_proxy: make("film"), prepare_editor_audio: make("sound") };

/** Somebody who waits for the film of this clip. */
function wait(clipId, waitFor = m.waitForFilm) {
  const one = { got: [], failed: [] };
  one.leave = waitFor(clipId, (made) => one.got.push(made), (why) => one.failed.push(why));
  return one;
}

test("all who wait for a film get the same one, and the last who leaves stops it", async () => {
  const editor = wait("a");
  const evening = wait("a");
  same(told(), ["film a"], "asked for once");
  editor.leave();
  await pass(1000);
  same(told(), [], "somebody still waits");
  evening.leave();
  const drawnAnew = wait("a");
  await pass(1000);
  same(told(), [], "gone for a moment only");
  making["film a"].done("address");
  await pass(0);
  same([editor.got, evening.got, drawnAnew.got], [[], [], ["address"]]);
  drawnAnew.leave();
  await pass(1000);
  same(told(), [], "there is nothing left to stop");

  const [film, sound] = [wait("b"), wait("b", m.waitForSound)];
  same(told(), ["film b", "sound b"]);
  sound.leave();
  await pass(499);
  same(told(), []);
  await pass(1);
  same(told(), ["stop sound b"]);
  making["sound b"].fail();
  film.leave();
  await pass(500);
  same(told(), ["stop film b"]);
  making["film b"].fail();
  await pass(0);
  same([film, sound].map((one) => [one.got, one.failed]), [[[], []], [[], []]], "nobody hears of it");
});

test("who comes back to a film that was stopped gets a new one, and no error", async () => {
  wait("c").leave();
  await pass(500);
  same(told(), ["film c", "stop film c"]);
  const back = wait("c");
  await pass(1000);
  same(told(), [], "it is still being stopped");
  making["film c"].fail();
  await pass(0);
  same(told(), ["film c"]);
  making["film c"].fail();
  await pass(0);
  same([back.got, back.failed], [[], ["Export cancelled"]], "nobody stopped this one");
  same(told(), [], "whoever wants to try again asks again");
});

test("in a game a film rests while the window is out of sight", async () => {
  await play("Hades II");
  const film = wait("d");
  same(told(), ["film d"], "the window is seen: game or not");
  await pass(60_000);
  await see(false);
  await pass(4999);
  await see(true);
  await pass(60_000);
  same(told(), [], "Alt+Tab passed by");
  await see(false);
  await pass(5000);
  same(told(), ["stop film d"]);
  making["film d"].fail();
  await pass(60_000);
  const other = wait("e");
  other.leave();
  await pass(60_000);
  same(told(), [], "nothing is begun either");
  await see(true);
  same(told(), ["film d"], "begun again");

  // The game closes behind the window.
  await see(false);
  await pass(5000);
  making["film d"].fail();
  await play("Hades II", "closed");
  same(told(), ["stop film d", "film d"], "now it takes nothing from anybody");
  await pass(60_000);
  await play("Hades II");
  await pass(5000);
  same(told(), ["stop film d"], "started again");
  await see(true);
  making["film d"].done("address");
  await pass(0);
  same([film.got, film.failed, told()], [["address"], [], []], "it was done before it could be stopped");
  film.leave();
  await play(null, "waiting");
});

test("in the evening the next clip does not wait for a film that nobody wants any more", async () => {
  const preparing = new m.Preparing();
  const has = {};
  const open = (id) =>
    m.draw(() => {
      has[id] = m.usePlayable({ id, tracks: [], file_size_bytes: 1 }, true, preparing);
      return null;
    });
  const [first, next] = [open("f"), open("g")];
  // The page can play neither.
  for (const { cannotPlay } of [has.f, has.g]) cannotPlay();
  for (const player of [first, next]) player.again();
  await pass(0);
  same(told(), ["film f"], "one at a time");
  first.leave();
  await pass(0);
  same(told(), ["film g"]);
  await pass(500);
  same(told(), ["stop film f"]);
  making["film g"].done("address");
  await pass(0);
  next.again();
  same(has.g.film, "preview");
});
