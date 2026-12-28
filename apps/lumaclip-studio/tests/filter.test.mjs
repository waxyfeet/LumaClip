// Tests of what the Library shows: everything, only the clips or only the screenshots, together
// with a game, a star and the search.
import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { loadWindow, openPage } from "./window.mjs";

const page = openPage();
const m = await loadWindow(`
  export { startKeys } from "./kit/keys";
  export { Evening } from "./library/Evening";
  export { Library } from "./library/Library";
  export { move, place, showAll } from "./library/place";
  export { Side } from "./library/Side";
  export { useLibraryKeys } from "./library/useLibraryKeys";
  export { useShelves } from "./library/useShelves";
  export { NORMAL } from "./settings/normal";
  export { config } from "./state/config";
  export { library } from "./state/library";
`);
m.startKeys();
const eq = (actual, expected, label) => assert.strictEqual(actual, expected, label);
const same = (actual, expected, label) => assert.deepStrictEqual(actual, expected, label);

const TODAY = "2026-12-25";
let nr = 0;
const one = (day, game, more) => {
  const when = new Date(2026, 11, day, 21, 50 - ++nr).toISOString();
  return { id: `n${nr}`, title: game, game_name: game, game_exe: "x.exe", created_at: when, starred: false, width: 2560, height: 1440, is_hdr: false, ...more };
};
const clip = (day, game, more) =>
  one(day, game, { recorded_at: new Date(2026, 11, day, 21, 50 - nr - 1).toISOString(), origin: "replay", reviewed_at: null, duration_ms: 60_000, fps: 60, file_size_bytes: 1000, markers: [], edit: null, moment_ms: null, thumbnail_path: null, uploads: [], ...more });
const shot = (day, game) => one(day, game, { crop: null, picture_bytes: 1, has_original: false });

beforeEach(() => {
  nr = 0;
  m.showAll();
  m.config.set(structuredClone(m.NORMAL));
  m.library.set((l) => ({
    ...l,
    clips: [clip(25, "Hades II", { starred: true }), clip(25, "Hades II"), clip(24, "Celeste")],
    screenshots: [...Array.from({ length: 9 }, () => shot(25, "Hades II")), shot(23, "Myst")],
    loaded: true,
    shotsLoaded: true,
    saves: [],
  }));
});

/** The evenings as they stand in the list, four cards in a row. */
function Evenings() {
  return m.useShelves(TODAY).shelves.map((shelf) => ({
    type: m.Evening,
    props: { shelf, name: shelf.evening, beside: "", first: false, main: false, whole: false, columns: 4, open: null },
  }));
}
/** Draws a part, looks at it and takes it off the page. */
function look(part, see) {
  const drawn = m.draw(part);
  try {
    return see(drawn);
  } finally {
    drawn.leave();
  }
}
const evenings = () => look(Evenings, (d) => d.find("header").map((h) => h.props.children[1].props.children));
/** The column at the left, by what its buttons say to somebody who does not see them. */
const side = () =>
  look(m.Library, (d) => ({
    shown: d.find("button").filter((b) => ["All", "Clips", "Screenshots"].includes(b.props.children[0]) && b.props["aria-pressed"]).map((b) => b.props.children[0]),
    nights: d.find("button").filter((b) => b.props["data-night"] && !b.props["aria-disabled"]).map((b) => b.props.title),
    games: d.find("button").filter((b) => /, (\d|none)/.test(b.props["aria-label"]) && !b.props["data-night"]).map((b) => b.props["aria-label"]),
    stops: d.find("li").map((li) => li.props.children).filter((b) => b.type === "button" && b.props.tabIndex === 0).length,
  }));
/** Presses "All", "Clips" or "Screenshots", or a game. */
const press = (words) =>
  look(m.Library, (d) => d.find("button").find((b) => b.props.children[0] === words || b.props["aria-label"]?.startsWith(`${words}, `)).props.onClick());
const says = () => look(m.Library, (d) => d.find("div").filter((e) => e.props.className === "lib-empty").map((e) => [d.find("h1", "", e.props.children), d.find("button", "", e.props.children)].flat().map((e) => [e.props.children].flat(9).filter((c) => typeof c === "string" && c.trim()).map((c) => c.trim()).join(" "))));

test("the Library shows everything, only the clips or only the screenshots", () => {
  same(evenings(), ["2 clips, 9 screenshots", "1 clip", "1 screenshot"]);
  press("Clips");
  same(evenings(), ["2 clips", "1 clip"]);
  press("Screenshots");
  same(evenings(), ["9 screenshots", "1 screenshot"]);
  eq(look(Evenings, (d) => d.find("button").length), 10, "all of them at once: no button for more");
  press("Hades II");
  same(evenings(), ["9 screenshots"], "together with a game");
  press("All");
  same(evenings(), ["2 clips, 9 screenshots"]);
  m.move({ query: "celeste" });
  same(evenings(), []);
  m.move({ game: null });
  same(evenings(), ["1 clip"]);
});

