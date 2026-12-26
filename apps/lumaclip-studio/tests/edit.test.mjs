// Tests of the rules of an edit: what is kept of a clip, how it is changed, and which edit
// belongs to it. Where the exporter has the same rule, the cases are the ones of its tests.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/utils/edit.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const TONE = { algorithm: "bt2390", target_peak_nits: 203, exposure: 1, saturation: 1.05, contrast: 1 };
const CLIP = {
  duration_ms: 60000,
  file_size_bytes: 500,
  tracks: [{ index: 0, name: "Game" }, { index: 1, name: "Microphone" }],
  edit: null,
};
const edit = (start_ms, end_ms, cuts = [], speed = 1) => {
  const e = m.newEdit(CLIP, TONE);
  return {
    ...e,
    start_ms,
    end_ms,
    options: { ...e.options, speed, cut_ranges: cuts.map(([a, b]) => ({ start_ms: a, end_ms: b })) },
  };
};
/** An edit in short: start, end and cuts. */
const short = (e) => e && [e.start_ms, e.end_ms, ...e.options.cut_ranges.map((c) => [c.start_ms, c.end_ms])];

test("what is kept of a clip", () => {
  same(m.keptPieces(edit(1000, 9000)), [[1000, 9000]], "no cut");
  same(m.keptPieces(edit(1000, 9000, [[3000, 4000]])), [[1000, 3000], [4000, 9000]], "one cut");
  same(m.keptPieces(edit(1000, 9000, [[6000, 7000], [2000, 3000]])), [[1000, 2000], [3000, 6000], [7000, 9000]], "in any order");
  same(m.keptPieces(edit(1000, 9000, [[2000, 5000], [4000, 6000]])), [[1000, 2000], [6000, 9000]], "cuts that overlap");
  same(m.keptPieces(edit(1000, 9000, [[0, 2000], [8000, 12000]])), [[2000, 8000]], "cuts over the ends");
  same(m.keptPieces(edit(1000, 9000, [[0, 500], [9500, 9900]])), [[1000, 9000]], "cuts outside do nothing");
  same(m.keptPieces(edit(1000, 9000, [[0, 10000]])), [], "all of it cut out");
  same(m.keptPieces(edit(9000, 1000)), [], "the wrong way round");
  eq(m.keptMs(edit(1000, 9000, [[3000, 4000]])), 7000, "how long it plays");
  eq(m.keptMs(edit(1000, 9000, [[3000, 4000]], 2)), 3500, "at double speed");
});

test("the same pieces as the exporter keeps", () => {
  // compute_kept_segments_ms in crates/lumaclip-export/src/lib.rs
  same(
    m.keptPieces(edit(1000, 20000, [[5000, 8000], [7500, 10000], [14000, 16000]])),
    [[1000, 5000], [10000, 14000], [16000, 20000]],
    "overlapping cuts are joined"
  );
  same(m.keptPieces(edit(0, 10000, [[1000, 2000], [2039, 3000]])), [[0, 1000], [3000, 10000]], "39 ms between two cuts are left out");
  same(m.keptPieces(edit(0, 10000, [[1000, 2000], [2040, 3000]])), [[0, 1000], [2000, 2040], [3000, 10000]], "40 ms are kept");
  same(m.keptPieces(edit(0, 10000, [[20, 2000], [9970, 9990]])), [[2000, 9970]], "scraps at the ends");
});

test("what is kept with a clip but is no edit of ours is left alone", () => {
  // The catalogue hands out whatever it holds, and one bad entry must not take the Library.
  const clip = { file_size_bytes: 500, duration_ms: 9000 };
  const stamp = { file_size_bytes: 500, duration_ms: 9000 };
  const good = { ...edit(0, 100, [[10, 20]]), stamp };
  eq(m.editOf({ ...clip, edit: good }), good, "an edit as it should be");
  const odd = {
    "a later version": { ...good, v: 2 },
    "no version": { ...good, v: undefined },
    "only the stamp": { v: 1, stamp },
    "no options": { ...good, options: null },
    "cuts of another shape": { ...good, options: { ...good.options, cut_ranges: { 0: [1, 2] } } },
    "an empty cut": { ...good, options: { ...good.options, cut_ranges: [null] } },
    "times as text": { ...good, start_ms: "0", end_ms: "100" },
    "no tracks": { ...good, tracks: null },
    "no look": { ...good, tone: undefined },
    "a word": "edit",
    "a list": [1, 2],
  };
  for (const [what, kept] of Object.entries(odd)) {
    eq(m.editOf({ ...clip, edit: kept }), null, what);
    same(short(m.openEdit({ ...CLIP, ...clip, edit: kept }, TONE)), [0, 9000], `${what}: the editor starts afresh`);
  }
});

