// Tests of the pure helpers in src/types.ts. Run with `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/types.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

test("program entries typed into the game lists are cleaned and compared", () => {
  eq(m.parseExeEntry('  "D:/Games/Foo/Launcher.exe" '), "D:\\Games\\Foo\\Launcher.exe", "abs path kept");
  eq(m.parseExeEntry("\\\\nas\\games\\foo"), "\\\\nas\\games\\foo.exe", "unc path");
  eq(m.parseExeEntry("MyGame"), "MyGame.exe", "bare name gets .exe");
  eq(m.parseExeEntry("bin/MyGame.exe"), "MyGame.exe", "relative fragment -> name");
  eq(m.parseExeEntry('  ""  '), "", "empty");
  eq(m.exeEntryFileName("D:\\Games\\Foo\\Launcher.exe"), "Launcher.exe", "file name");
  eq(m.isExePathEntry("launcher.exe"), false, "bare is not path");
  eq(m.exeEntriesOverlap("D:\\a\\launcher.exe", "d:/A/Launcher.EXE"), true, "same path");
  eq(m.exeEntriesOverlap("D:\\a\\launcher.exe", "E:\\b\\launcher.exe"), false, "different paths");
  eq(m.exeEntriesOverlap("launcher.exe", "E:\\b\\Launcher.exe"), true, "bare name overlaps path");
  eq(m.exeEntriesOverlap("other.exe", "E:\\b\\Launcher.exe"), false, "different names");
  eq(m.parseExeEntry("\\\\?\\C:\\Games\\\\Foo\\foo.exe"), "C:\\Games\\Foo\\foo.exe", "verbatim prefix and doubled separators");
  eq(m.parseExeEntry("\\\\?\\UNC\\nas\\games\\foo.exe"), "\\\\nas\\games\\foo.exe", "verbatim UNC");
  eq(m.parseExeEntry("unknown.exe"), "", "unknown.exe refused");
  eq(m.parseExeEntry("C:\\x\\Unknown"), "C:\\x\\Unknown.exe", "a real file called unknown.exe is allowed by path");
  eq(m.normalizeExeEntry('"C:/Games//Foo/FOO.exe"'), "c:\\games\\foo\\foo.exe", "normalize");
  eq(m.exeEntriesOverlap("\\\\?\\D:\\a\\launcher.exe", "d:/a/launcher.exe"), true, "verbatim equals plain");
});

test("list edits made in Settings are merged with changes made meanwhile", () => {
  // Settings opened with [a, b]; the user removed b and added c; meanwhile the recorder added d.
  same(m.mergeListEdits(["a.exe", "b.exe"], ["a.exe", "c.exe"], ["a.exe", "b.exe", "D:\\x\\d.exe"]), ["a.exe", "D:\\x\\d.exe", "c.exe"], "merge keeps live additions");
  // Nothing edited: the live list is written back untouched (this was the bug).
  same(m.mergeListEdits(["a.exe"], ["a.exe"], ["a.exe", "new.exe"]), ["a.exe", "new.exe"], "no edits keeps live");
  // Removed here and already gone live; added here and also added live (other spelling).
  same(m.mergeListEdits(["a.exe"], [], []), [], "removed both sides");
  same(m.mergeListEdits([], ["D:/g/G.exe"], ["d:\\g\\g.exe"]), ["d:\\g\\g.exe"], "no duplicate under another spelling");
  // The recorder removed an entry the user did not touch: it stays removed.
  same(m.mergeListEdits(["a.exe", "b.exe"], ["a.exe", "b.exe"], ["a.exe"]), ["a.exe"], "live removal respected");
  eq(m.isUnidentifiedExeEntry(" Unknown.EXE "), true, "unknown flagged");
  eq(m.isUnidentifiedExeEntry("C:\\x\\unknown.exe"), false, "a path entry is one real file, not flagged");
  eq(m.isUnidentifiedExeEntry("unknown2.exe"), false, "others not flagged");
  // Both lists together: an ignore entry that only exists live must not defeat a force added here.
  same(m.mergeAppLists({ignored: [], forced: []}, {ignored: [], forced: ["foo.exe"]}, {ignored: ["D:\\Games\\Foo\\foo.exe", "other.exe"], forced: []}), {ignored: ["other.exe"], forced: ["foo.exe"]}, "new force clears a live-only ignore");
  // A force that was already there does not remove a later ignore (the user ignored it since).
  same(m.mergeAppLists({ignored: [], forced: ["foo.exe"]}, {ignored: [], forced: ["foo.exe"]}, {ignored: ["D:\\g\\foo.exe"], forced: ["foo.exe"]}), {ignored: ["D:\\g\\foo.exe"], forced: ["foo.exe"]}, "old force keeps live ignore");
  // Different programs by path do not touch each other.
  same(m.mergeAppLists({ignored: [], forced: []}, {ignored: [], forced: ["D:\\a\\x.exe"]}, {ignored: ["E:\\b\\x.exe"], forced: []}), {ignored: ["E:\\b\\x.exe"], forced: ["D:\\a\\x.exe"]}, "other path untouched");
});

