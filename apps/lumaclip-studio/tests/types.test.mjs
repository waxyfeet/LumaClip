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
  // A cropped picture is scaled to the crop's own shape, whichever way the box is off it.
  same(m.exportPictureSize(1214, 2160, 1920, 9 / 16), { width: 1080, height: 1920 }, "upright crop");
  same(m.exportPictureSize(1680, 944, 720, 16 / 9), { width: 1280, height: 720 }, "wide crop");
  same(m.exportPictureSize(1440, 1440, 1080, 1), { width: 1080, height: 1080 }, "square crop");
  same(m.exportPictureSize(4096, 2160, 720), { width: 1364, height: 720 }, "no crop: even below");
  eq(m.cropApplies(3840, 2160, 9 / 16), true, "a crop that changes the picture");
  eq(m.cropApplies(3840, 2160, 16 / 9), false, "already that shape");
  eq(m.cropApplies(3840, 2160, null), false, "no crop");
  eq(m.H264_MAX_DIMENSION, 4096, "H.264 limit");
});

test("a crop is sized as the exporter cuts it", () => {
  same(m.exportCropSize(3840, 2160, null), { width: 3840, height: 2160 }, "no crop");
  same(m.exportCropSize(3840, 2160, 16 / 9), { width: 3840, height: 2160 }, "already that shape");
  same(m.exportCropSize(3840, 2160, 9 / 16), { width: 1214, height: 2160 }, "4K upright");
  same(m.exportCropSize(2560, 1440, 9 / 16), { width: 810, height: 1440 }, "1440p upright");
  same(m.exportCropSize(1920, 1080, 9 / 16), { width: 608, height: 1080 }, "1080p upright");
  same(m.exportCropSize(2560, 1440, 1), { width: 1440, height: 1440 }, "square");
  same(m.exportCropSize(1080, 1920, 16 / 9), { width: 1080, height: 608 }, "wide from upright");
  same(m.exportCropSize(3441, 1441, 16 / 9), { width: 2560, height: 1440 }, "odd source");
});

test("resolutions are offered below the picture's own, and named so they cannot be misread", () => {
  same(
    m.resolutionChoices(3840, 2160),
    [
      { maxHeight: 1440, label: "1440p" },
      { maxHeight: 1080, label: "1080p" },
      { maxHeight: 720, label: "720p" },
    ],
    "4K"
  );
  same(m.resolutionChoices(1280, 720), [], "720p has nothing below it");
  same(
    m.resolutionChoices(1214, 2160, 9 / 16),
    [
      { maxHeight: 1920, label: "1080 x 1920" },
      { maxHeight: 1280, label: "720 x 1280" },
    ],
    "upright 4K crop"
  );
  same(m.resolutionChoices(810, 1440, 9 / 16), [{ maxHeight: 1280, label: "720 x 1280" }], "upright 1440p crop");
  same(m.resolutionChoices(608, 1080), [], "upright 1080p crop");
  eq(m.limitAmong(1080, [1440, 1080, 720]), 1080, "a limit that is offered");
  eq(m.limitAmong(1920, [1440, 1080, 720]), null, "a limit that is not");
  eq(m.limitAmong(null, [60, 30]), null, "no limit");
  eq(m.limitAmong(undefined, [60, 30]), null, "nothing remembered");
});

test("presets set the choices and are recognised while those are in effect", () => {
  const byId = (id) => m.EXPORT_PRESETS.find((p) => p.id === id);
  same(
    m.presetChoices(byId("vertical"), true),
    { quality: "best", codec: "auto", max_height: 1920, max_fps: 60 },
    "vertical"
  );
  same(
    m.presetChoices(byId("x"), false),
    { quality: "best", codec: "auto", max_height: 1080, max_fps: 60 },
    "X, landscape"
  );
  eq(m.presetChoices(byId("x"), true).max_height, 1920, "X, upright");
  same(
    m.presetChoices(byId("youtube_sdr"), false),
    { quality: "best", codec: "auto", max_height: null, max_fps: null },
    "YouTube"
  );

  const holds = (id, choices, crop, upright, sdr = true) =>
    m.presetInEffect(byId(id), choices, crop, upright, sdr);
  const vertical = m.presetChoices(byId("vertical"), true);
  eq(holds("vertical", vertical, "ratio9x16", true), true, "vertical in effect");
  eq(holds("vertical", vertical, "original", true), false, "vertical needs its crop");
  eq(holds("vertical", { ...vertical, quality: "balanced" }, "ratio9x16", true), false, "changed by hand");
  eq(holds("vertical", vertical, "ratio9x16", true, false), false, "HDR export");
  // X clicked while the 9:16 crop is set gives the same choices as the upright preset: both
  // hold, which is why the editor remembers which one was clicked.
  const xUpright = m.presetChoices(byId("x"), true);
  same(xUpright, vertical, "same choices");
  eq(holds("x", xUpright, "ratio9x16", true), true, "X with the upright crop");
  eq(holds("x", m.presetChoices(byId("x"), false), "ratio1x1", false), true, "X keeps any crop");
  eq(holds("x", m.presetChoices(byId("x"), false), "original", true), false, "X after the shape changed");
  eq(holds("youtube_sdr", m.presetChoices(byId("youtube_sdr"), false), "original", false), true, "YouTube");
  eq(
    holds("x", { quality: "balanced", codec: "auto", max_height: null, max_fps: null }, "original", false),
    false,
    "defaults"
  );

  eq(m.presetLimitExceeded(byId("x"), 140, null), null, "exactly the limit");
  eq(m.presetLimitExceeded(byId("x"), 141, null), "length", "too long");
  eq(m.presetLimitExceeded(byId("x"), 140.4, null), null, "shown as the limit itself");
  eq(m.presetLimitExceeded(byId("x"), 140.5, null), "length", "shown as a second over");
  eq(m.presetLimitExceeded(byId("x"), 100, 512 * 1024 * 1024 + 1), "size", "too large");
  eq(m.presetLimitExceeded(byId("x"), 100, 512 * 1024 * 1024), null, "just fits");
  // 520 000 000 bytes is shown as 495.9 MB: not over 512 MB.
  eq(m.presetLimitExceeded(byId("x"), 100, 520_000_000), null, "counted as it is shown");
  eq(m.formatFitDuration(179.6), "3 min 0 s", "never 2 min 60 s");
  eq(m.formatFitDuration(140.4), "2 min 20 s", "whole seconds");
  eq(m.formatFitDuration(89.4), "89 s", "under a minute and a half");
  eq(m.formatFitDuration(89.6), "1 min 30 s", "rounds before choosing the form");
  eq(m.formatFitDuration(0.2), "1 s", "at least a second");
  eq(m.presetLimitExceeded(byId("vertical"), 181, 9e9), "length", "Shorts length");
  eq(m.presetLimitExceeded(byId("vertical"), 60, 9e9), null, "no size limit known");
  eq(m.presetLimitExceeded(byId("youtube_sdr"), 9999, 9e12), null, "no limits");
});

test("a shrink reports its saving in the units the Library shows", () => {
  eq(m.shrinkSaving(122_039_396, 85_897_868), "116.4 MB to 81.9 MB, 30% smaller", "megabytes");
  eq(m.shrinkSaving(3 * 1024 ** 3, 1.5 * 1024 ** 3), "3.00 GB to 1.50 GB, 50% smaller", "gigabytes");
  eq(m.shrinkSaving(0, 0), "0 B to 0 B, 0% smaller", "nothing to divide by");
});
