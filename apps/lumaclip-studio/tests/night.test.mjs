// Tests of "Go through the night" and of the panel behind the status light.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const n = await loadTs("src/night/round.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const at = (time, day = 25) => {
  const [h, m, s = 0] = time.split(":").map(Number);
  return new Date(2026, 11, day, h, m, s).toISOString();
};
const clip = (id, time, more = {}) => ({
  id,
  title: `Game — ${id}`,
  game_name: "Game",
  game_exe: "game.exe",
  recorded_at: at(time),
  created_at: at(time),
  duration_ms: 30_000,
  file_size_bytes: 100,
  starred: false,
  markers: [],
  origin: "replay",
  moment_ms: null,
  reviewed_at: null,
  ...more,
});
/** The Library's order: newest first. */
const evening = [
  clip("late", "23:10"),
  clip("again2", "21:00:12"),
  clip("again1", "21:00:05"),
  clip("first save", "21:00"),
  clip("old", "19:30", { reviewed_at: at("20:00") }),
];

test("the clips to go through", () => {
  const taken = n.takeEvening(evening, "2026-12-25", {});
  same(taken.ids, ["old", "first save", "again1", "again2", "late"], "oldest first");
  eq(taken.first, "first save", "starts where nobody has looked yet");
  same([...taken.reviewed], ["old"]);
  same([...taken.again].sort(), ["again1", "again2"], "all but the first save of a moment");
  eq(taken.leftOut, null);
  const seen = evening.map((c) => ({ ...c, reviewed_at: at("23:59") }));
  eq(n.takeEvening(seen, "2026-12-25", {}).first, "old", "all seen: from the start");
  same(n.takeEvening(evening, "2026-12-24", {}).ids, [], "another evening");
  eq(n.takeEvening([], "2026-12-25", {}).first, null);
});

test("clips that cannot be reached are left out, and that is said", () => {
  const drive = (place) => ({ place, is_drive: true });
  const folder = (place) => ({ place, is_drive: false });
  const words = (away) => n.takeEvening(evening, "2026-12-25", away).leftOut;
  const taken = n.takeEvening(evening, "2026-12-25", { "first save": drive("E:\\"), late: drive("E:\\") });
  same(taken.ids, ["old", "again1", "again2"]);
  same([...taken.again], ["again2"], "the clip before is one that is there");
  eq(taken.leftOut, "2 clips of this evening are left out: E:\\ is not connected.");
  eq(words({ late: drive("E:\\"), old: drive("F:\\") }), "2 clips of this evening are left out: E:\\ and F:\\ are not connected.");
  eq(words({ late: folder("D:\\Old") }), "1 clip of this evening is left out: the folder was not found.");
  eq(words({ late: folder("D:\\Old"), old: drive("F:\\") }), "2 clips of this evening are left out: a drive is not connected, and a folder was not found.");
  eq(words({ "from another evening": drive("E:\\") }), null);
});

test("where a clip starts", () => {
  eq(n.startOf(evening[0]), 18_000, "8 seconds before the moment");
  eq(n.startOf({ ...evening[0], moment_ms: 5_000 }), 0, "never before the beginning");
});

/** Decides, and does to the clip's star what the decision asks for. */
function deciding(...clips) {
  let round = n.newRound(new Set());
  const now = new Map(clips.map((c) => [c.id, { ...c }]));
  return {
    act(id, mark) {
      const next = n.decide(round, now.get(id), mark);
      round = next.round;
      if (next.star !== null) now.get(id).starred = next.star;
      return next.star;
    },
    change: (f) => void (round = f(round)),
    mark: (id) => n.markOf(round, now.get(id)),
    sum: () => n.tally(round, [...now.values()]),
  };
}

test("every decision can be changed", () => {
  const r = deciding(clip("a", "20:00"), clip("s", "20:10", { starred: true }));
  eq(r.mark("a"), null, "nothing yet");
  eq(r.mark("s"), "star", "a star from before is shown");
  eq(r.act("a", "star"), true);
  eq(r.act("a", "star"), null, "already there");
  eq(r.mark("a"), "star");
  eq(r.act("a", "keep"), false, "the star of this round is taken back");
  eq(r.mark("a"), "keep");
  eq(r.act("a", "bin"), null);
  eq(r.mark("a"), "bin");
  eq(r.act("a", "keep"), null, "off the pile");
  eq(r.mark("a"), "keep");
  eq(r.act("s", "keep"), null, "a star from before stays");
  eq(r.mark("s"), "star");
  eq(r.act("s", "bin"), null, "and on the pile, too");
  r.change((round) => n.takeBack(round, ["s"]));
  eq(r.mark("s"), "star", "for when it comes back");
});

test("what it comes to", () => {
  const r = deciding(
    clip("a", "20:00"),
    clip("b", "20:10"),
    clip("c", "20:20", { file_size_bytes: 1.2 * 1024 ** 3 }),
    clip("d", "20:30"),
    clip("e", "20:40")
  );
  eq(n.soFar(r.sum()), "", "nothing to tell yet");
  r.act("a", "star");
  r.act("b", "keep");
  r.act("c", "bin");
  r.change((round) => n.looked(n.gotName(round, "a"), "d"));
  const { pile, ...sum } = r.sum();
  same(sum, { starred: 1, kept: 2, named: 1, open: 1, pileBytes: 1.2 * 1024 ** 3 }, "gone past is kept, too");
  same(pile.map((c) => c.id), ["c"]);
  eq(n.soFar(r.sum()), "1 starred, 2 kept, 1 for the bin");
  eq(n.pileText(1, sum.pileBytes), "1 clip goes to the Recycle Bin, 1.20 GB");
  eq(n.pileText(3, 5 * 1024 ** 2), "3 clips go to the Recycle Bin, 5.0 MB");
  r.change((round) => n.gotName(round, "c"));
  eq(r.sum().named, 1, "a name on the pile does not count");
});

test("the evening inside a sentence", () => {
  const now = new Date(2026, 11, 25, 23, 0);
  eq(n.eveningInWords("2026-12-25", now), "tonight");
  eq(n.eveningInWords("2026-12-24", now), "last night");
  eq(n.eveningInWords("2026-12-23", now), "Wednesday");
  eq(n.eveningInWords("2026-12-04", now), "Friday 4 December");
});
