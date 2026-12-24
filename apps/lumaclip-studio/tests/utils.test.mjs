// Tests of the helpers in src/utils that only calculate. Run with `npm test`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = {};
for (const part of ["exports", "format", "offline", "recording", "settings"]) {
  Object.assign(m, await loadTs(`src/utils/${part}.ts`));
}
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
const ok = (value, label) => assert.ok(value, label);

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

test("settings that would empty or cut the replay are told from the others", () => {
  const base = {
    buffer: { storage_mode: "disk_circular", replay_duration_secs: 120, ring_dir: null, clips_dir: "D:\\Clips", max_unstarred_storage_gb: 50 },
    video: { resolution: "native", fps: 60, codec: "av110_bit", quality_tier: "balanced", custom_cq: 28, custom_max_bitrate_mbps: 40, capture_cursor: true },
  };
  const waits = (part, change) => m.waitsForNextGame(base, { ...base, [part]: { ...base[part], ...change } });
  eq(m.waitsForNextGame(base, structuredClone(base)), false, "nothing changed");
  eq(waits("buffer", { replay_duration_secs: 300 }), true, "another length");
  eq(waits("video", { fps: 120 }), true, "another picture");
  eq(waits("video", { quality_tier: "custom" }), true);
  eq(waits("video", { custom_max_bitrate_mbps: 90 }), false, "numbers that are not in use");
  eq(waits("buffer", { clips_dir: "E:\\Clips", max_unstarred_storage_gb: 100 }), false, "the clips folder is another matter");
  eq(waits("video", { capture_cursor: false }), false);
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
  same(m.exportPictureSize(1214, 2160, 720, 9 / 16), { width: 720, height: 1280 }, "upright: 720 on the short side");
  same(m.exportPictureSize(608, 1080, 720, 9 / 16), { width: 608, height: 1080 }, "upright and smaller already");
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

test("the frame of a crop lies where the exporter cuts", () => {
  // compute_crop_rect in crates/lumaclip-export/src/lib.rs
  const crop = (aspect, pan_x = 0.5, pan_y = 0.5) => ({ aspect, pan_x, pan_y });
  eq(m.cropBox(3840, 2160, crop("original")), null, "as recorded");
  eq(m.cropBox(3840, 2160, null), null, "no crop");
  eq(m.cropBox(3840, 2160, crop("ratio16x9")), null, "already that shape");
  same(m.cropBox(3840, 2160, crop("ratio9x16")), { x: 1312, y: 0, width: 1214, height: 2160 }, "4K upright, in the middle");
  same(m.cropBox(1920, 1080, crop("ratio1x1", 0)), { x: 0, y: 0, width: 1080, height: 1080 }, "square, at the left");
  same(m.cropBox(1920, 1080, crop("ratio1x1", 7)), { x: 840, y: 0, width: 1080, height: 1080 }, "not outside of the picture");
  const moved = m.cropTo(3840, 2160, crop("ratio9x16"), 2000, 500);
  same(m.cropBox(3840, 2160, moved), { x: 2000, y: 0, width: 1214, height: 2160 }, "moved");
  eq(m.cropTo(3840, 2160, crop("ratio9x16"), -40, 0).pan_x, 0, "moved out at the left");
  eq(m.cropTo(3840, 2160, crop("ratio9x16"), 9999, 0).pan_x, 1, "and at the right");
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

test("clips that cannot be reached are counted, named and reported", () => {
  const clip = (id, over) => ({ id, starred: false, file_size_bytes: 100, ...over });
  const drive = (place) => ({ place, is_drive: true });
  const folder = (place) => ({ place, is_drive: false });
  const clips = [clip("a"), clip("b", { starred: true }), clip("c", { file_size_bytes: 250 }), clip("d")];

  const none = m.summarizeOfflineClips(clips, {});
  same(none, { ids: [], drives: [], folders: [], onDrives: 0, inFolders: 0, unstarredBytes: 0 }, "nothing away");
  // Ids that are not listed are ignored, starred clips are not part of the cap's sum, and
  // a clip named like a property every object has is not mistaken for one that is away.
  const one = m.summarizeOfflineClips([...clips, clip("constructor")], {
    a: drive("F:\\"),
    b: drive("F:\\"),
    c: drive("F:\\"),
    gone: drive("Z:\\"),
  });
  same(
    one,
    { ids: ["a", "b", "c"], drives: ["F:\\"], folders: [], onDrives: 3, inFolders: 0, unstarredBytes: 350 },
    "one drive, named once"
  );
  const two = m.summarizeOfflineClips(clips, { a: drive("F:\\"), d: drive("G:\\") });
  eq(m.describeOfflinePlaces(two.drives), "F:\\ and G:\\", "two places are both named");
  eq(m.describeOfflinePlaces(["a", "b", "c"]), "3 locations", "more are counted");
  eq(m.describeOfflinePlaces([]), "", "none");
  const moved = m.summarizeOfflineClips(clips, { a: folder("C:\\Old"), c: folder("C:\\Old") });
  same(
    moved,
    { ids: ["a", "c"], drives: [], folders: ["C:\\Old"], onDrives: 0, inFolders: 2, unstarredBytes: 350 },
    "a folder that was not found"
  );
  const mixed = m.summarizeOfflineClips(clips, { a: drive("F:\\"), c: folder("C:\\Old") });

  // The notice: a drive that is away is promised to come back, a folder that is gone is not.
  eq(m.offlineNotice(none, null), null, "nothing to say");
  same(
    m.offlineNotice(one, null),
    {
      heading: "F:\\ is not connected",
      body: "3 clips are stored there. They stay in the Library and open again once the drive is back.",
    },
    "a card that was taken out"
  );
  same(
    m.offlineNotice(one, "F:\\"),
    {
      heading: "F:\\ is not connected",
      body: "3 clips are stored there. They stay in the Library and open again once the drive is back. New clips are saved to F:\\ too. Saving a clip will fail until it is reconnected or another clips folder is chosen.",
    },
    "and it is where new clips go"
  );
  same(
    m.offlineNotice(none, "F:\\"),
    {
      heading: "F:\\ is not connected",
      body: "New clips are saved to F:\\. Saving a clip will fail until it is reconnected or another clips folder is chosen.",
    },
    "no clips on it yet"
  );
  same(
    m.offlineNotice(two, null),
    {
      heading: "F:\\ and G:\\ are not connected",
      body: "2 clips are stored on F:\\ and G:\\. They stay in the Library and open again once the drives are back.",
    },
    "two drives"
  );
  // The clips are on one drive and new clips go to another, both away: "there" would
  // read as both, so the drive the clips are on is named.
  same(
    m.offlineNotice(one, "G:\\"),
    {
      heading: "G:\\ and F:\\ are not connected",
      body: "3 clips are stored on F:\\. They stay in the Library and open again once the drive is back. New clips are saved to G:\\. Saving a clip will fail until it is reconnected or another clips folder is chosen.",
    },
    "clips on one drive, new clips to another"
  );
  // Windows does not tell f:\ from F:\: one drive, named once.
  same(
    m.summarizeOfflineClips(clips, { a: drive("F:\\"), d: drive("f:\\") }).drives,
    ["F:\\"],
    "the same drive written two ways"
  );
  same(
    m.offlineNotice(one, "f:\\"),
    {
      heading: "F:\\ is not connected",
      body: "3 clips are stored there. They stay in the Library and open again once the drive is back. New clips are saved to F:\\ too. Saving a clip will fail until it is reconnected or another clips folder is chosen.",
    },
    "the clips drive written in lower case: one drive, one spelling"
  );
  // Two folders: no "that name", and no claim that every clip goes at once.
  eq(
    m.offlineNotice(
      m.summarizeOfflineClips(clips, { a: folder("C:\\Old"), b: folder("D:\\Other") }),
      null
    ).body,
    "2 clips are in 2 folders that were not found: moved, renamed or deleted. If one of those folders appears again without its files, the clips that were in it are dropped from the Library. LumaClip can make a folder itself, for example when it saves a clip or opens the clips folder.",
    "two folders"
  );
  eq(m.unreachablePlaceOf({ a: drive("F:\\") }, "a").place, "F:\\", "a clip that is away");
  eq(m.unreachablePlaceOf({ a: drive("F:\\") }, "b"), null, "a clip that is not");
  eq(m.unreachablePlaceOf({}, "toString"), null, "not a property every object has");
  same(
    m.offlineNotice(moved, null),
    {
      heading: "Folder not found: C:\\Old",
      body: "2 clips were saved there. The folder may have been moved, renamed or deleted: put it back and they open again. If a folder of that name appears again without the files, these clips are dropped from the Library. LumaClip can make one itself, for example when it saves a clip or opens the clips folder.",
    },
    "a folder is not called a drive, and what can go wrong is said"
  );
  same(
    m.offlineNotice(mixed, null),
    {
      heading: "Some clips cannot be reached",
      body: "1 clip is stored on F:\\. It stays in the Library and opens again once the drive is back. 1 clip is in a folder that was not found (C:\\Old): moved, renamed or deleted. If a folder of that name appears again without the files, this clip is dropped from the Library. LumaClip can make one itself, for example when it saves a clip or opens the clips folder.",
    },
    "both at once"
  );

  same(
    m.offlineBadge(drive("F:\\")),
    { label: "Not connected", detail: "The file is on F:\\, which is not connected right now" },
    "card of a clip on a drive that is away"
  );
  same(
    m.offlineBadge(folder("C:\\Old")),
    { label: "Folder not found", detail: "The folder was not found: C:\\Old" },
    "card of a clip whose folder is gone"
  );
  eq(m.removeEntryQuestion(drive("F:\\")), "Remove from Library? The file on F:\\ is not deleted.", "question, drive");
  eq(
    m.removeEntryQuestion(folder("C:\\Old")),
    "Remove from Library? No file is deleted: the folder was not found.",
    "question, folder"
  );

  // A refresh always says something, also when nothing changed.
  eq(m.libraryRefreshMessage(9, 0, none), "Library is up to date: 9 clips.", "nothing changed");
  eq(m.libraryRefreshMessage(1, 0, none), "Library is up to date: 1 clip.", "singular");
  eq(m.libraryRefreshMessage(0, 0, none), "Library is up to date: no clips yet.", "empty");
  eq(m.libraryRefreshMessage(7, 2, none), "Removed 2 clips whose files were deleted.", "deleted files");
  eq(m.libraryRefreshMessage(7, 1, none), "Removed 1 clip whose file was deleted.", "one deleted file");
  eq(
    m.libraryRefreshMessage(9, 0, one),
    "F:\\ is not connected: 3 clips cannot be opened until it is back.",
    "the drive is named"
  );
  eq(
    m.libraryRefreshMessage(9, 1, two),
    "Removed 1 clip whose file was deleted. F:\\ and G:\\ are not connected: 2 clips cannot be opened until they are back.",
    "both parts"
  );
  eq(
    m.libraryRefreshMessage(9, 0, moved),
    "2 clips cannot be opened: the folder C:\\Old was not found.",
    "a folder"
  );
  eq(
    m.libraryRefreshMessage(9, 0, mixed),
    "2 clips cannot be opened: their drive is not connected or their folder was not found.",
    "a drive and a folder"
  );
  eq(
    m.libraryRefreshPendingMessage(9, 0),
    "The Library was read again (9 clips). LumaClip is still checking which drives are connected.",
    "the drives have not answered yet"
  );
  eq(
    m.libraryRefreshPendingMessage(8, 1),
    "Removed 1 clip whose file was deleted. The Library was read again (8 clips). LumaClip is still checking which drives are connected.",
    "and a deleted file was dropped meanwhile"
  );
  eq(
    m.libraryRefreshMessage(9, 0, null),
    "The Library was read again (9 clips), but LumaClip could not check which drives are connected.",
    "the drives could not be asked about"
  );

  // A delete says what was done, and says so when nothing was.
  eq(m.deleteClipMessage("Boss fight", { result: "deleted" }), 'Deleted "Boss fight".', "file deleted");
  eq(
    m.deleteClipMessage("Boss fight", { result: "entry_removed", place: drive("F:\\") }),
    'Removed "Boss fight" from the Library. Its file was not deleted: F:\\ is not connected.',
    "file left on the drive that is away"
  );
  eq(
    m.deleteClipMessage("Boss fight", { result: "entry_removed", place: folder("C:\\Old") }),
    'Removed "Boss fight" from the Library. No file was deleted: its folder was not found.',
    "folder gone"
  );
  eq(
    m.deleteClipMessage("Boss fight", { result: "place_is_back" }),
    'Nothing was removed: the place "Boss fight" was saved in can be reached again. Use the trash button once more if you want the clip deleted.',
    "the card was put back before the answer"
  );
  eq(
    m.deleteClipMessage("Boss fight", { result: "place_is_away", place: drive("F:\\") }),
    'Nothing was deleted: "Boss fight" is on F:\\, which is not connected. Use the trash button once more to take it out of the Library only.',
    "the card was taken out before the answer"
  );
  eq(
    m.deleteClipMessage("Boss fight", { result: "place_is_away", place: folder("C:\\Old") }),
    'Nothing was deleted: the folder of "Boss fight" was not found. Use the trash button once more to take it out of the Library only.',
    "the folder went before the answer"
  );
  eq(m.deleteClipMessage("Boss fight", { result: "not_found" }), '"Boss fight" was already gone from the Library.', "gone already");

  eq(m.removeOfflineMessage(3, 3), "Removed 3 clips from the Library. No file was deleted.", "all of them");
  eq(m.removeOfflineMessage(1, 1), "Removed 1 clip from the Library. No file was deleted.", "one");
  eq(
    m.removeOfflineMessage(3, 2),
    "Removed 2 of 3 clips from the Library; the other can be reached again or was already gone. No file was deleted.",
    "one came back"
  );
  eq(
    m.removeOfflineMessage(5, 2),
    "Removed 2 of 5 clips from the Library; the rest can be reached again or were already gone. No file was deleted.",
    "several came back"
  );
  eq(
    m.removeOfflineMessage(3, 0),
    "Nothing was removed: those clips can be reached again or were already gone from the Library.",
    "all came back"
  );
  eq(
    m.removeOfflineMessage(1, 0),
    "Nothing was removed: that clip can be reached again or was already gone from the Library.",
    "the one came back"
  );
});

test("the bitrate limit of every quality step matches the recorder's table", () => {
  // The file the recorder's own test checks its table against
  // (crates/lumaclip-core/src/config.rs): a number changed on one side only fails here or there.
  const rows = JSON.parse(
    readFileSync(new URL("../../../crates/lumaclip-core/tests/data/recording-bitrates.json", import.meta.url), "utf8")
  );
  ok(rows.length >= 48, "the table file has every step at every size, frame rate and codec");
  for (const r of rows) {
    const video = {
      fps: r.fps,
      codec: r.codec,
      quality_tier: "balanced",
      custom_cq: r.custom_cq ?? 26,
      custom_max_bitrate_mbps: r.custom_max_bitrate_mbps ?? 32,
    };
    eq(
      m.recordingBitrateLimitMbps(video, r.height, r.tier),
      r.max_mbps,
      `${r.tier} ${r.codec} ${r.height}p${r.fps}${r.tier === "custom" ? ` typed ${r.custom_max_bitrate_mbps}` : ""}`
    );
  }
  // Every step Settings offers is in the file, and nothing else is but Custom.
  same(
    [...new Set(rows.map((r) => r.tier))].sort(),
    [...m.QUALITY_STEPS.map((s) => s.tier), "custom"].sort(),
    "the same steps on both sides"
  );

  const video = (over) => ({ fps: 60, codec: "av110_bit", quality_tier: "balanced", custom_cq: 26, custom_max_bitrate_mbps: 32, ...over });
  // Without a tier it is the chosen one.
  eq(m.recordingBitrateLimitMbps(video({ quality_tier: "maximum" }), 1440), 70, "chosen tier");
  eq(m.recordingBitrateLimitMbps(video({ fps: 120, codec: "hevc10_bit" }), 2160, "maximum"), 182, "the largest limit of all");
  // A name from another version is worked out like Custom instead of failing the screen.
  eq(m.recordingBitrateLimitMbps(video({ custom_max_bitrate_mbps: 40 }), 1440, "ultra"), 40, "unknown step name");

  same(m.QUALITY_STEPS.map((s) => s.tier), ["compact", "balanced", "archival", "maximum"], "steps, lowest first");
  eq(m.qualityStepLabel(m.QUALITY_STEPS[1], 20), "Balanced · 20 Mbps (Recommended)", "label with note");
  eq(m.qualityStepLabel(m.QUALITY_STEPS[2], 35), "High · 35 Mbps", "archival is shown as High");
  eq(m.bytesPerMinuteAtMbps(70), 525_000_000, "70 Mbps is 525 MB a minute");
});

test("the recording priority is named, defaulted and described apart from the bitrate", () => {
  // The names the recorder reads (crates/lumaclip-core/src/config.rs, EncoderMode).
  same(m.ENCODER_MODES.map((c) => c.mode), ["performance", "quality"], "the default first");
  eq(m.encoderModeLabel(m.ENCODER_MODES[0]), "Game Performance (Recommended)", "label with note");
  eq(m.encoderModeLabel(m.ENCODER_MODES[1]), "Sharper Recording", "label without note");
  // "Quality" is the name of the bitrate setting above it: no choice here uses the word.
  ok(m.ENCODER_MODES.every((c) => !/quality/i.test(c.name)), "no choice is named after the Quality setting");

  // Settings from before the setting existed, or naming a mode of a later version, are
  // Game Performance, like the recorder takes them.
  eq(m.encoderModeOf({}), "performance", "no setting");
  eq(m.encoderModeOf({ encoder_mode: null }), "performance", "null");
  eq(m.encoderModeOf({ encoder_mode: "ultra" }), "performance", "a name this version does not know");
  eq(m.encoderModeOf({ encoder_mode: "performance" }), "performance", "performance");
  eq(m.encoderModeOf({ encoder_mode: "quality" }), "quality", "quality");

  // Each description starts with the name in the list and says the bitrate limit stays
  // (the limit, not the size: below the limit the two do not spend the same bits).
  for (const choice of m.ENCODER_MODES) {
    const text = m.describeEncoderMode({ encoder_mode: choice.mode });
    ok(text.startsWith(`${choice.name}: `), `${choice.mode} is described under its own name`);
    ok(/same bitrate limit/i.test(text), `${choice.mode} says the bitrate limit does not change`);
    ok(!/file size/i.test(text), `${choice.mode} promises no file size`);
  }
  eq(m.describeEncoderMode({}), m.describeEncoderMode({ encoder_mode: "performance" }), "no setting reads as the default");
});

test("the expected recording size and what the quality costs are worked out from the settings", () => {
  const config = (video, buffer) => ({
    video: { monitor_index: 0, resolution: "native", fps: 60, codec: "av110_bit", quality_tier: "balanced", custom_cq: 26, custom_max_bitrate_mbps: 32, ...video },
    buffer: { replay_duration_secs: 120, ...buffer },
  });
  const qhd = { monitors: [{ monitor_index: 0, height: 1440 }] };
  eq(m.expectedRecordingHeight(config(), qhd), 1440, "native is the monitor");
  eq(m.expectedRecordingHeight(config(), null), 2160, "unknown monitor counts as 4K");
  eq(m.expectedRecordingHeight(config({ resolution: "p2160" }), qhd), 1440, "never above the monitor");
  eq(m.expectedRecordingHeight(config({ resolution: "p1080" }), qhd), 1080, "the chosen size");
  eq(m.recordingSizeLabel(1440), "1440p", "size label");
  eq(m.recordingSizeLabel(2160), "4K", "size label 4K");
  eq(m.recordingSizeLabel(1600), "1600p", "the height as it is, not a class of heights");

  eq(
    m.describeRecordingBitrate(config({ quality_tier: "maximum" }), qhd),
    "Up to 70 Mbps (1440p 60 FPS AV1): at most about 500.7 MB per minute. Busy scenes use the whole limit, calm ones less.",
    "a step says what it was worked out for"
  );
  eq(
    m.describeRecordingBitrate(config({ quality_tier: "custom", custom_max_bitrate_mbps: 70, codec: "hevc10_bit" }), qhd),
    "Up to 91 Mbps (HEVC): at most about 650.9 MB per minute. Busy scenes use the whole limit, calm ones less.",
    "custom says the limit really used"
  );

  // The replay buffer estimate keeps the numbers it had before the table became data:
  // 120 s at (20000 + 1024) kbps, times 1.35.
  eq(m.estimateRingFootprintBytes(config(), qhd), 425_736_000, "balanced 1440p60, 2 minutes");
  eq(m.estimateRingFootprintBytes(config({ quality_tier: "maximum" }), qhd), 1_438_236_000, "maximum 1440p60, 2 minutes");
  eq(m.estimateRingFootprintBytes(config({ quality_tier: "compact", resolution: "p1080" }, { replay_duration_secs: 15 }), qhd), 64 * 1024 * 1024, "never under 64 MB");
});