test("an edit only counts for the file it was made on", () => {
  const clip = { file_size_bytes: 500, duration_ms: 9000, edit: null };
  eq(m.editOf(clip), null, "none");
  const kept = { ...edit(0, 100), stamp: { file_size_bytes: 500, duration_ms: 9000 } };
  eq(m.editOf({ ...clip, edit: kept }), kept, "its own");
  eq(m.editOf({ ...clip, edit: kept, file_size_bytes: 501 }), null, "the file was replaced since");
  eq(m.editOf({ ...clip, edit: { ...kept, stamp: null } }), null, "unknown file");
});

test("a new edit changes nothing", () => {
  const e = m.newEdit(CLIP, TONE);
  same(short(e), [0, 60000], "everything is kept");
  same(e.tracks.map((t) => [t.track_index, t.muted, t.gain, t.noise_reduction]), [[0, false, 1, false], [1, false, 1, false]], "every track as it is, also the microphone");
  eq(e.options.speed, 1, "speed");
  eq(e.options.crop, null, "shape");
  eq(m.isWhole(e, 60000), true, "the whole clip");
  eq(m.isWhole(edit(0, 60000, [[1000, 2000]]), 60000), false, "a cut");
  eq(m.isWhole(edit(1, 60000), 60000), false, "the start");
  eq(m.storedEdit(e, m.newEdit(CLIP, TONE)), null, "is not kept");
  const louder = { ...e, tracks: [{ ...e.tracks[0], gain: 1.2 }, e.tracks[1]] };
  eq(m.storedEdit(louder, e), louder, "a change is");
  eq(m.sameEdit(e, { ...e, options: { ...e.options, crop: { aspect: "original", pan_x: 0.1, pan_y: 1 } } }), true, "a frame around all of it is none");
});

test("a clip opens with the edit that was kept with it", () => {
  const kept = { ...edit(5000, 20000, [[7000, 8000]], 2), even_loudness: true };
  const again = m.openEdit({ ...CLIP, edit: kept }, TONE);
  eq(m.sameEdit(again, kept), true, "the same");
  same(short(m.openEdit({ ...CLIP, edit: { ...kept, stamp: { file_size_bytes: 1, duration_ms: 1 } } }, TONE)), [0, 60000], "not one for another file");
  // Written by another version: what is missing or impossible is put right.
  const odd = { ...kept, end_ms: 99999, options: { cut_ranges: [], speed: 1, audio_fade: false }, tracks: [{ track_index: 1, muted: true, gain: 1, noise_reduction: false }] };
  const right = m.openEdit({ ...CLIP, edit: odd }, TONE);
  same(short(right), [5000, 60000], "ends with the clip");
  same(right.tracks.map((t) => t.muted), [false, true], "has every track");
  eq(right.options.crop, null, "has every option");
  same(short(m.openEdit({ ...CLIP, edit: { ...kept, start_ms: 20000, end_ms: 20010 } }, TONE)), [0, 60000], "one that keeps nothing is dropped");
});

test("the start and the end are moved, never past each other", () => {
  const e = edit(10000, 20000);
  same(short(m.moveStart(e, 12345.6)), [12346, 20000], "whole milliseconds");
  same(short(m.moveStart(e, -50)), [0, 20000], "not before the clip");
  same(short(m.moveStart(e, 30000)), [19750, 20000], "a quarter of a second stays");
  same(short(m.moveEnd(e, 0, 60000)), [10000, 10250], "from the other side too");
  same(short(m.moveEnd(e, 99999, 60000)), [10000, 60000], "not after the clip");
  const cut = edit(10000, 20000, [[12000, 19900]]);
  same(short(m.tidy(m.moveStart(cut, 19999))), [11850, 20000, [12000, 19900]], "what a cut takes out does not count");
  same(short(m.moveStart(edit(0, 200), 150)), [0, 200], "a clip that is shorter than the shortest");
});

test("I and O put the start and the end here", () => {
  const e = edit(10000, 20000);
  same(short(m.startAt(e, 15000, 60000)), [15000, 20000], "start");
  same(short(m.startAt(e, 30000, 60000)), [30000, 60000], "after the end: the end gives way");
  same(short(m.endAt(e, 15000, 60000)), [10000, 15000], "end");
  same(short(m.endAt(e, 5000, 60000)), [0, 5000], "before the start: the start gives way");
});

