// Tests of what the window says and draws about a clip, a job and the recorder.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = {};
for (const part of ["clips", "light", "lamp", "jobs", "lengths", "format"]) {
  Object.assign(m, await loadTs(`src/utils/${part}.ts`));
}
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
  eq(m.momentOf({ ...clip, markers: [pin(130_000)] }), 116_000, "a mark behind the end does not count");
  eq(m.momentOf({ ...clip, markers: [pin(9_000)], moment_ms: 5 }), 5, "the one set by hand comes first");
  eq(m.momentOf({ ...clip, moment_ms: 500_000 }), 119_999, "never behind the end");
});

test("names the user gave, and the ones LumaClip makes up", () => {
  const game_name = "Hades II";
  const own = (title) => m.ownName({ title, game_name });
  eq(own("Hades II — Dec 25 21:04"), null, "made by the recorder");
  eq(own("Hades II — Dec 25 21:04 (Trim)"), null, "made by a trim of the old version");
  eq(own("Hades II"), null, "only the game");
  eq(own("  "), null, "nothing");
  eq(own("Phase two, no hits"), "Phase two, no hits", "a name");
  eq(own("Hades II — the last boss"), "Hades II — the last boss", "a name that starts with the game");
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
  assert.match(m.doneMessage({ ...job, result: { ...result, copied: false } }), /not on the clipboard/);
  assert.match(m.doneMessage({ ...job, result: { ...result, paths: ["a", "b", "c"] } }), /^3 clips copied\. One Ctrl\+V/);
  assert.match(m.doneMessage({ ...job, result: { ...result, notes: ["Without sound."] } }), / Without sound\.$/);
  eq(m.failedMessage({ ...job, error: "the disk is full" }), "No copy was made: the disk is full");
});
