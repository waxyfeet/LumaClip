// Tests of the rules behind the Library that can be stated without a screen.
import assert from "node:assert/strict";
import { test } from "node:test";
import { loadTs } from "./load-ts.mjs";

const { matcher } = await loadTs("src/library/search.ts");
const shelf = await loadTs("src/library/shelf.ts");
const nights = await loadTs("src/library/nights.ts");
const line = await loadTs("src/library/nightLine.ts");
const words = await loadTs("src/library/words.ts");
const offline = await loadTs("src/utils/offline.ts");
const evenings = await loadTs("src/utils/evenings.ts");
const light = await loadTs("src/utils/light.ts");
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

// Local time throughout, as the window works with it.
const at = (text) => new Date(text.replace(" ", "T"));
const NOW = at("2026-12-25 23:41:08");
let nr = 0;
const clip = (when, over = {}) => ({
  id: `c${++nr}`,
  title: over.game_name ?? "Nightline GT",
  game_name: "Nightline GT",
  game_exe: "nightline.exe",
  created_at: at(when).toISOString(),
  recorded_at: at(when).toISOString(),
  duration_ms: 30_000,
  origin: "replay",
  starred: false,
  moment_ms: null,
  reviewed_at: null,
  markers: [],
  ...over,
});

test("a search finds names, games, stars and days, and every word has to fit", () => {
  const clips = {
    tonight: clip("2026-12-25 23:34", { title: "Last-lap overtake" }),
    late: clip("2026-12-26 01:10", { title: "Pokémon night", game_name: "Pokémon" }),
    yesterday: clip("2026-12-24 21:00", { starred: true, game_name: "Elden Ring", title: "Elden Ring — Dec 24 21:00" }),
    friday: clip("2026-12-18 20:00", { title: "Friday the 13th, part two" }),
    october: clip("2026-10-18 20:00", { title: "Starfall", game_name: "Starfield" }),
    october2: clip("2026-10-02 20:00"),
    older: clip("2025-10-18 20:00", { title: "May be the best one" }),
  };
  const find = (query) => {
    const fits = matcher(query, NOW);
    return Object.keys(clips).filter((k) => fits(clips[k]));
  };
  same(find("OVERTAKE"), ["tonight"]);
  same(find("overtake elden"), [], "every word has to fit");
  same(find("lap night"), ["tonight"], "a part of a word is enough");
  same(find("pokemon"), ["late"], "accents do not matter");
  same(find("today"), ["tonight", "late"], "one o'clock at night still belongs to the evening");
  same(find("tonight"), ["tonight", "late"]);
  same(find("yesterday"), ["yesterday"]);
  same(find("last night"), ["yesterday"]);
  same(find("last ni"), ["yesterday"], "while it is being typed");
  same(find("last"), ["tonight"], "alone it is only a word");
  same(find("friday"), ["tonight", "late", "friday", "october2"], "the evenings of a Friday, and the name");
  same(find("october"), ["october", "october2", "older"]);
  same(find("18 october"), ["october", "older"]);
  same(find("october 18th 2026"), ["october"]);
  same(find("oct 2"), ["october2"]);
  same(find("2025"), ["older"]);
  same(find("may"), ["older"], "a word that is a month is still found in a name");
  same(find("starred"), ["yesterday"]);
  same(find("star"), ["yesterday", "october"], "the beginning of a word can still become a game");
  same(find("ring dec"), ["yesterday"], "the day, not the date in the name LumaClip made up");
  same(find("21:00"), [], "that made-up name is not searched");
  eq(matcher("  ", NOW), null, "nothing asked");
  eq(matcher(" , ", NOW), null);
});

const stands = (shelves) => shelves.map((s) => [s.evening, ...s.cells.map((c) => (c.save ? c.key : c.clip.title))]);