test("the last seconds of the recording", () => {
  same(short(m.keepLast(edit(1000, 9000), 15, 60000)), [45000, 60000], "of the recording, not of what was kept");
  same(short(m.keepLast(edit(1000, 9000), null, 60000)), [0, 60000], "all");
  same(short(m.keepLast(edit(1000, 9000), 90, 60000)), [0, 60000], "more than there is");
  same(short(m.keepLast(edit(0, 60000, [[30000, 40000], [50000, 51000]]), 15, 60000)), [45000, 60000, [50000, 51000]], "cuts in it stay, others go");
  same(short(m.keepLast(edit(0, 60000, [[40000, 47000]]), 15, 60000)), [47000, 60000], "a cut over its start");
  same(short(m.keepLast(edit(0, 60000, [[40000, 59990]]), 15, 60000)), [45000, 60000], "a cut that would leave nothing");
  eq(m.keptLast(edit(45000, 60000), 60000), 15, "says which");
  eq(m.keptLast(edit(0, 60000), 60000), null, "all");
  eq(m.keptLast(edit(45000, 59000), 60000), undefined, "neither");
  same(short(m.keepTheEnd(edit(0, 60000), 18000)), [42000, 60000], "so much that it fits");
  same(short(m.keepTheEnd(edit(0, 60000, [], 2), 18000)), [24000, 60000], "at double speed");
  same(short(m.keepTheEnd(edit(0, 60000, [[45000, 50000]]), 18000)), [37000, 60000, [45000, 50000]], "with a cut");
  same(short(m.keepTheEnd(edit(50000, 60000), 18000)), [50000, 60000], "it fits already");
});

test("a second click lets go of a length", () => {
  const all = edit(0, 120000);
  const last = (e, secs) => m.keepLast(e, secs, 120000);
  const letGo = (e, ...past) => m.letGoOfLast(e, past, [15, 30, 60, null], 120000);
  same(short(letGo(last(all, 15), all)), [0, 120000], "all of it again");
  same(short(letGo(last(all, 15), all, last(all, 30))), [0, 120000], "not one length after the other");
  same(short(letGo(last(all, 15))), [0, 120000], "nothing is known from before");
  const own = edit(10000, 40000, [[20000, 21000]]);
  same(short(letGo(last(own, 15), all, own)), [10000, 40000, [20000, 21000]], "a start and an end of one's own, with the cut");
  const since = (e) => ({ ...e, even_loudness: true });
  same(letGo(since(last(own, 15)), own), since(own), "what else was changed since then stays");
  const cut = edit(0, 120000, [[50000, 60000], [110000, 111000]]);
  const now = m.putBack(m.cutOut(last(cut, 15), 115000, 116000), 0);
  same(short(letGo(now, cut)), [0, 120000, [50000, 60000], [115000, 116000]], "and so do cuts, and what was put back");
});

test("numbers count as the program keeps them", () => {
  // It has 32 bits for each of them: 1.05 is another number when it comes back.
  const back = (n) => JSON.parse(JSON.stringify(Math.fround(n)));
  assert.notEqual(back(1.05), 1.05);
  const tone = { ...TONE, saturation: back(TONE.saturation) };
  assert.ok(m.sameTone(tone, TONE), "the usual look is still the usual one");
  assert.ok(!m.sameTone({ ...TONE, saturation: 1.1025 }, TONE), "the next step of the slider is not");
  const untouched = edit(0, 60000);
  eq(m.storedEdit({ ...untouched, tone }, untouched), null, "nothing was changed in this clip");
  const quiet = (gain) => ({ ...untouched, tracks: untouched.tracks.map((t) => ({ ...t, gain })) });
  assert.ok(m.sameEdit(quiet(back(0.35)), quiet(0.35)), "nor by a volume");
});

test("sliding what is kept", () => {
  const e = edit(10000, 20000, [[12000, 13000], [18000, 19000]]);
  same(short(m.tidy(m.slide(e, 2500, 60000))), [13000, 22500, [18000, 19000]], "a cut that is left behind goes");
  same(short(m.tidy(m.slide(e, -99999, 60000))), [0, 10000], "not before the clip, and never below zero");
  same(short(m.tidy(m.slide(e, 99999, 60000))), [50000, 60000], "not past its end");
  same(short(m.tidy(m.slide(e, -7500, 60000))), [2500, 12000], "a cut that is half outside is shortened to the end");
  same(short(m.slide(e, 0, 60000)), short(e), "back again: as before");
});

