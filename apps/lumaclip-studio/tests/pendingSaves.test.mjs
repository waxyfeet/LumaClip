// Tests of the pure helpers in src/utils/pendingSaves.ts. Run with `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const m = await loadTs("src/utils/pendingSaves.ts");
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);
const is = (actual, expected, label) => assert.strictEqual(actual, expected, label);

const replay = (id, game = "Elden Ring") => ({ save_id: id, kind: "replay", game_name: game });
const recording = (id, game = "Elden Ring") => ({ save_id: id, kind: "recording", game_name: game });
const ids = (list) => list.map((p) => p.id);
const listed = (...clips) => (id) => clips.includes(id);
// A save as the list holds it; `over` are the fields that differ from one just started.
const held = (id, startedAtMs, over = {}) => ({
  id,
  kind: "replay",
  gameName: "Elden Ring",
  startedAtMs,
  endedAtMs: null,
  clipId: null,
  card: true,
  ...over,
});

test("a save that starts gets a card at once, and only one", () => {
  const empty = [];
  const one = m.saveStarted(empty, replay("s1"), 1000);
  same(one, [held("s1", 1000)]);
  same(empty, [], "the list that was given is not changed");
  // The same start arriving twice (the event, and the recorder's status): nothing changes.
  is(m.saveStarted(one, replay("s1"), 1500), one);
  same(ids(m.savesToShow(one)), ["s1"]);
  is(m.replaySaveUnderWay(one), true);
});

test("a save that made a clip keeps its card until that clip is in the list", () => {
  let p = m.saveStarted([], replay("s1"), 1000);
  p = m.saveEnded(p, "s1", "c1", 2000);
  same(p[0], held("s1", 1000, { endedAtMs: 2000, clipId: "c1" }));
  is(m.replaySaveUnderWay(p), false, "the button is free again as soon as the save is over");
  // The list has not been read again yet: the card stays, so the place is never empty.
  same(ids(m.savesToShow(p)), ["s1"]);
  is(m.clipsListed(p, listed("older")), p, "a list without the clip changes nothing");
  // The clip is listed: the card goes in the same step, so the clip is never there twice.
  same(m.savesToShow(m.clipsListed(p, listed("c1"))), []);
  // The list is never read (the read failed): the card does not stay for ever.
  is(m.forgetOldSaves(p, 2000 + m.WAIT_FOR_LIST_MS - 1), p);
  same(m.savesToShow(m.forgetOldSaves(p, 2000 + m.WAIT_FOR_LIST_MS)), []);
  // The same end twice changes nothing.
  is(m.saveEnded(p, "s1", "c1", 2500), p);
});

test("a clip that is deleted right after it was saved does not bring its card back", () => {
  let p = m.saveEnded(m.saveStarted([], replay("s1"), 1000), "s1", "c1", 2000);
  p = m.clipsListed(p, listed("c1", "older"));
  same(p[0], held("s1", 1000, { endedAtMs: 2000, clipId: "c1", card: false }));
  // Four seconds later the clip is deleted and the list is read without it.
  is(m.clipsListed(p, listed("older")), p, "nothing is unlearned");
  same(m.savesToShow(p), []);
});

test("a save that made no clip loses its card at once", () => {
  const p = m.saveEnded(m.saveStarted([], replay("s1"), 1000), "s1", null, 1200);
  same(m.savesToShow(p), []);
  is(m.replaySaveUnderWay(p), false);
  // The end of a save the window never saw start, with no clip: nothing to show either.
  same(m.savesToShow(m.saveEnded([], "s2", null, 1300)), []);
});

test("the list of clips only teaches something about saves whose clip is in it", () => {
  let p = m.saveStarted([], replay("running"), 1000);
  p = m.saveStarted(p, replay("done"), 1100);
  p = m.saveEnded(p, "done", "c-done", 2000);
  is(m.clipsListed(p, listed()), p, "an empty list: the same list");
  is(m.clipsListed(p, listed("someone-elses")), p);
  const told = m.clipsListed(p, listed("c-done"));
  is(told[0], p[0], "the save under way is untouched");
  same(ids(m.savesToShow(told)), ["running"]);
});

for (const firstDone of ["rep", "rec"]) {
  test(`two saves end in either order, each with its own clip (${firstDone} first)`, () => {
    let p = m.saveStarted([], recording("rec"), 1000);
    p = m.saveStarted(p, replay("rep"), 1100);
    same(ids(m.savesToShow(p)), ["rep", "rec"], "newest first, like the clips");
    const second = firstDone === "rep" ? "rec" : "rep";
    p = m.saveEnded(p, firstDone, `c-${firstDone}`, 2000);
    is(
      m.replaySaveUnderWay(p),
      firstDone === "rec",
      "only a replay being saved keeps Save Replay busy, not a recording"
    );
    p = m.clipsListed(p, listed(`c-${firstDone}`));
    same(ids(m.savesToShow(p)), [second]);
    p = m.saveEnded(p, second, `c-${second}`, 9000);
    is(m.replaySaveUnderWay(p), false);
    same(m.savesToShow(m.clipsListed(p, listed("c-rep", "c-rec"))), []);
    is(m.kindOfSavedClip(p, "c-rec"), "recording");
    is(m.kindOfSavedClip(p, "c-rep"), "replay");
    is(m.kindOfSavedClip(p, "someone-elses"), null);
  });
}