test("clips stand by evening in the order they were played, and what did not change stays the same", () => {
  const a = clip("2026-12-25 23:34", { title: "a" });
  const b = clip("2026-12-25 21:00", { title: "b" });
  // Cut today from something recorded on Wednesday: it belongs to Wednesday.
  const cut = clip("2026-12-23 21:00", { title: "cut", origin: "edit", created_at: at("2026-12-25 23:40").toISOString() });
  const c = clip("2026-12-23 22:00", { title: "c" });
  const first = shelf.shelvesOf([cut, a, b, c], []);
  same(stands(first), [["2026-12-25", "a", "b"], ["2026-12-23", "c", "cut"]]);

  const starred = { ...b, starred: true };
  const next = shelf.shelvesOf([cut, a, starred, c], [], first);
  assert.notStrictEqual(next[0], first[0]);
  eq(next[1], first[1], "the evening nothing happened to is the same object");
});

test("a save under way stands at the front of its evening, also when that has no clip yet", () => {
  const save = (id, when) => ({ id, kind: "replay", gameName: "Hades", startedAtMs: at(when).getTime(), endedAtMs: null, clipId: null, card: true });
  const old = clip("2026-12-23 22:00", { title: "old" });
  const alone = shelf.shelvesOf([old], [save("s1", "2026-12-25 23:41")]);
  same(stands(alone), [["2026-12-25", "save-s1"], ["2026-12-23", "old"]]);
  const tonight = clip("2026-12-25 23:34", { title: "a" });
  const two = shelf.shelvesOf([tonight, old], [save("s2", "2026-12-25 23:42"), save("s1", "2026-12-25 23:41")]);
  same(stands(two)[0], ["2026-12-25", "save-s2", "save-s1", "a"], "newest first");
  // The save is over: the evening is built again without its card.
  same(stands(shelf.shelvesOf([tonight, old], [], two))[0], ["2026-12-25", "a"]);
});

test("arrow keys go to the card that stands there, across evenings and shorter rows", () => {
  const rows = [
    { evening: "e1", keys: ["save-1", "a", "b", "c"] },
    { evening: "e1", keys: ["d", "e"] },
    { evening: "e2", keys: ["f", "g", "h", "i"] },
  ];
  const go = (key, step) => shelf.stepFrom(rows, key, step);
  eq(go("a", "left"), "a", "a save under way is not a stop");
  eq(go("c", "right"), "d", "on to the next row");
  eq(go("c", "down"), "e", "a shorter row: its last card is the nearest");
  eq(go("e", "down"), "g", "the same column in the next evening");
  eq(go("i", "up"), "e");
  eq(go("d", "up"), "a", "nothing but a save above: the card next to it");
  eq(go("a", "up"), "a", "the edge");
  eq(go("i", "right"), "i");
  eq(go("g", "first"), "a");
  eq(go("g", "last"), "i");
  eq(go("gone", "down"), "a", "a card that is not there any more");
  eq(shelf.stepFrom([], "a", "down"), null);
});

test("an open pile stands as rows of its own below the row it is in", () => {
  const when = (s) => `2026-12-25 20:31:${s}`;
  const pile = [clip(when("10"), { id: "p1" }), clip(when("05"), { id: "p2" }), clip(when("00"), { id: "p3", starred: true })];
  const list = [clip("2026-12-25 22:00", { id: "x" }), ...pile, clip("2026-12-25 19:00", { id: "y" })];
  const [tonight] = shelf.shelvesOf(list, []);
  same(tonight.cells.map((c) => c.key), ["x", "p3", "y"], "the one with a star is on top");
  const rows = (open) => shelf.rowsOf([tonight], 2, open).map((r) => r.keys);
  same(rows(null), [["x", "p3"], ["y"]]);
  same(rows(["p1"]), [["x", "head-p3"], ["p3", "p1"], ["p2"], ["y"]]);
  same(rows(["x"]), [["x", "p3"], ["y"]], "a single clip is not a pile that could be open");
});

test("when a card leaves, the keyboard goes to the one after it, else to the one before", () => {
  const there = (...keys) => (k) => keys.includes(k);
  const order = ["a", "b", "c", "d"];
  eq(shelf.neighbourOf(order, "b", there("a", "c", "d")), "c");
  eq(shelf.neighbourOf(order, "b", there("a", "d")), "d", "two left at once");
  eq(shelf.neighbourOf(order, "d", there("a", "b", "c")), "c");
  eq(shelf.neighbourOf(order, "a", there()), null);
  eq(shelf.neighbourOf(order, "unknown", there("a")), null);
});