test("a clip that is being saved stands among the clips only", () => {
  m.library.set((l) => ({ ...l, saves: [{ id: "s1", kind: "replay", gameName: "Hades II", startedAtMs: Date.now(), endedAtMs: null, clipId: null, card: true }] }));
  const isThere = () => {
    let shelves;
    look(() => void ({ shelves } = m.useShelves(TODAY)), () => {});
    return shelves.some((s) => s.cells.some((c) => c.save));
  };
  eq(isThere(), true);
  press("Clips");
  eq(isThere(), true);
  press("Screenshots");
  eq(isThere(), false);
});

test("nights and games are counted for what is shown", () => {
  same(side(), {
    shown: ["All"],
    nights: ["Thursday 24 December, 1 clip", "Friday 25 December, 2 clips, 1 with a star"],
    games: ["Starred, 1 clip", "Hades II, 2 clips, 9 screenshots", "Celeste, 1 clip", "Myst, 1 screenshot"],
    stops: 1,
  });
  press("Clips");
  same(side().games, ["Starred, 1 clip", "Hades II, 2 clips", "Celeste, 1 clip"]);
  press("Starred");
  press("All");
  same(side().games, ["Starred, 1 clip", "Hades II, 2 clips", "Celeste, 1 clip"], "a star is for clips");
  press("Screenshots");
  eq(m.place.get().starred, false, "no screenshot has a star");
  same(side(), {
    shown: ["Screenshots"],
    nights: ["Wednesday 23 December, 1 screenshot", "Friday 25 December, 9 screenshots"],
    games: ["Hades II, 9 screenshots", "Myst, 1 screenshot"],
    stops: 1,
  });
  press("Myst");
  press("Clips");
  same(side().games, ["Starred, 1 clip", "Hades II, 2 clips", "Celeste, 1 clip", "Myst, none"], "the one that is chosen can be left");
  same(says(), [["No clip of Myst", "Show everything"]]);
});

test("where there is nothing to show, the page says why", () => {
  m.move({ kind: "screenshot", query: "xyz" });
  same(says(), [["No screenshot matches \"xyz\"", "Show everything"]]);
  m.move({ query: "" });
  m.library.set((l) => ({ ...l, screenshots: [], shotsLoaded: false }));
  same(says(), [], "not known yet");
  m.library.set((l) => ({ ...l, shotsLoaded: true }));
  same(says(), [["No screenshots"]]);
  const games = () => look(m.Library, (d) => d.find("h2", "Games").length);
  eq(games(), 0, "no list with nothing in it");
  m.move({ game: "Celeste" });
  eq(games(), 1, "but the game that is chosen can be left");
  m.move({ game: "Gone" });
  look(m.Library, (d) => eq(d.find("h1").length, 1, "its last screenshot has just been deleted"));
  eq(m.place.get().game, null);
  eq(look(m.Library, (d) => d.find("p", "Press Alt F1 in a game to take one.").length), 1);
  press("Clips");
  same(says(), []);
  m.library.set((l) => ({ ...l, clips: [], screenshots: [shot(25, "Myst")] }));
  same(says(), [["No clips yet"]]);
});

test("an arrow key is for the page again once the button that had the keyboard is gone", () => {
  const lists = [
    [Evenings, {}, "Show all 9"],
    [m.Side, { shelves: [], today: TODAY }, "Starred"],
  ];
  for (const [part, props, words] of lists) {
    const drawn = m.draw(part, props);
    const list = drawn.find("ul", words)[0].props;
    const buttons = Array.from({ length: 3 }, () => new HTMLElement());
    list.ref.current = { querySelectorAll: () => buttons };
    buttons[0].focus();
    list.onFocus({ currentTarget: list.ref.current, target: buttons[0] });
    drawn.again();
    const key = words === "Starred" ? "ArrowDown" : "ArrowRight";
    same([page.press(key), document.activeElement === buttons[1]], [true, true], words);
    // The browser says nothing when it takes the keyboard from a button that goes.
    document.body.focus();
    same([page.press(key), document.activeElement === document.body], [false, true], words);
    drawn.leave();
  }
});

test("Esc shows everything again", () => {
  function Keys() {
    m.useLibraryKeys(() => {});
    return null;
  }
  const keys = m.draw(Keys);
  press("Screenshots");
  eq(page.press("Escape"), true);
  eq(m.place.get().kind, "all");
  eq(page.press("Escape"), false, "there is nothing left to go back from");
  keys.leave();
});
