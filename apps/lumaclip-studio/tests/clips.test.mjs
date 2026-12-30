// Tests of what the window says and draws about a clip, a job and the recorder.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = {};
for (const part of ["clips", "light", "lamp", "jobs", "lengths", "format", "evenings", "sound", "piles"]) {
  Object.assign(m, await loadTs(`src/utils/${part}.ts`));
}
const stitch = await loadTs("src/library/stitch.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
const near = (actual, expected, label) => assert.ok(Math.abs(actual - expected) < 0.01, `${label}: ${actual}`);

const pin = (timestamp_ms, kind = "manual_pin") => ({ id: "m", timestamp_ms, kind });

// The same cases as `the_moment_...` in crates/lumaclip-core/src/db.rs.
test("the moment a clip is about", () => {
  const clip = { duration_ms: 120_000, moment_ms: null, markers: [], origin: "replay" };
  eq(m.momentOf(clip), 116_000, "a replay: a little before its end");
  eq(m.momentOf({ ...clip, duration_ms: 8_000 }), 4_000, "a short one: the middle");
  eq(m.momentOf({ ...clip, origin: "recording" }), 60_000, "a recording: the middle");
  eq(m.momentOf({ ...clip, markers: [pin(9_000), pin(70_000), pin(30_000)] }), 70_000, "the last mark");
  eq(m.momentOf({ ...clip, markers: [pin(9_000), pin(70_000, "auto_audio_spike")] }), 9_000, "a loud sound is no mark");
  eq(m.momentOf({ ...clip, markers: [pin(9_000), pin(70_000, "stitch_join")] }), 9_000, "a clip join is no mark");
  eq(m.momentOf({ ...clip, markers: [pin(130_000)] }), 116_000, "a mark behind the end does not count");
  eq(m.momentOf({ ...clip, markers: [pin(9_000)], moment_ms: 5 }), 5, "the one set by hand comes first");
  eq(m.momentOf({ ...clip, moment_ms: 500_000 }), 119_999, "never behind the end");
});

test("names the user gave, and the ones LumaClip makes up", () => {
  const game_name = "Hades II";
  const own = (title) => m.ownName({ title, game_name });
  eq(own("Hades II — Dec 25 21:04"), null, "made by the recorder");
  eq(own("Hades II — Dec 25 21:04 (Trim)"), null, "made by a trim of the old version");
  eq(own("Hades II — Dec 25 21:04 (Trim) (Trim)"), null, "a trim of a trim");
  eq(own("Hades II (Trim)"), null);
  eq(own("Triple kill (Trim)"), "Triple kill (Trim)", "a trim of a clip with a name");
  eq(own("Hades II"), null, "only the game");
  eq(own("  "), null, "nothing");
  eq(own("Phase two, no hits"), "Phase two, no hits", "a name");
  eq(own("Hades II — the last boss"), "Hades II — the last boss", "a name that starts with the game");
  eq(own("Hades II — Dec 25 21:04:33"), null, "a screenshot has the seconds in it");
  // Local time, as the recorder writes it.
  const at = new Date(2026, 0, 5, 9, 7).toISOString();
  eq(m.automaticName({ game_name, recorded_at: at, created_at: "" }), "Hades II — Jan 05 09:07", "automatic");
  eq(own(m.automaticName({ game_name, recorded_at: null, created_at: at })), null, "and known as such");
});

test("lengths and places in a clip", () => {
  eq(m.clock(0), "0:00");
  eq(m.clock(59_999), "0:59", "never rounded up");
  eq(m.clock(125_000), "2:05");
  eq(m.clock(3_725_000), "1:02:05");
  eq(m.clock(-5), "0:00");
  eq(m.fineClock(14_260), "0:14.2");
  eq(m.count(1, "clip"), "1 clip");
  eq(m.count(1200, "copy", "copies"), "1,200 copies");
});

test("the lengths to send, and what comes out", () => {
  const labels = (ms, steps = [15, 30, 60]) => m.lengthChoices(ms, steps).map((c) => c.label);
  same(labels(120_000), ["Last 15 s", "Last 30 s", "Last 1 min", "All 2:00"]);
  same(labels(30_000), ["Last 15 s", "All 0:30"], "all of it is offered once");
  same(labels(31_000, [15, 30]), ["Last 15 s", "All 0:31"], "one second less is no choice");
  same(labels(9_400), ["All 0:09"]);
  eq(m.lengthChoices(9_400, [15])[0].secs, 9.4, "all of it, to the tenth");
  const plan = { width: 1920, height: 1080, fps: 60, fits: true, soft: false };
  eq(m.planResult(plan), "1080p, 60 fps, sharp");
  eq(m.planResult({ ...plan, fits: false }), "too long");
});

test("the light strip: grey up to white, amber above it", () => {
  near(m.lightHeight(0), 0.05, "darkness still shows a bar");
  near(m.lightHeight(4000), 1, "the brightest there is");
  near(m.lightHeight(10_000), 1, "and nothing above it");
  assert.ok(m.lightHeight(203) < m.lightHeight(400) && m.lightHeight(400) < m.lightHeight(1000));

  const sample = (sec_offset, peak_nits) => ({ sec_offset, peak_nits, avg_nits: 0 });
  const clip = {
    is_hdr: true,
    duration_ms: 12_000,
    sdr_white_nits: null,
    nit_timeline: [sample(0, 100), sample(3, 203), sample(6, 1000), sample(9, 60)],
  };
  const bars = m.lightBars(clip, 4);
  same(bars.map((b) => b.amber > 0), [false, false, true, false], "only light above white is amber");
  near(bars[2].grey, m.lightHeight(203), "amber starts at white");
  near(bars[2].grey + bars[2].amber, m.lightHeight(1000), "and ends at the brightness");
  // Windows showed white at 480 nits: a window that bright is not HDR light.
  const brighter = m.lightBars({ ...clip, sdr_white_nits: 480, nit_timeline: [sample(0, 480), sample(6, 1000)] }, 2);
  same(brighter.map((b) => b.amber > 0), [false, true]);
  eq(m.lightBars({ ...clip, is_hdr: false }, 4), null, "no strip without HDR");
  eq(m.lightBars({ ...clip, nit_timeline: [] }, 4), null, "nor without figures");
  // Samples are one per 3 seconds: a time between two belongs to the one before it.
  eq(m.nitsAt(clip, 5_900), 203);
  eq(m.nitsAt(clip, 6_000), 1000);
  eq(m.nitsAt(clip, 99_000), 60);
  // A part of the clip.
  same(m.lightBars(clip, 2, 6_000, 12_000).map((b) => b.amber > 0), [true, false]);
});

test("the status light has six pictures", () => {
  const picture = (lamp, ready_secs = 60) => m.lampPicture({ lamp, ready_secs, target_secs: 120 });
  same(picture("filling"), { shape: "on", fill: 0.5 });
  same(picture("recording", 124), { shape: "on", fill: 1 });
  same(picture("closed"), { shape: "closed", fill: 0.5 });
  eq(picture("missing").shape, "part");
  eq(picture("stopped").shape, "stop");
  for (const lamp of ["off", "waiting", "hidden"]) same(picture(lamp), { shape: "wait", fill: 0 }, lamp);
  eq(m.lampPicture({ lamp: "filling", ready_secs: 3, target_secs: 0 }).fill, 0, "no length known");
});

test("the list of jobs keeps the newest state of each", () => {
  const job = (id, state, created_ms = 1) => ({ id, state, created_ms });
  const list = m.withJob(m.withJob([], job("a", "running", 5)), job("b", "waiting", 3));
  same(list.map((j) => j.id), ["b", "a"], "in the order they were started");
  same(m.withJob(list, job("a", "done", 5)).map((j) => j.state), ["waiting", "done"]);
  // The answer to "start" can come after the first events about it.
  same(m.withUnknownJob(m.withJob([], job("a", "done")), job("a", "waiting")).map((j) => j.state), ["done"]);
});

test("what a finished or failed job says", () => {
  const plan = { width: 1920, height: 1080, fps: 60, fits: true, soft: false };
  eq(m.qualityWord(plan), "sharp");
  eq(m.qualityWord({ ...plan, width: 1280, height: 720 }), "good");
  eq(m.qualityWord({ ...plan, width: 1080, height: 1920 }), "sharp", "upright");
  eq(m.qualityWord({ ...plan, fps: 30 }), "less smooth");
  eq(m.qualityWord({ ...plan, fps: 30, soft: true }), "soft in motion");
  eq(m.qualityWord({ ...plan, fits: false }), "too long");
  eq(m.pictureSize(1920, 1080), "1080p");
  eq(m.pictureSize(1080, 1920), "1080 x 1920");

  const result = { paths: ["a"], file_size_bytes: 18_200_000, width: 1920, height: 1080, fps: 60, copied: true, link: null, clip: null, notes: [] };
  const job = { kind: "copy_for_discord", result, error: null };
  assert.match(m.doneMessage(job), /^Copied: 1080p, 60 fps, .+\. Press Ctrl\+V in Discord\.$/);
  const notThere = { ...result, copied: false, notes: ["You copied something else meanwhile."] };
  eq(m.doneMessage({ ...job, result: notThere }), "The copy is ready. You copied something else meanwhile.");
  eq(m.doneMessage({ ...job, result: { ...notThere, paths: ["a", "b"] } }), "The copies are ready. You copied something else meanwhile.");
  assert.match(m.doneMessage({ ...job, result: { ...result, paths: ["a", "b", "c"] } }), /^3 clips copied\. One Ctrl\+V/);
  assert.match(m.doneMessage({ ...job, result: { ...result, notes: ["Without sound."] } }), / Without sound\.$/);
  eq(m.failedMessage({ ...job, error: "the disk is full" }), "No copy was made: the disk is full");
  const post = { kind: "post_to_channel", result: null, error: "Look in #clips." };
  eq(m.failedMessage(post), "It was not posted: Look in #clips.");
  eq(m.failedMessage({ ...post, unsure: true }), "Not sure that it arrived: Look in #clips.");

  const stitched = {
    kind: "stitch_clips",
    result: { ...result, clip: { title: "vodka (3 clips)" }, notes: ["3 originals moved to Recycle Bin."] },
    error: null,
  };
  eq(m.doneMessage(stitched), "Stitched clip saved: vodka (3 clips). 3 originals moved to Recycle Bin.");
  eq(m.doneMessage({ ...stitched, result: { ...result, clip: null, notes: [] } }), "Stitched clip saved.");
  eq(m.failedMessage({ kind: "stitch_clips", result: null, error: "Different video formats." }), "The clips were not stitched: Different video formats.");
});

test("stitch helpers order oldest first, exclude screenshots, detect tiers and overlaps, and default opt-ins off", () => {
  const track = (index, name) => ({ index, name, sample_rate: 48_000, channels: 2 });
  const makeClip = (id, minute, durationMs = 120_000, more = {}) => {
    const when = new Date(2026, 11, 29, 19, minute, 0).toISOString();
    return {
      id,
      title: "vodka",
      game_name: "vodka",
      game_exe: "vodka.exe",
      file_path: `D:\\Clips\\${id}.mp4`,
      created_at: when,
      recorded_at: when,
      duration_ms: durationMs,
      width: 2560,
      height: 1440,
      fps: 60,
      codec: "av110_bit",
      is_hdr: true,
      file_size_bytes: 300_000_000,
      starred: false,
      tracks: [track(0, "Game"), track(1, "Voice"), track(2, "Microphone")],
      markers: [],
      edit: null,
      origin: "replay",
      ...more,
    };
  };
  const shot = {
    id: "shot1",
    title: "vodka",
    game_name: "vodka",
    game_exe: "vodka.exe",
    file_path: "D:\\Clips\\shot1.png",
    created_at: new Date(2026, 11, 29, 19, 8, 0).toISOString(),
    width: 2560,
    height: 1440,
    is_hdr: true,
    starred: false,
    crop: null,
    picture_bytes: 500_000,
    has_original: false,
  };

  const c1 = makeClip("c1", 7);
  const c2 = makeClip("c2", 9, 122_000);
  const c3 = makeClip("c3", 10, 121_000);
  const defaults = stitch.createStitchDefaults([c3, shot, c1, c2]);
  same(defaults.clipIds, ["c1", "c2", "c3"], "ordered oldest first");
  eq(defaults.excludedScreenshots, 1, "screenshot excluded from stitch");
  eq(defaults.allowConvert, false, "convert always defaults false");
  eq(defaults.deleteOriginals, false, "delete originals always defaults false");

  // Tier 1: matching video + audio; overlap between c2 (19:07–19:09) and c3 (19:08–19:10)
  const t1 = stitch.assessStitch([c1, c2, c3]);
  eq(t1.tier, 1);
  eq(t1.canSubmit, true);
  same(t1.outlierIds, []);
  eq(t1.overlaps.length, 1, "adjacent overlap between c2 and c3 detected");
  eq(t1.overlaps[0].fromIndex, 1);
  eq(t1.overlaps[0].toIndex, 2);
  eq(stitch.suggestStitchTitle([c1, c2, c3]), "vodka (3 clips)");

  // Reordering does not miss overlapping clips of the same game; different game skips overlap.
  eq(stitch.detectOverlaps(stitch.reorderItems([c1, c2, c3], 2, 1)).length, 1);
  eq(stitch.detectOverlaps([c2, makeClip("other", 10, 121_000, { game_exe: "other.exe", game_name: "Other" })]).length, 0);

  // Tier 2: same video, fewer audio lanes or differing lane names
  const c3TwoTracks = makeClip("c3", 10, 121_000, { tracks: [track(0, "Game"), track(1, "Microphone")] });
  const t2 = stitch.assessStitch([c1, c2, c3TwoTracks]);
  eq(t2.tier, 2);
  eq(t2.canSubmit, true);
  same(t2.audioPadIds, ["c3"]);
  same(t2.unifiedTracks, ["Game", "Voice chat", "My microphone"]);

  const c2VoiceOnly = makeClip("c2", 9, 122_000, { tracks: [track(0, "Game"), track(1, "Voice")] });
  const t2DifferentNames = stitch.assessStitch([c2VoiceOnly, c3TwoTracks]);
  eq(t2DifferentNames.tier, 2, "same track count but different lane keys still pads");
  same(t2DifferentNames.audioPadIds, ["c2", "c3"]);

  // Tier 3: majority anchor flags only the true outlier regardless of position
  const outlier = makeClip("out", 6, 100_000, {
    width: 1920,
    height: 1080,
    fps: 60,
    codec: "hevc10_bit",
    is_hdr: false,
    tracks: [track(0, "Game"), track(1, "Voice")],
    starred: true,
  });
  const t3Blocked = stitch.assessStitch([outlier, c1, c2, c3]);
  eq(t3Blocked.tier, 3);
  eq(t3Blocked.anchor.id, "c1", "majority format wins even when outlier is first");
  same(t3Blocked.outlierIds, ["out"]);
  assert.match(t3Blocked.mismatchReasons.out, /1080p \(vs 1440p\)/);
  assert.match(t3Blocked.mismatchReasons.out, /SDR \(vs HDR\)/);
  assert.match(t3Blocked.mismatchReasons.out, /HEVC \(vs AV1\)/);
  eq(t3Blocked.starredCount, 1);
  eq(t3Blocked.canSubmit, false, "cannot submit Tier 3 without opting into convert");
  same(t3Blocked.lcd, { width: 1920, height: 1080, fps: 60, isHdr: false, codec: "av110_bit", trackCount: 3 });

  const t3Allowed = stitch.assessStitch([outlier, c1, c2, c3], { allowConvert: true });
  eq(t3Allowed.canSubmit, true);

  // Offline clips block submission until removed
  const withOffline = stitch.assessStitch([c1, c2, c3], { offlineIds: new Set(["c2"]) });
  eq(withOffline.canSubmit, false);
  same(withOffline.offlineIds, ["c2"]);
  eq(withOffline.mismatchReasons.c2, "Not connected right now");

  // A clip trimmed without re-encoding is in the right format, and still only joins by converting.
  const trimmed = stitch.assessStitch([c1, c2, c3], { needsConvertIds: new Set(["c2"]) });
  eq(trimmed.tier, 3, "what its file hides cannot be stream-copied");
  same(trimmed.outlierIds, [], "it is no format outlier");
  same(trimmed.convertOnlyIds, ["c2"]);
  eq(trimmed.mismatchReasons.c2, stitch.TRIMMED_WITHOUT_REENCODING);
  eq(trimmed.canSubmit, false, "not without opting into convert");
  eq(stitch.assessStitch([c1, c2, c3], { needsConvertIds: new Set(["c2"]), allowConvert: true }).canSubmit, true);
  const both = stitch.assessStitch([outlier, c1, c2, c3], { needsConvertIds: new Set(["out"]) });
  same([both.outlierIds, both.convertOnlyIds], [["out"], []], "an outlier is not counted twice");
  assert.match(both.mismatchReasons.out, /HEVC \(vs AV1\)/);
  eq(stitch.assessStitch([c1, c3], { needsConvertIds: new Set(["c2"]) }).tier, 1, "taken out of the list, it no longer counts");
});

test("evenings last until six in the morning and are called what people call them", () => {
  const at = (day, hour, minute = 0) => new Date(2026, 11, day, hour, minute);
  eq(m.eveningOf(at(25, 23, 41)), "2026-12-25");
  eq(m.eveningOf(at(26, 5, 59)), "2026-12-25", "after midnight");
  eq(m.eveningOf(at(26, 6)), "2026-12-26");
  eq(m.eveningOf(new Date(2027, 0, 1, 1)), "2026-12-31", "over the turn of the year");
  eq(m.eveningBefore("2026-12-01", 1), "2026-11-30");
  eq(m.eveningBefore("2026-10-26", 1), "2026-10-25", "also when the clocks change");

  const now = at(25, 23, 41);
  const name = (evening, when = now) => m.eveningName(evening, when);
  eq(name("2026-12-25"), "Tonight");
  eq(name("2026-12-25", at(25, 14)), "Today");
  eq(name("2026-12-25", at(26, 1)), "Tonight", "still the same evening after midnight");
  eq(name("2026-12-24"), "Last night");
  eq(name("2026-12-23"), "Wednesday");
  eq(name("2026-12-18"), "Friday 18 December", "a week ago would be this Friday too");
  eq(name("2025-12-31", new Date(2026, 1, 2, 20)), "Wednesday 31 December 2025");

  const clip = (id, when) => ({ id, recorded_at: when.toISOString(), created_at: "" });
  const list = [clip("a", at(26, 1)), clip("b", at(25, 22)), clip("c", at(23, 19))];
  same(m.byEvening(list).map((e) => [e.key, e.clips.map((c) => c.id)]), [
    ["2026-12-25", ["a", "b"]],
    ["2026-12-23", ["c"]],
  ]);
  eq(m.whenPlayed(list[1], now), "tonight 22:00");
  eq(m.whenPlayed(list[2], now), "Wednesday 19:00");
  eq(m.whenPlayed(clip("d", new Date(2026, 9, 18, 22, 14)), now), "18 October 22:14");
  const when = (played, seen = now) => m.whenPlayed(clip("e", played), seen);
  eq(when(at(25, 10, 12)), "today 10:12", "seen in the evening");
  eq(when(at(25, 17)), "tonight 17:00");
  eq(when(at(25, 22), at(26, 1)), "tonight 22:00", "after midnight");
  eq(when(at(24, 14)), "yesterday 14:00");
  eq(when(at(24, 21, 48)), "last night 21:48");
  eq(when(at(25, 1), at(25, 14)), "last night 01:00");
  eq(when(at(27, 8)), "27 December 08:00", "the clock was wrong");
});

test("sound tracks have the names the user knows", () => {
  same(["Game", "Voice", "Microphone", "Other"].map(m.laneName), [
    "Game",
    "Voice chat",
    "My microphone",
    "Music and browser",
  ]);
  eq(m.laneName("Game Audio"), "Game", "older clips");
  eq(m.laneName("Commentary"), "Commentary", "a name from elsewhere");
});

test("the track with all other sound says whose voices are in it", () => {
  const exe = "hades2.exe";
  for (const stored of ["Other", "Desktop Audio"]) assert.match(m.laneNote(stored, exe), /friends' voices/, stored);
  for (const stored of ["Game", "Voice", "Microphone", "Commentary", ""]) eq(m.laneNote(stored, exe), null, stored);
  assert.match(m.laneTitle("Other", exe, true, ["Other"]), /^On\. .*friends' voices/);
  eq(m.laneTitle("Voice", exe, false, ["Game", "Other"]), 'Off, but your friends\' voices are also in "Music and browser"');
  eq(m.laneTitle("Voice", exe, false, ["Game"]), "Off: it is not sent", "nor in the other track");
  eq(m.laneTitle("Game", exe, false, ["Other"]), "Off: it is not sent");
  eq(m.laneTitle("Voice", exe, true, ["Voice", "Other"]), "On");
});

test("in a clip of the desktop the whole PC is in the track of the game", () => {
  const exe = "explorer.exe";
  assert.match(m.laneNote("Game", exe), /^The whole PC, .*friends' voices/);
  eq(m.laneNote("Other", exe), null, "without the voice chat");
  eq(m.laneTitle("Voice", exe, false, ["Game", "Other"]), 'Off, but your friends\' voices are also in "Game"');
  eq(m.laneTitle("Voice", exe, false, ["Other"]), "Off: it is not sent");
});

test("several saves of one moment lie on one pile", () => {
  const at = (minute, second) => new Date(2026, 11, 25, 22, minute, second).toISOString();
  const replay = (id, when, secs = 120, more = {}) => ({
    id, recorded_at: when, created_at: when, duration_ms: secs * 1000,
    origin: "replay", game_exe: "a.exe", game_name: "Hades II", title: "Hades II", starred: false, ...more,
  });
  const ids = (list) => m.pilesOf(list).map((pile) => pile.map((c) => c.id).join("+"));
  same(ids([replay("b", at(10, 8)), replay("a", at(10, 0))]), ["b+a"], "pressed twice");
  same(ids([replay("b", at(10, 40)), replay("a", at(10, 0))]), ["b", "a"], "pressed for something else");
  same(ids([replay("b", at(10, 20), 30), replay("a", at(10, 0), 30)]), ["b", "a"], "less than half in common");
  same(ids([replay("b", at(10, 5), 30), replay("a", at(10, 0), 120)]), ["a+b"], "the longer one is shown");
  same(ids([replay("c", at(10, 50)), replay("b", at(10, 25)), replay("a", at(10, 0))]), ["c+b", "a"], "no chains");
  same(ids([replay("b", at(10, 8)), replay("a", at(10, 0), 120, { starred: true })]), ["a+b"], "the starred one is shown");
  same(ids([replay("b", at(10, 8)), replay("a", at(10, 0), 120, { title: "Last boss" })]), ["a+b"], "else the named one");
  same(ids([replay("b", at(10, 8)), replay("a", at(10, 0), 120, { game_exe: "b.exe" })]), ["b", "a"], "another game");
  same(ids([replay("b", at(10, 8)), replay("a", at(10, 0), 120, { origin: "edit" })]), ["b", "a"], "an edit is not a save");
  // The recorder never puts two formats into one file: these have no picture in common.
  const format = { width: 2560, height: 1440, fps: 60, codec: "av1", is_hdr: false };
  for (const other of [{ width: 1920 }, { height: 1600 }, { fps: 120 }, { codec: "hevc" }, { is_hdr: true }]) {
    const list = [replay("b", at(10, 8), 120, { ...format, ...other }), replay("a", at(10, 0), 120, format)];
    same(ids(list), ["b", "a"], `another ${Object.keys(other)}`);
  }
});

test("of the clips of version 1, which all read as replays, only replays lie on one pile", () => {
  const clip = (id, second, secs, name = "2026-10-02_22-10-00_000") => ({
    id, recorded_at: null, created_at: new Date(2026, 9, 2, 22, 10, second).toISOString(), duration_ms: secs * 1000,
    origin: "replay", game_exe: "a.exe", game_name: "Hades II", title: "Hades II", starred: false,
    width: 2560, height: 1440, fps: 60, codec: "av1", is_hdr: false, file_path: `D:\\Clips\\Hades_II_${name}_0a1b2c3d.mp4`,
  });
  const piles = (...list) => m.pilesOf(list).map((pile) => pile.map((c) => c.id).join("+"));
  // A replay was as long as the setting said, and up to one piece of footage (3 seconds) longer.
  same(piles(clip("b", 8, 120.4), clip("a", 0, 122.9)), ["a+b"], "pressed twice");
  same(piles(clip("b", 8, 122.9), clip("a", 0, 120.4)), ["b+a"], "pressed twice, the other way round");
  same(piles(clip("b", 20, 65), clip("a", 0, 45)), ["b+a"], "pressed twice soon after the start");
  same(piles(clip("b", 25, 121), clip("a", 0, 110)), ["b+a"], "the full length was reached in between");
  // A recording became several clips when the format of the picture changed on the way.
  same(piles(clip("b", 4, 300), clip("a", 0, 480)), ["b", "a"], "two parts of a recording");
  same(piles(clip("b", 4, 480), clip("a", 0, 300)), ["b", "a"], "two parts, the short one first");
  same(piles(clip("b", 4, 120), clip("a", 0, 1800)), ["b", "a"], "a recording, and a replay at its end");
  same(piles(clip("b", 25, 30, "trim"), clip("a", 0, 30, "trim")), ["b", "a"], "two pieces that the editor cut out");
});
