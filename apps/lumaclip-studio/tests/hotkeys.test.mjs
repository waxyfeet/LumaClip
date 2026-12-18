// Tests of the pure helpers in src/utils/hotkeys.ts. Run with `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/utils/hotkeys.ts");
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const base = {
  save_replay: "Alt+F10",
  drop_marker: "Alt+F9",
  toggle_manual_record: "Alt+F8",
  toggle_replay: null,
  take_screenshot: "Alt+F1",
};

test("a new key for the screenshot hotkey is simply taken", () => {
  const r = m.assignExclusiveHotkey(base, "take_screenshot", "Ctrl+F12");
  same(r.nextHotkeys, { ...base, take_screenshot: "Ctrl+F12" });
  assert.strictEqual(r.swappedWithLabel, null);
});

test("a key another action has is swapped, also with the screenshot hotkey", () => {
  // Screenshot takes Save Replay's key: Save Replay gets the screenshot's old one.
  let r = m.assignExclusiveHotkey(base, "take_screenshot", "alt+f10");
  same(r.nextHotkeys, { ...base, take_screenshot: "alt+f10", save_replay: "Alt+F1" });
  assert.strictEqual(r.swappedWithLabel, "Save Replay");

  // Save Replay takes the screenshot's key: the screenshot gets Save Replay's old one.
  r = m.assignExclusiveHotkey(base, "save_replay", "Alt+F1");
  same(r.nextHotkeys, { ...base, save_replay: "Alt+F1", take_screenshot: "Alt+F10" });
  assert.strictEqual(r.swappedWithLabel, "Take Screenshot");

  // An unset optional hotkey takes the screenshot's key: the screenshot is left without one.
  r = m.assignExclusiveHotkey(base, "toggle_replay", "Alt+F1");
  same(r.nextHotkeys, { ...base, toggle_replay: "Alt+F1", take_screenshot: null });
  assert.strictEqual(r.swappedWithLabel, "Take Screenshot");
});

test("an unset hotkey does not take the key of an action that needs one", () => {
  const unset = { ...base, take_screenshot: null };
  for (const field of ["take_screenshot", "toggle_replay"]) {
    const r = m.assignExclusiveHotkey(unset, field, "Alt+F9");
    same(r.nextHotkeys, unset, `${field}: nothing changes`);
    assert.strictEqual(r.takenByLabel, "Drop Highlight Pin");
    assert.strictEqual(r.swappedWithLabel, null);
  }
  // With a key of its own to give, the swap goes through.
  const r = m.assignExclusiveHotkey(base, "take_screenshot", "Alt+F9");
  same(r.nextHotkeys, { ...base, take_screenshot: "Alt+F9", drop_marker: "Alt+F1" });
  assert.strictEqual(r.takenByLabel, null);
});

test("settings from before the screenshot hotkey work without the field", () => {
  const old = { save_replay: "Alt+F10", drop_marker: "Alt+F9", toggle_manual_record: "Alt+F8" };
  assert.strictEqual(m.findDuplicateHotkeys(old), null);
  const r = m.assignExclusiveHotkey(old, "take_screenshot", "Alt+F1");
  same(r.nextHotkeys, { ...old, take_screenshot: "Alt+F1" });
});

test("the same key on two actions is reported, the screenshot hotkey included", () => {
  assert.strictEqual(m.findDuplicateHotkeys(base), null);
  const msg = m.findDuplicateHotkeys({ ...base, take_screenshot: "ALT+F9" });
  assert.match(msg, /Drop Highlight Pin and Take Screenshot/);
  // No key is not a duplicate of no key.
  assert.strictEqual(m.findDuplicateHotkeys({ ...base, take_screenshot: null }), null);
  assert.strictEqual(m.findDuplicateHotkeys({ ...base, take_screenshot: "  " }), null);
});
