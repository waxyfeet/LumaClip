// Tests of the editor's own rules: undo, the ladder of lengths, the strip, the looks, and
// what is said before a recording is replaced.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = {};
for (const part of ["history", "ladder", "stripView", "looks", "losses"]) {
  Object.assign(m, await loadTs(`src/editor/${part}.ts`));
}
const { newEdit, withCrop } = await loadTs("src/utils/edit.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
const near = (actual, expected, label) => assert.ok(Math.abs(actual - expected) < 0.001, `${label}: ${actual}`);

const TONE = m.USUAL_TONE;
const CLIP = {
  duration_ms: 60000,
  file_size_bytes: 500,
  width: 3840,
  height: 2160,
  is_hdr: true,
  sdr_white_nits: null,
  nit_timeline: [],
  edit: null,
  origin: "replay",
  tracks: [{ index: 0, name: "Game" }, { index: 1, name: "Voice" }, { index: 2, name: "Microphone" }],
};
const fresh = newEdit(CLIP, TONE);
const from = (start_ms) => ({ ...fresh, start_ms });

test("undo and redo go through everything", () => {
  let h = m.startHistory(fresh);
  eq(m.undo(h), h, "nothing to undo");
  eq(m.undo(m.startHistory(from(1000), fresh)).now, fresh, "what was done some other time goes back at once");
  eq(m.startHistory(from(0), fresh).past.length, 0, "but only when there is something");
  h = m.step(h, from(1000));
  h = m.step(h, from(2000));
  eq(m.step(h, from(2000)), h, "no step when nothing changes");
  h = m.undo(h);
  eq(h.now.start_ms, 1000, "one back");
  h = m.redo(h);
  eq(h.now.start_ms, 2000, "and on again");
  h = m.step(m.undo(h), from(5000));
  eq(m.redo(h), h, "a new step forgets what was undone");
  h = m.step(m.step(h, from(5100), true), from(5200), true);
  eq(m.undo(h).now.start_ms, 1000, "a slider that is still moving is one step");
  eq(m.step(m.startHistory(fresh), from(1), true).past.length, 1, "the first change is always a step");
  for (let i = 0; i < 300; i++) h = m.step(h, from(10000 + i));
  eq(h.past.length, 100, "at most a hundred");
});

/** What the program says about a clip in 1440p at 60 fps and 20 MB (its test has more). */
const RULES = [
  [10.1, 2560, 1440, 60, true, false],
  [17.81, 1920, 1080, 60, true, false],
  [39.49, 1280, 720, 60, true, false],
  [77.69, 1280, 720, 30, true, false],
  [489.17, 1280, 720, 30, true, true],
  [Infinity, 1280, 720, 30, false, true],
];
const plan = (secs) => {
  const i = RULES.findIndex(([upTo]) => secs <= upTo);
  const [, width, height, fps, fits, soft] = RULES[i];
  const up = RULES[i - 1];
  return { secs, width, height, fps, soft, fits, estimated_size_bytes: 1, better: up ? { secs: up[0], height: up[2], fps: up[3] } : null };
};

test("the ladder is found by asking", async () => {
  const asked = [];
  const rungs = await m.climb(async (secs) => (asked.push(secs), plan(secs)), 600);
  same(asked, [600, 489.17, 77.69, 39.49, 17.81, 10.1], "from the longest copy up");
  same(rungs.map((r) => r.upTo), [10.1, 17.81, 39.49, 77.69, 489.17, null], "where each step ends");
  same(rungs.map((r) => m.rungName(r.plan)), ["1440p", "1080p", "720p", "720p 30", "soft", "too long"], "names");
  eq(m.rungAt(rungs, 14.2), 1, "where a length is");
  eq(m.rungAt(rungs, 10.1), 0, "the end of a step belongs to it");
  near(m.placeAt(rungs, 5.05), 0.5, "in the middle of the first");
  near(m.placeAt(rungs, 13.955), 0.5, "in the middle of the second");
  near(m.placeAt(rungs, 600), 1, "at the end of the clip");
  near(m.placeAt(rungs, 6000), 1, "never outside");
  same((await m.climb(async (s) => plan(s), 8)).map((r) => r.upTo), [null], "a short clip is always the best");
  same(
    (await m.climb(async (s) => ({ ...plan(20), better: { secs: s, height: 1, fps: 1 } }), 20)).length,
    1,
    "an answer that leads nowhere ends it"
  );
});

test("what a shorter copy gains is said in words", () => {
  /** Each step against the one that a shorter copy gets. */
  const gain = (secs) => m.betterBy(plan(secs), plan(plan(secs).better.secs));
  eq(gain(14), "in 1440p", "a larger picture");
  eq(gain(60), "at 60 fps", "more pictures");
  eq(gain(200), "sharper", "more for each of them");
  for (const secs of [10.11, 14.2, 39.5, 80, 490]) {
    const longest = plan(secs).better.secs;
    const left = secs - Number(m.secsOff(secs - longest));
    assert.ok(left <= longest && left > longest - 0.11, `${secs} s: ${left} s are left, ${longest} are enough`);
  }
  eq(m.betterBy({ ...plan(20), width: 720, height: 1280 }, { ...plan(14), width: 1080, height: 1920 }), "in 1080 x 1920", "upright");
  eq(m.rungName({ ...plan(9), width: 1080, height: 1920 }), "1080p", "upright, by the short side");
  eq(m.rungName(plan(200)), "soft", "soft");
  eq(m.rungName(plan(500)), "too long", "too long");
  eq(m.secsOff(4.01), "4.1", "rounded up");
  eq(m.secsOff(4.1), "4.1", "but not further");
});

test("the strip shows what is kept and a little around it", () => {
  same(m.viewOf({ start_ms: 0, end_ms: 60000 }, 60000), { from: 0, to: 60000 }, "all");
  same(m.viewOf({ start_ms: 20000, end_ms: 30000 }, 60000), { from: 17600, to: 32400 }, "a part");
  same(m.viewOf({ start_ms: 20000, end_ms: 21000 }, 60000), { from: 18000, to: 23000 }, "a short part");
  same(m.viewOf({ start_ms: 45000, end_ms: 60000 }, 60000), { from: 41400, to: 60000 }, "the end");
  same(m.moveView({ from: 0, to: 10000 }, 55000, 60000), { from: 50000, to: 60000 }, "moved, not past the end");
  same(m.moveView({ from: 20000, to: 30000 }, -5, 60000), { from: 0, to: 10000 }, "nor before the start");
  same(m.zoomView({ from: 10000, to: 30000 }, 0.5, 20000, 60000), { from: 15000, to: 25000 }, "closer");
  same(m.zoomView({ from: 10000, to: 30000 }, 100, 20000, 60000), { from: 0, to: 60000 }, "not further than all");
  same(m.zoomView({ from: 10000, to: 11000 }, 0.1, 10500, 60000), { from: 10000, to: 11000 }, "nor closer than a second");
  near(m.placeIn({ from: 10000, to: 20000 }, 12500), 0.25, "a place");
  eq(m.timeAt({ from: 10000, to: 20000 }, 0.25), 12500, "and back");
  eq(m.timeAt({ from: 10000, to: 20000 }, 7), 20000, "not outside");
});

test("revealing an off-screen boundary and panning by wheel preserve zoom span", () => {
  same(m.revealView({ from: 15000, to: 35000 }, 5000, "start", 60000), { from: 3000, to: 23000 }, "start off-left");
  same(m.revealView({ from: 10000, to: 20000 }, 5000, "start", 60000), { from: 3200, to: 13200 }, "start uses 18% margin under 2 s");
  same(m.revealView({ from: 10000, to: 30000 }, 0, "start", 60000), { from: 0, to: 20000 }, "start clamped at 0");
  same(m.revealView({ from: 10000, to: 30000 }, 50000, "end", 60000), { from: 32000, to: 52000 }, "end off-right");
  same(m.revealView({ from: 10000, to: 20000 }, 40000, "end", 60000), { from: 31800, to: 41800 }, "end uses 18% margin under 2 s");
  same(m.revealView({ from: 10000, to: 30000 }, 60000, "end", 60000), { from: 40000, to: 60000 }, "end clamped at duration");
  same(m.panViewByWheel({ from: 10000, to: 30000 }, 100, 1000, 60000), { from: 12000, to: 32000 }, "pan right");
  same(m.panViewByWheel({ from: 10000, to: 30000 }, -150, 1000, 60000), { from: 7000, to: 27000 }, "pan left");
  same(m.panViewByWheel({ from: 5000, to: 25000 }, -500, 1000, 60000), { from: 0, to: 20000 }, "pan clamped at 0");
  same(m.panViewByWheel({ from: 35000, to: 55000 }, 500, 1000, 60000), { from: 40000, to: 60000 }, "pan clamped at duration");
  same(m.panViewByWheel({ from: 10000, to: 30000 }, 10, 0, 60000), { from: 40000, to: 60000 }, "zero width guarded");
});

test("pictures and sound stand where they belong", () => {
  const all = m.spreadOver(["a", "b", "c", "d"], 40000);
  same(all.map((p) => p.at_ms), [5000, 15000, 25000, 35000], "spread over the clip");
  same(m.picturesFor({ from: 0, to: 40000 }, 4, all), ["a", "b", "c", "d"], "each in its place");
  same(m.picturesFor({ from: 0, to: 20000 }, 4, all), ["a", "a", "b", "b"], "the nearest when there are few");
  same(m.picturesFor({ from: 0, to: 20000 }, 2, []), [null, null], "none yet");
  const lanes = [
    { track_index: 0, peaks: [0.5, 0.5, 0.5, 0.5] },
    { track_index: 1, peaks: [1, 0, 0, 0] },
  ];
  const tracks = fresh.tracks;
  same(m.soundBars(lanes, tracks, 4000, { from: 0, to: 4000 }, 4), [1, 0.5, 0.5, 0.5], "the loudest track counts");
  const off = tracks.map((t) => (t.track_index === 1 ? { ...t, muted: true } : t));
  same(m.soundBars(lanes, off, 4000, { from: 0, to: 4000 }, 4), [0.5, 0.5, 0.5, 0.5], "not one that is off");
  const quiet = off.map((t) => ({ ...t, gain: 0.5 }));
  same(m.soundBars(lanes, quiet, 4000, { from: 0, to: 4000 }, 2), [0.25, 0.25], "with its volume");
  same(m.soundBars([], tracks, 4000, { from: 0, to: 4000 }, 2), [0, 0], "no sound");
});

test("the light has a block for each time it was measured", () => {
  const hdr = { ...CLIP, nit_timeline: [0, 3, 6].map((sec_offset, i) => ({ sec_offset, peak_nits: [100, 2000, 100][i], avg_nits: 10 })) };
  const blocks = m.lightBlocks({ ...hdr, duration_ms: 9000 }, { from: 0, to: 9000 });
  same(blocks.map((b) => [b.from, b.to, b.amber > 0]), [[0, 3000, false], [3000, 6000, true], [6000, 9000, false]], "amber above white");
  eq(m.lightBlocks({ ...hdr, duration_ms: 9000 }, { from: 0, to: 2000 }).length, 1, "only what is in view");
  eq(m.lightBlocks({ ...hdr, is_hdr: false }, { from: 0, to: 9000 }).length, 0, "none without HDR");
  const long = { ...CLIP, duration_ms: 3600000, nit_timeline: Array.from({ length: 3600 }, (_, i) => ({ sec_offset: i, peak_nits: 300, avg_nits: 9 })) };
  eq(m.lightBlocks(long, { from: 0, to: 3600000 }).length, 200, "an hour is grouped");
});

test("a look is laid over the preview film as a difference", () => {
  const [natural, brighter, vivid] = m.looksFrom(TONE);
  eq(natural.tone, TONE, "the first is what the program does by itself");
  // The exporter's own test reads this file too (crates/lumaclip-export/src/tonemap.rs).
  const looks = JSON.parse(readFileSync(new URL("../../../crates/lumaclip-export/tests/data/looks.json", import.meta.url), "utf8"));
  same(m.USUAL_TONE, looks.Natural);
  same(m.looksFrom(looks.Natural).map((l) => [l.name, l.tone]), Object.entries(looks), "the exporter's three looks");

  eq(m.filterOver(TONE, TONE), null, "which needs nothing");
  near(m.filterOver({ ...TONE, saturation: 2.1 }, TONE).saturate, 2, "more colour");
  eq(m.filterOver({ ...TONE, exposure: 2, target_peak_nits: 2 * TONE.target_peak_nits }, TONE), null, "the same light");
  // Greys of 1, 20, 100, 203 and 1000 nits as the exporter makes them, 0 to 255: the natural
  // look, and what another one makes of it.
  const closeTo = (look, shown, wanted, off) => {
    const { curve } = m.filterOver(look.tone, looks.Natural);
    eq(curve[0], 0, "black stays black");
    near(curve.at(-1), 1, "white stays white");
    assert.ok(curve.every((v, i) => i === 0 || v > curve[i - 1]), "no step goes down");
    for (const [i, v] of shown.entries()) {
      const at = (v / 255) * (curve.length - 1), low = Math.floor(at);
      const now = 255 * (curve[low] + (at - low) * (curve[low + 1] - curve[low]));
      assert.ok(Math.abs(now - wanted[i]) <= off, `${look.name}: ${v} becomes ${now.toFixed(1)}, measured ${wanted[i]}`);
    }
  };
  // The brightest spot of the scene has 4000 nits, then 1000. One curve for both: the second
  // is shown a little too bright while the film plays. Paused, the exact picture is shown.
  closeTo(brighter, [22, 79, 133, 160, 217], [25, 91, 151, 179, 232], 4);
  closeTo(vivid, [22, 79, 133, 160, 217], [16, 73, 139, 172, 230], 4);
  closeTo(brighter, [22, 86, 150, 181, 238], [28, 100, 162, 192, 240], 11);
  closeTo(vivid, [22, 86, 150, 181, 238], [17, 80, 151, 185, 238], 11);
  for (const { tone } of [brighter, vivid]) {
    for (const [key, { from: least, to: most }] of Object.entries(m.TONE_RANGE)) {
      assert.ok(tone[key] >= least && tone[key] <= most, `${key} is within the sliders`);
    }
  }
});

test("what replacing the recording takes away is all named", () => {
  same(m.losses(fresh, CLIP), [], "nothing");
  same(m.losses({ ...fresh, end_ms: fresh.end_ms - 15000 }, CLIP), ["0:15.0 of it is cut away."], "a trim is copied, not encoded");
  const later = { ...fresh, start_ms: 15000 };
  eq(m.encodesAgain(later, CLIP), false, "so it stays as sharp");
  const early = "Up to 3 seconds from before the new start stay in the file; most players do not show them.";
  same(m.losses(later, CLIP), ["0:15.0 of it is cut away.", early], "a copy begins with a whole picture");
  eq(m.keptBeforeStart(later, { ...CLIP, origin: "added" }), early.replace("Up to 3", "A few"), "from elsewhere");
  eq(m.keptBeforeStart({ ...later, options: { ...later.options, speed: 2 } }, CLIP), "", "not when it is encoded");
  const all = withCrop(
    {
      ...fresh,
      start_ms: 10000,
      options: { ...fresh.options, speed: 2, audio_fade: true, cut_fade: true, cut_ranges: [{ start_ms: 20000, end_ms: 25000 }] },
      tracks: [
        { track_index: 0, muted: false, gain: 0.8, noise_reduction: false },
        { track_index: 1, muted: false, gain: 0, noise_reduction: false },
        { track_index: 2, muted: false, gain: 1, noise_reduction: true },
      ],
      even_loudness: true,
    },
    { aspect: "ratio9x16", pan_x: 0.5, pan_y: 0.5 }
  );
  same(
    m.losses(all, CLIP),
    [
      "0:15.0 of it is cut away.",
      "Of the picture only the tall part stays.",
      "It plays at 2x for good.",
      "The picture is encoded again, which costs a little sharpness.",
      "Without Voice chat: that sound is removed.",
      "Game is kept at 80 % volume.",
      "My microphone is kept with the noise taken out.",
      "The sound fades in and out.",
      "The cuts are softened.",
    ],
    "everything"
  );
  const quiet = { ...fresh, tracks: fresh.tracks.map((t) => ({ ...t, muted: true })) };
  same(m.losses(quiet, CLIP), ["Without Game, Voice chat and My microphone: that sound is removed."], "several tracks");
  same(m.losses(withCrop(fresh, { aspect: "ratio16x9", pan_x: 0, pan_y: 0 }), CLIP), [], "a crop that changes nothing is none");
});