test("an end the window never saw the start of is remembered as over", () => {
  // The window was opened while the save ran; the start event was gone by then.
  const p = m.saveEnded([], "s1", "c1", 5000);
  same(p, [held("s1", 5000, { gameName: "", endedAtMs: 5000, clipId: "c1", card: false })]);
  // A status that was read while the save was still under way arrives late: it must not
  // put the save back on screen as under way.
  const seen = m.savesSeenInStatus(p, [replay("s1")], 5100);
  is(seen.pending, p);
  is(seen.missedEnds, 0);
});

test("the recorder's status puts a save on screen that started unseen", () => {
  const seen = m.savesSeenInStatus([], [recording("s1", "Hades")], 7000);
  same(seen.pending, [held("s1", 7000, { kind: "recording", gameName: "Hades" })]);
  is(seen.missedEnds, 0);
  // The start event arriving after that changes nothing.
  is(m.saveStarted(seen.pending, recording("s1", "Hades"), 7100), seen.pending);
});

test("a save the recorder no longer lists is taken down, but not too early", () => {
  const p = m.saveStarted([], replay("s1"), 10_000);
  // A status read just before the save started does not know it yet: it stays.
  let seen = m.savesSeenInStatus(p, [], 10_000 + m.MISSED_END_AFTER_MS - 1);
  is(seen.pending, p, "unchanged, and the same list");
  is(seen.missedEnds, 0);
  // Still listed, however long it takes: it stays.
  seen = m.savesSeenInStatus(p, [replay("s1")], 10_000 + 60_000);
  is(seen.pending, p);
  is(seen.missedEnds, 0);
  // Not listed any more and its end never arrived: over, and the list should be read.
  const at = 10_000 + m.MISSED_END_AFTER_MS;
  seen = m.savesSeenInStatus(p, [], at);
  is(seen.missedEnds, 1);
  same(seen.pending[0].endedAtMs, at);
  is(seen.pending[0].clipId, null);
  same(m.savesToShow(seen.pending), []);
  // Asked again, it is not counted a second time.
  const again = m.savesSeenInStatus(seen.pending, [], at + 1000);
  is(again.missedEnds, 0);
  is(again.pending, seen.pending);
});

test("several saves the recorder no longer lists are each taken down and counted", () => {
  let p = m.saveStarted([], recording("a"), 1000);
  p = m.saveStarted(p, replay("b"), 1200);
  p = m.saveStarted(p, replay("fresh"), 9000);
  const seen = m.savesSeenInStatus(p, [], 9500);
  is(seen.missedEnds, 2);
  same(seen.pending.map((s) => s.endedAtMs), [9500, 9500, null], "the one just started stays");
  // What the window does next: forget what is old. Nothing is, yet.
  is(m.forgetOldSaves(seen.pending, 9500), seen.pending);
  same(ids(m.forgetOldSaves(seen.pending, 9500 + m.REMEMBER_ENDED_MS)), ["fresh"]);
});

test("the real end of a save still counts after the window took it to be over", () => {
  // A recording that took its time. The recorder's status, read just as the save ended,
  // gets here before the message that says which clip it made.
  const p = m.saveStarted([], recording("s1", "Hades"), 1000);
  const assumed = m.savesSeenInStatus(p, [], 20_000).pending;
  is(assumed[0].clipId, null);
  is(m.kindOfSavedClip(assumed, "c1"), null);
  const real = m.saveEnded(assumed, "s1", "c1", 20_050);
  same(real[0], held("s1", 1000, { kind: "recording", gameName: "Hades", endedAtMs: 20_000, clipId: "c1" }));
  is(m.kindOfSavedClip(real, "c1"), "recording", "so its notice says recording, not replay");
  // The message once more, or a save that really made no clip: nothing changes.
  is(m.saveEnded(real, "s1", "c1", 20_200), real);
  is(m.saveEnded(real, "s1", "other", 20_200), real, "the first clip named stands");
  is(m.saveEnded(assumed, "s1", null, 20_050), assumed);
});

test("a new save can be added and old ones forgotten in one step", () => {
  // What the window does when a save starts: the status poll, which forgets old saves
  // otherwise, stands still while the window is minimised.
  const p = m.saveEnded(m.saveStarted([], replay("old"), 0), "old", null, 1000);
  const at = 1000 + m.REMEMBER_ENDED_MS;
  same(ids(m.forgetOldSaves(m.saveStarted(p, replay("next"), at), at)), ["next"]);
});

test("saves that are over are forgotten after a while, those under way are not", () => {
  let p = m.saveEnded(m.saveStarted([], replay("failed"), 0), "failed", null, 1000);
  p = m.saveStarted(p, recording("long"), 2000);
  is(m.forgetOldSaves(p, 1000 + m.REMEMBER_ENDED_MS - 1), p, "nothing to forget: the same list");
  const later = m.forgetOldSaves(p, 1000 + m.REMEMBER_ENDED_MS);
  same(ids(later), ["long"]);
  // A recording of an hour takes its time to save.
  is(m.forgetOldSaves(later, 3_600_000), later);
});

test("the notice for a saved clip says what was saved", () => {
  is(m.savedMessage("replay", "Elden Ring", 120_000, []), "Replay saved: Elden Ring, 2:00");
  is(m.savedMessage("recording", "Elden Ring", 3_725_000, []), "Recording saved: Elden Ring, 1:02:05");
  is(
    m.savedMessage("replay", "Elden Ring", 40_000, ["without the last 3 seconds", "without your voice"]),
    "Replay saved: Elden Ring, 0:40, without the last 3 seconds, without your voice",
    "with what there is to know about it"
  );
});
