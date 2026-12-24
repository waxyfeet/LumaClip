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
const none = new Set();
// A save as the list holds it; `over` are the fields that differ from one just started.
const held = (id, startedAtMs, over = {}) => ({
  id,
  kind: "replay",
  gameName: "Elden Ring",
  startedAtMs,
  endedAtMs: null,
  clipId: null,
  listedAtMs: null,
  shownAtMs: null,
  ...over,
});

test("a save that starts gets a card at once, and only one", () => {
  const empty = [];
  const one = m.saveStarted(empty, replay("s1"), 1000);
  same(one, [held("s1", 1000)]);
  same(empty, [], "the list that was given is not changed");
  // The same start arriving twice (the event, and the recorder's status): nothing changes.
  is(m.saveStarted(one, replay("s1"), 1500), one);
  same(ids(m.savesToShow(one, none, 1000)), ["s1"]);
  is(m.replaySaveUnderWay(one), true);
});

test("a save that made a clip keeps its card until that clip is in the list", () => {
  let p = m.saveStarted([], replay("s1"), 1000);
  p = m.saveEnded(p, "s1", "c1", 2000);
  same(p[0], held("s1", 1000, { endedAtMs: 2000, clipId: "c1" }));
  is(m.replaySaveUnderWay(p), false, "the button is free again as soon as the save is over");
  // The list has not been read again yet: the card stays, so the place is never empty.
  same(ids(m.savesToShow(p, none, 2100)), ["s1"]);
  // The clip is listed: the card goes in the same draw, so the clip is never there twice.
  same(m.savesToShow(p, new Set(["c1"]), 2100), []);
  // The list is never read (the read failed): the card does not stay for ever.
  same(ids(m.savesToShow(p, none, 2000 + m.WAIT_FOR_LIST_MS - 1)), ["s1"]);
  same(m.savesToShow(p, none, 2000 + m.WAIT_FOR_LIST_MS), []);
  // The same end twice changes nothing.
  is(m.saveEnded(p, "s1", "c1", 2500), p);
});

test("a clip that is deleted right after it was saved does not bring its card back", () => {
  let p = m.saveStarted([], replay("s1"), 1000);
  p = m.saveEnded(p, "s1", "c1", 2000);
  // The list is read: the clip is in it.
  const listed = m.clipsListed(p, new Set(["c1", "older"]), true, 2100);
  same(listed[0], held("s1", 1000, { endedAtMs: 2000, clipId: "c1", listedAtMs: 2100, shownAtMs: 2100 }));
  is(m.clipsListed(listed, new Set(["c1", "older"]), true, 2200), listed, "told again: the same list");
  // Four seconds later the clip is deleted and the list is read without it.
  same(m.savesToShow(listed, new Set(["older"]), 6000), [], "no card for a save whose clip was listed");
  is(m.clipsListed(listed, new Set(["older"]), true, 6000), listed, "and nothing is unlearned");
  // Not told about the list (as it was before this was remembered): the card would be back.
  same(ids(m.savesToShow(p, new Set(["older"]), 6000)), ["s1"]);
});

test("a save that made no clip loses its card at once", () => {
  let p = m.saveStarted([], replay("s1"), 1000);
  p = m.saveEnded(p, "s1", null, 1200);
  same(m.savesToShow(p, none, 1200), []);
  is(m.replaySaveUnderWay(p), false);
  same([...m.newClipIds(p, 1200)], []);
  // The end of a save the window never saw start, with no clip: nothing to show either.
  const unknown = m.saveEnded([], "s2", null, 1300);
  same(m.savesToShow(unknown, none, 1300), []);
  same([...m.newClipIds(unknown, 1300)], []);
});