test("the map shows twelve weeks from Monday, the newest on top, and nothing for days to come", () => {
  const shelves = shelf.shelvesOf([clip("2026-12-25 22:00"), clip("2026-12-25 23:00", { starred: true }), clip("2026-12-21 22:00")], []);
  const weeks = nights.weeksOf(shelves, NOW);
  eq(weeks.length, 12);
  same(weeks[0].nights.map((n) => n && n.clips), [1, 0, 0, 0, 2, null, null]);
  eq(weeks[0].nights[4].starred, 1);
  eq(weeks[11].nights[0].evening, "2026-10-05");
  same(weeks.map((w) => w.month), ["Dec", "", "", "", "Nov", "", "", "", "Oct", "", "", ""]);
  eq(nights.nightName(weeks[0].nights[4], NOW), "Friday 25 December, 2 clips, 1 with a star");
  eq(nights.nightName(weeks[0].nights[1], NOW), "Tuesday 22 December, no clips");
  // At one o'clock at night the evening before is still the newest.
  const late = nights.weeksOf(shelves, at("2026-12-28 01:00"));
  eq(late[0].nights[6].evening, "2026-12-27");
});

test("the arrow keys on the map move by day and by week and stop at its edges", () => {
  const weeks = nights.weeksOf([], NOW);
  const go = (from, step) => nights.nightFrom(weeks, from, step);
  eq(go("2026-12-25", "ArrowLeft"), "2026-12-24");
  eq(go("2026-12-21", "ArrowLeft"), "2026-12-20", "from Monday back to Sunday");
  eq(go("2026-12-25", "ArrowRight"), "2026-12-25", "tomorrow is not there yet");
  eq(go("2026-12-18", "ArrowUp"), "2026-12-25");
  eq(go("2026-12-25", "ArrowDown"), "2026-12-18");
  eq(go("2026-12-20", "ArrowUp"), "2026-12-20", "that Sunday is still to come");
  eq(go("2026-11-04", "Home"), "2026-12-25");
  eq(go("2026-11-04", "End"), "2026-10-05");
});

test("more clips make a night brighter, up to a point", () => {
  eq(nights.strengthOf(0), 0);
  assert.ok(nights.strengthOf(1) < nights.strengthOf(4));
  assert.ok(nights.strengthOf(4) < nights.strengthOf(9));
  eq(nights.strengthOf(50), nights.strengthOf(20));
});

const session = (id, game, from, to, gaps = []) => ({
  id,
  game_name: game,
  game_exe: `${game.toLowerCase()}.exe`,
  started_at: at(`2026-12-25 ${from}`).toISOString(),
  ended_at: at(`2026-12-25 ${to}`).toISOString(),
  gaps: gaps.map(([f, t, reason]) => ({ from: at(`2026-12-25 ${f}`).toISOString(), to: at(`2026-12-25 ${t}`).toISOString(), reason })),
});

test("the night line has a stretch for each game, its clips and what was not recorded", () => {
  const hades = (when, id) => clip(`2026-12-25 ${when}`, { id, game_exe: "hades.exe", game_name: "Hades" });
  const shelves = shelf.shelvesOf([hades("20:30", "h1"), hades("21:02", "h2"), clip("2026-12-25 21:30", { id: "p1", game_exe: "portal.exe" })], []);
  const sessions = [
    session("s2", "Portal", "21:01", "22:01", [["21:31", "21:37", "1Password was on screen"]]),
    session("s1", "Hades", "20:00", "21:00"),
    { ...session("s0", "Hades", "20:00", "21:00"), started_at: at("2026-12-24 20:00").toISOString() },
  ];
  const night = line.nightLineOf(shelves[0], sessions, null);
  same(night.stretches.map((s) => [s.game, s.minutes, s.breakBefore]), [["Hades", 60, 0], ["Portal", 60, 1]]);
  same(night.stretches[0].marks, [{ key: "h2", at: 1 }, { key: "h1", at: 0.5 }], "saved just after the game had closed: still its own");
  same(night.stretches[1].marks.map((m) => m.key), ["p1"], "and not a mark in the next game");
  same(night.stretches[1].gaps, [{ from: 0.5, to: 0.6, reason: "1Password was on screen" }]);
  eq(night.sentence, "Everything was recorded, except 6 minutes: 1Password was on screen.");
  eq(night.endedAt, at("2026-12-25 22:01").getTime());
  // A game is running: its stretch goes on until now.
  const running = line.nightLineOf(shelves[0], sessions, at("2026-12-25 23:01").getTime());
  eq(running.stretches[1].minutes, 120);
  eq(line.nightLineOf(shelves[0], [sessions[2]], null), null, "nothing is known about this evening");
});

