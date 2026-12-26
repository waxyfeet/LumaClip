// Tests of the pure helpers in src/utils/hotkeys.ts. Run with `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/utils/hotkeys.ts");
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const base = {
  save_replay: "Alt+F10",
  save_last_30: null,
  drop_marker: "Alt+F9",
  toggle_manual_record: "Alt+F8",
  toggle_replay: null,
  take_screenshot: "Alt+F1",
};

/** A key press as the browser reports it: `mods` like "ctrl shift", `on` for lock keys and AltGr. */
const press = (key, code, keyCode, mods = "", on = []) => ({
  key,
  code,
  keyCode,
  ctrlKey: mods.includes("ctrl"),
  altKey: mods.includes("alt"),
  shiftKey: mods.includes("shift"),
  metaKey: mods.includes("meta"),
  getModifierState: (name) => on.includes(name),
});
const read = (...args) => m.readKeyPress(press(...args));

test("a pressed key gets the name the recorder knows it by", () => {
  for (const [args, key] of [
    [["F10", "F10", 121, "alt"], "Alt+F10"],
    [["F9", "F9", 120], "F9"],
    [["F12", "F12", 123, "ctrl"], "Ctrl+F12"],
    [["PageDown", "PageDown", 34], "PageDown"],
    [["PageUp", "PageUp", 33, "shift"], "Shift+PageUp"],
    [["Pause", "Pause", 19], "Pause"],
    [["PrintScreen", "PrintScreen", 44], "PrintScreen"],
    [["1", "Numpad1", 97], "Numpad1"],
    [["k", "KeyK", 75, "ctrl alt shift"], "Ctrl+Alt+Shift+K"],
    [["ArrowUp", "ArrowUp", 38, "ctrl alt"], "Ctrl+Alt+Up"],
    [[" ", "Space", 32, "ctrl alt"], "Ctrl+Alt+Space"],
  ]) {
    same(read(...args), { key, why: null }, key);
  }
});

test("what the keyboard types makes no difference", () => {
  same(read("ф", "KeyA", 65, "alt").key, "Alt+A", "Russian");
  same(read("&", "Digit1", 49, "alt").key, "Alt+1", "French: the digits need Shift");
  same(read("!", "Digit1", 49, "ctrl shift").key, "Ctrl+Shift+1", "a digit with Ctrl and Shift");
  same(read("z", "KeyY", 90, "alt").key, "Alt+Z", "German: Windows' number, not the place of the key");
  same(read("Process", "KeyQ", 229, "alt").key, "Alt+Q", "an input method has the key");
});

test("only Ctrl, Alt or Shift so far says nothing yet", () => {
  for (const key of ["Control", "Alt", "AltGraph", "Shift", "Meta"]) {
    same(read(key, `${key}Left`, 17, "ctrl"), { key: null, why: null }, key);
  }
});

test("a key that cannot be chosen says why", () => {
  for (const [args, why] of [
    [["F12", "F12", 123], /^Windows keeps F12/],
    [["F12", "F12", 123, "shift"], /^Windows keeps F12/],
    [["k", "KeyK", 75], /^K alone is needed for typing/],
    [["K", "KeyK", 75, "shift"], /^Shift and K is used for typing/],
    [["ArrowUp", "ArrowUp", 38], /^Up alone/],
    [["c", "KeyC", 67, "ctrl"], /^Ctrl C means something in every program/],
    [["F4", "F4", 115, "alt"], /^Alt F4 means something/],
    [["Tab", "Tab", 9, "ctrl"], /^Tab switches/],
    [["g", "KeyG", 71, "meta"], /Windows key/],
    [["@", "KeyQ", 81, "", ["AltGraph"]], /^Alt Gr types signs/],
    [["Enter", "Enter", 13, "alt"], /^LumaClip cannot use this key/],
    [["ö", "Semicolon", 192, "alt"], /^LumaClip cannot use this key/],
    [["MediaPlayPause", "MediaPlayPause", 179], /F1 to F11, Page Up/],
    [["End", "Numpad1", 35], /Num Lock/],
    [["Clear", "Numpad5", 12], /Num Lock/],
    [["End", "Numpad1", 35, "", ["NumLock"]], /does not go together with Shift/],
  ]) {
    const answer = read(...args);
    same(answer.key, null, args[0]);
    assert.match(answer.why, why, args[0]);
    assert.ok(!answer.why.includes("!"), "no shouting");
  }
});