test("a clip is marked as new until it has been in front of the user for a while", () => {
  let p = m.saveStarted([], replay("s1"), 1000);
  same([...m.newClipIds(p, 1500)], [], "nothing is new while the save is under way");
  p = m.saveEnded(p, "s1", "c1", 2000);
  same([...m.newClipIds(p, 2000)], ["c1"]);
  // Listed, but nobody is looking (the window is behind the game, or shows the editor):
  // the mark does not run out.
  const unseen = m.clipsListed(p, new Set(["c1"]), false, 2100);
  same(unseen[0].listedAtMs, 2100);
  is(unseen[0].shownAtMs, null);
  // Told the same again, it gives back the very list: the window asks after every draw,
  // and a new list each time would have it draw without end.
  is(m.clipsListed(unseen, new Set(["c1"]), false, 2200), unseen);
  same([...m.newClipIds(unseen, 2100 + 3_600_000)], ["c1"], "an hour later it is still new");
  // The user comes back to the Library: from then it is marked for a few seconds more.
  const back = 2100 + 3_600_000;
  const seen = m.clipsListed(unseen, new Set(["c1"]), true, back);
  same(seen[0].listedAtMs, 2100, "when it was first listed is kept");
  same(seen[0].shownAtMs, back);
  same([...m.newClipIds(seen, back + m.NEW_CLIP_MS - 1)], ["c1"]);
  same([...m.newClipIds(seen, back + m.NEW_CLIP_MS)], []);
  // A clip nobody ever comes back to is not new for ever.
  same([...m.newClipIds(unseen, 2000 + m.UNSEEN_CLIP_MS - 1)], ["c1"]);
  same([...m.newClipIds(unseen, 2000 + m.UNSEEN_CLIP_MS)], []);
  // In front of the user from the start: the few seconds run from the first listing.
  const direct = m.clipsListed(p, new Set(["c1"]), true, 2100);
  same([...m.newClipIds(direct, 2100 + m.NEW_CLIP_MS - 1)], ["c1"]);
  same([...m.newClipIds(direct, 2100 + m.NEW_CLIP_MS)], []);
});

test("the list of clips only teaches something about saves whose clip is in it", () => {
  let p = m.saveStarted([], replay("running"), 1000);
  p = m.saveStarted(p, replay("done"), 1100);
  p = m.saveEnded(p, "done", "c-done", 2000);
  is(m.clipsListed(p, none, true, 2100), p, "an empty list: the same list");
  is(m.clipsListed(p, new Set(["someone-elses"]), true, 2100), p);
  const told = m.clipsListed(p, new Set(["c-done"]), true, 2100);
  same(told[0], p[0], "the save under way is untouched");
  same(told[1].listedAtMs, 2100);
});

for (const firstDone of ["rep", "rec"]) {
  test(`two saves end in either order, each with its own clip (${firstDone} first)`, () => {
    let p = m.saveStarted([], recording("rec"), 1000);
    p = m.saveStarted(p, replay("rep"), 1100);
    same(ids(m.savesToShow(p, none, 1200)), ["rep", "rec"], "newest first, like the clips");
    const second = firstDone === "rep" ? "rec" : "rep";
    p = m.saveEnded(p, firstDone, `c-${firstDone}`, 2000);
    is(
      m.replaySaveUnderWay(p),
      firstDone === "rec",
      "only a replay being saved keeps Save Replay busy, not a recording"
    );
    same(ids(m.savesToShow(p, new Set([`c-${firstDone}`]), 2100)), [second]);
    p = m.saveEnded(p, second, `c-${second}`, 9000);
    is(m.replaySaveUnderWay(p), false);
    same(m.savesToShow(p, new Set(["c-rep", "c-rec"]), 9100), []);
    is(m.kindOfSavedClip(p, "c-rec"), "recording");
    is(m.kindOfSavedClip(p, "c-rep"), "replay");
    is(m.kindOfSavedClip(p, "someone-elses"), null);
  });
}

test("an end the window never saw the start of is remembered as over", () => {
  // The window was opened while the save ran; the start event was gone by then.
  const p = m.saveEnded([], "s1", "c1", 5000);
  same(p, [held("s1", 5000, { gameName: "", endedAtMs: 5000, clipId: "c1" })]);
  same(ids(m.savesToShow(p, none, 5000)), ["s1"], "its clip is not listed yet");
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
  same(m.savesToShow(seen.pending, none, at), []);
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
  same([...m.newClipIds(real, 20_100)], ["c1"], "and its clip is marked as new");
  // The message once more, or a save that really made no clip: nothing changes.
  is(m.saveEnded(real, "s1", "c1", 20_200), real);
  is(m.saveEnded(real, "s1", "other", 20_200), real, "the first clip named stands");
  is(m.saveEnded(assumed, "s1", null, 20_050), assumed);
});