test("the sentence about the night is true for a short gap, many gaps and mostly gaps", () => {
  const say = line.recordedSentence;
  const min = 60_000;
  eq(say(60 * min, []), "Everything was recorded.");
  eq(say(60 * min, [{ ms: 40_000, reason: "Paused" }]), "Everything was recorded, except 40 seconds: Paused.");
  eq(say(180 * min, [{ ms: 5 * min, reason: "Paused" }, { ms: 60 * min, reason: "The recorder had stopped" }, { ms: min, reason: "Paused" }]),
    "Everything was recorded, except 1 hour 6 minutes: The recorder had stopped, Paused.");
  eq(say(60 * min, [{ ms: 48 * min, reason: "Paused" }]), "Only 12 minutes of 1 hour were recorded: Paused.");
});

const GB = 1024 ** 3;
const outlook = (over) => ({
  used_bytes: 38 * GB, starred_bytes: 0, cap_bytes: 50 * GB, room_for: 41, next_ids: [], next_bytes: 0,
  over_count: 0, over_bytes: 0, over_for_good: 0, for_good: null, elsewhere: 0, drive: "D:\\", drive_free_bytes: null,
  ...over,
});

test("the storage rule is told in one sentence, from what is known", () => {
  eq(words.usedText(outlook()), "38 of 50 GB");
  eq(words.usedText(outlook({ used_bytes: 0.42 * GB })), "0.4 of 50 GB");
  eq(words.usedText(outlook({ cap_bytes: 0 })), "38 GB");
  eq(words.ruleText(outlook()), "Room for about 40 more. Then the oldest clip without a star goes to the Recycle Bin.");
  eq(words.ruleText(outlook({ room_for: 7 })), "Room for about 7 more. Then the oldest clip without a star goes to the Recycle Bin.");
  eq(words.ruleText(outlook({ room_for: 0 })), "It is full. At the next save the oldest clip without a star goes to the Recycle Bin.");
  eq(words.ruleText(outlook({ room_for: null })), "When it is full, the oldest clip without a star goes to the Recycle Bin.");
  eq(words.ruleText(outlook({ over_count: 3, room_for: 0 })), "At the next save 3 clips go to the Recycle Bin.");
  eq(words.ruleText(outlook({ over_count: 1, room_for: 0 })), "At the next save 1 clip goes to the Recycle Bin.");
  eq(words.ruleText(outlook({ cap_bytes: 0, room_for: null })), "No limit is set.");
  eq(words.nextIsNear(outlook()), false);
  eq(words.nextIsNear(outlook({ used_bytes: 40 * GB })), true);
  eq(words.nextIsNear(outlook({ cap_bytes: 0 })), false);
  eq(words.usedText(outlook({ used_bytes: 30 * GB, starred_bytes: 8 * GB, cap_bytes: 0 })), "38 GB", "without a limit all clips count");
  const tooNew = outlook({ used_bytes: 51 * GB, room_for: 0, next_ids: [] });
  eq(words.ruleText(tooNew), "It is full, but these clips are too new to go.");
});

test("it is said beforehand that clips are deleted for good, and why", () => {
  const rule = (over) => words.ruleText(outlook(over));
  const next = (over) => words.nextText(outlook(over));
  eq(rule({ for_good: "no_bin" }), "Room for about 40 more. Then the oldest clip without a star is deleted for good: that drive has no Recycle Bin.");
  eq(rule({ for_good: "nearly_full", room_for: 0 }), "It is full. At the next save the oldest clip without a star is deleted for good: the drive will be nearly full by then.");
  const now = { for_good: "nearly_full", over_count: 3, over_for_good: 3 };
  eq(rule(now), "At the next save 3 clips are deleted for good: the drive is nearly full.");
  eq(rule({ ...now, over_for_good: 2 }), "At the next save 3 clips go, 2 of them for good: the drive is nearly full.");
  eq(rule({ ...now, over_count: 1, over_for_good: 1 }), "At the next save 1 clip is deleted for good: the drive is nearly full.");

  eq(next(), "When the limit is reached, the first of these goes to the Recycle Bin. Clips with a star stay.");
  eq(next({ over_count: 1 }), "At the next save the first of these goes to the Recycle Bin. Clips with a star stay.");
  eq(next(now), "At the next save the first 3 are deleted for good: the drive is nearly full. Clips with a star stay.");
});