test("a new key is simply taken", () => {
  same(m.giveKey(base, "take_screenshot", "Ctrl+F12"), {
    hotkeys: { ...base, take_screenshot: "Ctrl+F12" },
    swappedWith: null,
    takenBy: null,
  });
  // Its own key again is not a swap with itself.
  same(m.giveKey(base, "save_replay", "Alt+F10").swappedWith, null);
});

test("two actions swap when one gets the other's key", () => {
  let r = m.giveKey(base, "take_screenshot", "alt+f10");
  same(r.hotkeys, { ...base, take_screenshot: "alt+f10", save_replay: "Alt+F1" });
  same(r.swappedWith, "save_replay");

  r = m.giveKey(base, "save_replay", "Alt+F1");
  same(r.hotkeys, { ...base, save_replay: "Alt+F1", take_screenshot: "Alt+F10" });
  same(r.swappedWith, "take_screenshot");

  // One without a key takes that of another that can be without: the other has none then.
  r = m.giveKey(base, "save_last_30", "Alt+F1");
  same(r.hotkeys, { ...base, save_last_30: "Alt+F1", take_screenshot: null });
  same(r.swappedWith, "take_screenshot");
});

test("an action without a key does not take the key of one that needs it", () => {
  for (const field of ["save_last_30", "toggle_replay"]) {
    const r = m.giveKey(base, field, "Alt+F9");
    same(r, { hotkeys: base, swappedWith: null, takenBy: "drop_marker" }, field);
  }
});

test("the same key on two actions is found, and no key is not the same as no key", () => {
  same(m.sharesKeyWith(base, "save_replay"), null);
  same(m.sharesKeyWith({ ...base, take_screenshot: "ALT+F9" }, "drop_marker"), "take_screenshot");
  same(m.sharesKeyWith({ ...base, take_screenshot: " " }, "take_screenshot"), null);
  // Settings from before some of the keys existed.
  const old = { save_replay: "Alt+F10", drop_marker: "Alt+F9", toggle_manual_record: "Alt+F8" };
  same(m.sharesKeyWith(old, "save_last_30"), null);
  same(m.giveKey(old, "take_screenshot", "Alt+F1").hotkeys, { ...old, take_screenshot: "Alt+F1" });
});

test("what the recorder says about a key stands at the right action", () => {
  const said = [
    "Save clip: Alt+F10 is taken by another program, probably the NVIDIA overlay. Close it or choose another key.",
    'Take a screenshot: Alt+F9 is already the key for "Mark this moment". Choose another key.',
  ];
  assert.match(m.keyWarning("save_replay", "Alt+F10", said), /^Alt\+F10 is taken by another program/);
  assert.match(m.keyWarning("take_screenshot", "Alt+F9", said), /^Alt\+F9 is already/);
  same(m.keyWarning("drop_marker", "Alt+F9", said), null, "the one that works");
  // Sentences that only name the key, in either way of writing it.
  same(m.keyWarning("save_replay", "Alt+F10", ["Alt F10 belongs to another program."]), "Alt F10 belongs to another program.");
  same(m.keyWarning("take_screenshot", "Alt+F1", ["Alt F10 belongs to another program."]), null, "Alt F1 is not Alt F10");
  same(m.keyWarning("take_screenshot", "Alt+F1", ["Ctrl+Alt+F1 is taken."]), null, "nor Ctrl Alt F1");
  same(m.keyWarning("save_last_30", "", ["Alt F10 belongs to another program."]), null, "no key");
});