test("a new save can be added and old ones forgotten in one step", () => {
  // What the window does when a save starts: the status poll, which forgets old saves
  // otherwise, stands still while the window is minimised.
  let p = m.saveEnded(m.saveStarted([], replay("old"), 0), "old", null, 1000);
  const at = 1000 + m.REMEMBER_ENDED_MS;
  same(ids(m.forgetOldSaves(m.saveStarted(p, replay("next"), at), at)), ["next"]);
});

test("saves that are over are forgotten once they have nothing left to show", () => {
  let p = m.saveStarted([], replay("failed"), 0);
  p = m.saveEnded(p, "failed", null, 1000);
  p = m.saveStarted(p, recording("long"), 2000);
  is(m.forgetOldSaves(p, 1000 + m.REMEMBER_ENDED_MS - 1), p, "nothing to forget: the same list");
  const later = m.forgetOldSaves(p, 1000 + m.REMEMBER_ENDED_MS);
  same(ids(later), ["long"]);
  // A recording of an hour takes its time to save.
  is(m.forgetOldSaves(later, 3_600_000), later);

  // A save that made a clip is kept for as long as that clip is marked as new.
  let q = m.saveEnded(m.saveStarted([], replay("s1"), 0), "s1", "c1", 1000);
  is(m.forgetOldSaves(q, 3_600_000), q, "nobody has seen the clip yet");
  same(m.forgetOldSaves(q, 1000 + m.UNSEEN_CLIP_MS), []);
  q = m.clipsListed(q, new Set(["c1"]), true, 2000);
  is(m.forgetOldSaves(q, 2000 + m.NEW_CLIP_MS), q, "seen, but over for less than the minimum");
  is(m.forgetOldSaves(q, 1000 + m.REMEMBER_ENDED_MS - 1), q);
  same(m.forgetOldSaves(q, 1000 + m.REMEMBER_ENDED_MS), []);
  // Seen late: kept until the mark has run out.
  let r = m.saveEnded(m.saveStarted([], replay("s1"), 0), "s1", "c1", 1000);
  r = m.clipsListed(r, new Set(["c1"]), true, 600_000);
  is(m.forgetOldSaves(r, 600_000 + m.NEW_CLIP_MS - 1), r);
  same(m.forgetOldSaves(r, 600_000 + m.NEW_CLIP_MS), []);
});

test("a save's card follows the Library's filter and search", () => {
  const [save] = m.saveStarted([], replay("s1", "Elden Ring"), 0);
  is(m.pendingSaveMatchesView(save, "all", ""), true);
  is(m.pendingSaveMatchesView(save, "Elden Ring", ""), true);
  is(m.pendingSaveMatchesView(save, "Hades", ""), false, "another game is selected");
  is(m.pendingSaveMatchesView(save, "starred", ""), false, "a new clip is never starred");
  is(m.pendingSaveMatchesView(save, "hdr", ""), false, "not known before the clip exists");
  is(m.pendingSaveMatchesView(save, "all", "  elden "), true);
  is(m.pendingSaveMatchesView(save, "all", "hades"), false);
  // Heard of only by its end: no game to match.
  const [unknown] = m.saveEnded([], "s2", "c2", 0);
  is(m.pendingSaveMatchesView(unknown, "all", ""), true);
  is(m.pendingSaveMatchesView(unknown, "all", "elden"), false);
  is(m.pendingSaveMatchesView(unknown, "Elden Ring", ""), false, "not under a game it cannot name");
});

test("the wording names what is being saved", () => {
  is(m.savingMessage("replay"), "Saving replay...");
  is(m.savingMessage("recording"), "Saving recording...");
  is(m.savedMessage("replay", "Elden Ring", 120_000), "Replay saved: Elden Ring (120.0s)");
  is(m.savedMessage("recording", "Hades", 61_540), "Recording saved: Hades (61.5s)");
});
