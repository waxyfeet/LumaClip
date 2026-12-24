// Tests of the rules of an edit: what is kept of a clip, and which edit belongs to it.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/utils/edit.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const edit = (start_ms, end_ms, cuts = [], speed = 1) => ({
  start_ms,
  end_ms,
  options: { cut_ranges: cuts.map(([a, b]) => ({ start_ms: a, end_ms: b })), speed, audio_fade: false },
});

test("what is kept of a clip", () => {
  same(m.keptPieces(edit(1000, 9000)), [[1000, 9000]], "no cut");
  same(m.keptPieces(edit(1000, 9000, [[3000, 4000]])), [[1000, 3000], [4000, 9000]], "one cut");
  same(m.keptPieces(edit(1000, 9000, [[6000, 7000], [2000, 3000]])), [[1000, 2000], [3000, 6000], [7000, 9000]], "in any order");
  same(m.keptPieces(edit(1000, 9000, [[2000, 5000], [4000, 6000]])), [[1000, 2000], [6000, 9000]], "cuts that overlap");
  same(m.keptPieces(edit(1000, 9000, [[0, 2000], [8000, 12000]])), [[2000, 8000]], "cuts over the ends");
  same(m.keptPieces(edit(1000, 9000, [[0, 500], [9500, 9900]])), [[1000, 9000]], "cuts outside do nothing");
  same(m.keptPieces(edit(1000, 9000, [[0, 10000]])), [], "all of it cut out");
  eq(m.keptMs(edit(1000, 9000, [[3000, 4000]])), 7000, "how long it plays");
  eq(m.keptMs(edit(1000, 9000, [[3000, 4000]], 2)), 3500, "at double speed");
});

test("an edit only counts for the file it was made on", () => {
  const clip = { file_size_bytes: 500, duration_ms: 9000, edit: null };
  eq(m.editOf(clip), null, "none");
  const kept = { ...edit(0, 100), stamp: { file_size_bytes: 500, duration_ms: 9000 } };
  eq(m.editOf({ ...clip, edit: kept }), kept, "its own");
  eq(m.editOf({ ...clip, edit: kept, file_size_bytes: 501 }), null, "the file was replaced since");
  eq(m.editOf({ ...clip, edit: { ...kept, stamp: null } }), null, "unknown file");
});