test("the figures are about the drive that new clips go to, and say so when there are others", () => {
  const other = outlook({ elsewhere: 2, starred_bytes: 2 * GB, for_good: "no_bin" });
  eq(words.usedText(other), "38 of 50 GB on D:");
  eq(words.usedText(outlook({ elsewhere: 2, cap_bytes: 0, drive: "\\\\nas\\clips\\" })), "38 GB on \\\\nas\\clips");
  eq(
    words.nextText(other),
    "When the limit is reached, the first of these is deleted for good: that drive has no Recycle Bin. Clips with a star stay, and their 2.0 GB do not count. Clips on other drives stay as they are."
  );
});

const tidied = (id, game, when, title = `${game} — made up`) => ({ id, title, game_name: game, recorded_at: at(when).toISOString(), file_size_bytes: 1000 });

test("what the storage rule removed is told until it was read, and never told wrong", () => {
  const receipt = (removed, forGood = false) => ({
    removed: removed.map((c) => ({ ...c, for_good: forGood })),
    freed_bytes: 1000 * removed.length,
    to_recycle_bin: !forGood,
    missing: 0,
    over_bytes: 0,
    came_back: [],
  });
  const hopper = tidied("t1", "Cloud Hopper", "2026-10-02 20:00", "Cloud Hopper");
  const boss = tidied("t2", "Hades", "2025-10-03 20:00", "No hits");
  eq(words.receiptText(receipt([hopper]), NOW), "1 clip went to the Recycle Bin to make room: Cloud Hopper, 2 October");
  eq(words.receiptText(receipt([boss, hopper, hopper]), NOW), "3 clips went to the Recycle Bin to make room: No hits, 3 October 2025, and 2 more");
  eq(words.receiptText(receipt([hopper], true), NOW), "1 clip was deleted for good to make room: Cloud Hopper, 2 October");

  const one = words.withReceipt(null, receipt([hopper]));
  const both = words.withReceipt(one, receipt([boss, boss], true));
  same(both.removed.map((c) => c.id), ["t1", "t2", "t2"], "not read yet: told together");
  eq(words.receiptText(both, NOW), "3 clips were deleted to make room, 2 of them for good: Cloud Hopper, 2 October, and 2 more");
  eq(both.to_recycle_bin, false, "not all of them are in the Recycle Bin");
  eq(words.withReceipt(null, receipt([])), null, "entries without a file are no news");
});

test("recordings that wait are counted with their size", () => {
  eq(words.unsavedText({ count: 1, total_bytes: 2.1 * 1024 ** 3, folders: [] }), "1 recording is waiting to be saved (2.1 GB)");
  eq(words.unsavedText({ count: 2, total_bytes: 340 * 1024 ** 2, folders: [] }), "2 recordings are waiting to be saved (340 MB)");
});