test("only the settings edited in the dialog are applied on top of the live settings", () => {
  // mergeConfigEdits: only what was edited is applied on top of the live settings.
  {
    const base = { a: 1, hotkeys: { save: "F9", mark: "F8" }, video: { fps: 60, ignored: ["x.exe"], mode: "wgc" }, onboarding_completed: false };
    const edited = { a: 1, hotkeys: { save: "F10", mark: "F8" }, video: { fps: 60, ignored: ["x.exe"], mode: "dxgi" }, onboarding_completed: false };
    const live = { a: 2, hotkeys: { save: "F9", mark: "F7" }, video: { fps: 120, ignored: ["x.exe", "D:\\g\\y.exe"], mode: "wgc" }, onboarding_completed: true, extra: "kept" };
    same(m.mergeConfigEdits(base, edited, live), { a: 2, hotkeys: { save: "F10", mark: "F7" }, video: { fps: 120, ignored: ["x.exe", "D:\\g\\y.exe"], mode: "dxgi" }, onboarding_completed: true, extra: "kept" }, "config three-way merge");
    same(m.mergeConfigEdits(base, base, live), live, "nothing edited: live as it is");
    same(m.mergeConfigEdits(base, edited, base), edited, "nothing changed elsewhere: the edit as it is");
    same(m.mergeConfigEdits({ l: ["a"] }, { l: ["a", "b"] }, { l: ["c"] }), { l: ["a", "b"] }, "an edited list is taken whole");
    same(m.mergeConfigEdits({ o: null }, { o: "mic" }, { o: null }), { o: "mic" }, "null to value");
    same(m.mergeConfigEdits({ o: "mic" }, { o: null }, { o: "mic" }), { o: null }, "value to null");
  }
});

test("times and sizes are formatted for display", () => {
  eq(m.formatTimecode(0), "00:00.00", "zero");
  eq(m.formatTimecode(61_500), "01:01.50", "minutes, seconds, hundredths");
  eq(m.formatTimecode(-5), "00:00.00", "never negative");
  eq(m.formatBytes(0), "0 B", "zero bytes");
  eq(m.formatBytes(1024 * 1024), "1.0 MB", "one megabyte");
  eq(m.formatBytes(3 * 1024 ** 3), "3.00 GB", "gigabytes");
});

test("a typed size is a whole number of MB in range, and the buttons stop at 100", () => {
  same(m.SIZE_CHOICES_MB, [10, 20, 25, 50, 100], "sizes offered as buttons");
  eq(m.parseCustomSizeMb("35"), 35, "plain number");
  eq(m.parseCustomSizeMb(" 500 "), 500, "upper end, spaces");
  eq(m.parseCustomSizeMb("5"), 5, "lower end");
  eq(m.parseCustomSizeMb("4"), null, "too small");
  eq(m.parseCustomSizeMb("501"), null, "too large");
  eq(m.parseCustomSizeMb(""), null, "empty");
  eq(m.parseCustomSizeMb("12.5"), null, "not whole");
  eq(m.parseCustomSizeMb("1e2"), null, "not digits");
  eq(m.parseCustomSizeMb("-20"), null, "negative");
});

test("an export is only offered sizes and frame rates below the clip's own", () => {
  same(m.smallerChoices([1440, 1080, 720], 2160), [1440, 1080, 720], "4K clip");
  same(m.smallerChoices([1440, 1080, 720], 1440), [1080, 720], "1440p clip");
  same(m.smallerChoices([1440, 1080, 720], 720), [], "720p clip: nothing to reduce to");
  same(m.smallerChoices([60, 30], 144), [60, 30], "144 fps clip");
  same(m.smallerChoices([60, 30], 60), [30], "60 fps clip");
  same(m.smallerChoices([60, 30], 30), [], "30 fps clip");
});

test("the export size shown is the one the exporter will produce", () => {
  same(m.exportPictureSize(3840, 2160, null), { width: 3840, height: 2160 }, "no limit");
  same(m.exportPictureSize(3840, 2160, 1080), { width: 1920, height: 1080 }, "4K to 1080p");
  same(m.exportPictureSize(5120, 1440, 1080), { width: 3840, height: 1080 }, "ultrawide to 1080p");
  same(m.exportPictureSize(1920, 1080, 1440), { width: 1920, height: 1080 }, "never enlarged");
  same(m.exportPictureSize(3840, 2160, 360), { width: 1280, height: 720 }, "never below 720p");
  same(m.exportPictureSize(3440, 1440, 1080), { width: 2580, height: 1080 }, "even width");
  eq(m.H264_MAX_DIMENSION, 4096, "H.264 limit");
});