test("cutting out and putting back", () => {
  const e = edit(0, 60000);
  same(short(m.cutOut(e, 9000, 5000)), [0, 60000, [5000, 9000]], "from either side");
  same(short(m.cutOut(m.cutOut(e, 5000, 9000), 8000, 12000)), [0, 60000, [5000, 12000]], "two that touch are one");
  same(short(m.cutOut(e, 0, 9000)), [9000, 60000], "at the start: the start moves");
  same(short(m.cutOut(e, 50000, 99999)), [0, 50000], "at the end: the end moves");
  eq(m.cutOut(e, 5000, 5050), null, "a slip of the hand");
  eq(m.cutOut(e, 0, 60000), null, "nothing would be left");
  eq(m.cutOut(edit(10000, 20000), 30000, 40000), null, "outside of what is kept");
  const two = m.cutOut(m.cutOut(e, 5000, 9000), 20000, 22000);
  same(short(m.putBack(two, 0)), [0, 60000, [20000, 22000]], "put back");
  same(short(m.moveCut(two, 0, "end", 99999)), [0, 60000, [5000, 19960], [20000, 22000]], "an edge stops before the next cut");
  same(short(m.moveCut(two, 1, "start", 0)), [0, 60000, [5000, 9000], [9040, 22000]], "and after the one before");
  same(short(m.moveCut(two, 0, "start", 8990)), [0, 60000, [8900, 9000], [20000, 22000]], "a cut stays a cut");
  const tight = edit(0, 1300, [[200, 1100]]);
  eq(m.moveCut(tight, 0, "end", 1255), tight, "enough has to be left");
});

test("where playing goes on, and how far it is", () => {
  const e = edit(1000, 9000, [[3000, 4000]]);
  eq(m.playFrom(e, 2000), 2000, "in a piece");
  eq(m.playFrom(e, 3000), 4000, "at a cut");
  eq(m.playFrom(e, 3980), 3980, "a hair before the next piece is good enough");
  eq(m.playFrom(e, 0), 1000, "before the start");
  eq(m.playFrom(e, 9000), null, "at the end");
  eq(m.playedMs(e, 2000), 1000, "played so far");
  eq(m.playedMs(e, 3500), 2000, "nothing is played in a cut");
  eq(m.playedMs(e, 5000), 3000, "after it");
  eq(m.playedMs({ ...e, options: { ...e.options, speed: 0.5 } }, 5000), 6000, "in slow motion");
  eq(m.playedMs(e, 99999), 7000, "at the end");
});

test("one picture at a time", () => {
  eq(m.frameStep(0, 60, 1), 25, "the middle of the second picture");
  eq(m.frameStep(25, 60, 1), 42, "the third");
  eq(m.frameStep(42, 60, -1), 25, "back");
  eq(m.frameStep(5, 60, -1), 8, "not before the first");
  let at = 0;
  for (let i = 0; i < 240; i++) at = m.frameStep(at, 120, 1);
  eq(Math.floor((at * 120) / 1000), 240, "240 steps are 240 pictures");
  eq(m.lastFrame(edit(0, 10000), 60), 9992, "the last picture that is kept");
});

test("a frame starts where it was for that game", () => {
  const crop = { aspect: "ratio9x16", pan_x: 0.8, pan_y: 0.5 };
  const clips = [
    { id: "a", game_name: "Hades II", edit: m.withCrop(edit(0, 1000), { ...crop, pan_x: 0.1 }) },
    { id: "b", game_name: "Celeste", edit: m.withCrop(edit(0, 1000), { ...crop, pan_x: 0.2 }) },
    { id: "c", game_name: "Hades II", edit: m.withCrop(edit(0, 1000), { ...crop, aspect: "ratio1x1" }) },
    { id: "d", game_name: "Hades II", edit: m.withCrop(edit(0, 1000), crop) },
  ];
  same(m.frameOfGame(clips, { id: "a", game_name: "Hades II" }, "ratio9x16"), crop, "from another clip of the game, of the same shape");
  same(m.frameOfGame(clips, { id: "x", game_name: "Tunic" }, "ratio9x16"), { aspect: "ratio9x16", pan_x: 0.5, pan_y: 0.5 }, "else in the middle");
  eq(m.shapeOf(m.withCrop(edit(0, 1000), crop)), "ratio9x16", "the shape");
  eq(m.withCrop(edit(0, 1000), { ...crop, aspect: "original" }).options.crop, null, "as recorded is no crop");
});