test("clips that are away are counted, named and told apart from a folder that is gone", () => {
  const drive = (place) => ({ place, is_drive: true });
  const folder = (place) => ({ place, is_drive: false });
  const clips = ["a", "b", "c", "d"].map((id) => ({ id }));
  const away = (where) => offline.summarizeOfflineClips(clips, where);

  // Ids that are not listed are ignored, and a clip named like a property every object
  // has is not mistaken for one that is away.
  same(offline.summarizeOfflineClips([...clips, { id: "constructor" }], { a: drive("F:\\"), z: drive("Z:\\") }), { ids: ["a"], drives: ["F:\\"], folders: [] });
  eq(offline.unreachablePlaceOf({ a: drive("F:\\") }, "a").place, "F:\\");
  eq(offline.unreachablePlaceOf({}, "toString"), null);
  same(away({ a: drive("F:\\"), d: drive("f:\\") }).drives, ["F:\\"], "one drive written two ways");

  eq(offline.awayText(drive("F:\\")), "On F:, which is not connected");
  eq(offline.awayText(drive("\\\\nas\\clips")), "On \\\\nas\\clips, which is not connected");
  eq(offline.awayText(folder("C:\\Old")), "Folder not found: C:\\Old");

  eq(offline.awayLine(away({})), null);
  eq(offline.awayLine(away({ a: drive("F:\\") })), "1 clip is on F:, which is not connected. It opens again when the drive is back.");
  eq(offline.awayLine(away({ a: drive("F:\\"), b: drive("G:\\") })), "2 clips are on F: and G:, which are not connected. They open again when the drives are back.");
  eq(offline.awayLine(away({ a: folder("C:\\Old"), b: folder("C:\\Old") })), "2 clips cannot be opened: C:\\Old was not found. Put the folder back, with the clips inside, and they open again.");
  eq(offline.awayLine(away({ a: drive("F:\\"), b: folder("C:\\Old") })), "2 clips cannot be opened: F: is not connected, and C:\\Old was not found.");
  eq(offline.clipsDriveLine("d:\\"), "D: is not connected, so new clips cannot be saved.");

  const question = offline.takeOutQuestion(away({ a: drive("F:\\"), b: drive("F:\\") }));
  eq(question.title, "Take 2 clips out of the Library?");
  eq(question.text, "Their files stay on F:. The Library forgets the clips with their names, stars and marks, also when the drive is there again.");
  eq(offline.takeOutQuestion(away({ a: folder("C:\\Old") })).text, "No file is deleted. The Library forgets the clip with its name, star and marks, also when the place is there again.");
});

test("a refresh by hand always says something, and only what is known", () => {
  const none = { ids: [], drives: [], folders: [] };
  const say = offline.refreshedMessage;
  eq(say(9, 0, none), "Up to date: 9 clips.");
  eq(say(0, 0, none), "Up to date: no clips yet.");
  eq(say(7, 2, none), "2 clips left the Library: their files are gone.");
  eq(say(9, 0, { ids: ["a"], drives: ["F:\\"], folders: [] }), "1 clip is on F:, which is not connected. It opens again when the drive is back.");
  eq(say(9, 1, "asking"), "1 clip left the Library: its file is gone. Up to date: 9 clips. Windows is still looking for a drive.");
  eq(say(9, 0, null), "The list is up to date: 9 clips. Which drives are connected could not be checked.");
  eq(offline.takenOutMessage(3, 3), "3 clips taken out of the Library. No file was deleted.");
  eq(offline.takenOutMessage(3, 2), "2 of 3 clips taken out of the Library. The rest can be reached again.");
  eq(offline.takenOutMessage(1, 0), "Nothing was taken out: the clip can be reached again.");
});

test("a heading never shows the date twice", () => {
  const both = (evening) => [evenings.eveningName(evening, NOW), evenings.besideName(evening, NOW)];
  same(both("2026-12-25"), ["Tonight", "Friday 25 December"]);
  same(both("2026-12-24"), ["Last night", "Thursday 24 December"]);
  same(both("2026-12-23"), ["Wednesday", "23 December"]);
  same(both("2026-12-18"), ["Friday 18 December", ""]);
  same(both("2025-12-18"), ["Thursday 18 December 2025", ""]);
});

test("a flash that is in the list is on the card, whatever the length of the clip", () => {
  for (const seconds of [7200, 125, 30, 15]) {
    // As the program sends them: the brightest second of each of 24 stretches.
    const stretches = Math.min(24, seconds);
    for (let flash = 0; flash < stretches; flash++) {
      const nit_timeline = Array.from({ length: stretches }, (_, i) => ({
        sec_offset: Math.floor((i * seconds) / stretches),
        peak_nits: i === flash ? 1500 : 120,
        avg_nits: 50,
      }));
      const bars = light.lightBars({ is_hdr: true, nit_timeline, duration_ms: seconds * 1000, sdr_white_nits: null }, 24);
      const lit = bars.filter((b) => b.amber > 0).length;
      eq(lit >= 1 && lit <= 2, true, `${seconds} s, value ${flash}: ${lit}`);
    }
  }
});
