// Where the user is in the Library: what is looked for, picked and open, which card has the
// keyboard, how far it is scrolled. The screen is taken down while a clip is open; this
// stays, and with it everything comes back as it was.
import { flushSync } from "react-dom";
import { createStore, useStore } from "../state/store";
import {
  blockId,
  blocksOf,
  clipsOf,
  headKey,
  isOpen,
  neighbourOf,
  rowsOf,
  stepFrom,
  type ClipCell,
  type Row,
  type Shelf,
  type Step,
} from "./shelf";

/** What is looked for. */
export interface Filter {
  query: string;
  /** Only this game. */
  game: string | null;
  /** Only clips with a star. */
  starred: boolean;
  /** Only clips, or only screenshots. */
  kind: "all" | "clip" | "screenshot";
}

export interface Place extends Filter {
  /** Ids of the clips that are selected. */
  picked: ReadonlySet<string>;
  /** The clips of the pile that is open. */
  pile: readonly string[] | null;
  /** Evenings whose screenshots are all shown, and not only one row of them. */
  allShots: ReadonlySet<string>;
  /** The card with the keyboard: Tab comes into the grid there. */
  current: string | null;
  /** The menu that is open and its card; `at`: where the right mouse button was pressed. */
  menu: { key: string; what: "copy" | "more"; at?: { x: number; y: number } } | null;
  /** The card whose name is being changed. */
  naming: string | null;
  /** Ids of clips open in the Stitch dialog; null when closed. */
  stitchIds: readonly string[] | null;
}

/** The key of the menu of the selection bar, next to those of the cards. */
export const BAR = "bar";

const NONE: ReadonlySet<string> = new Set();
const EVERYTHING: Filter = { query: "", game: null, starred: false, kind: "all" };

export const place = createStore<Place>({
  ...EVERYTHING,
  picked: NONE,
  pile: null,
  allShots: NONE,
  current: null,
  menu: null,
  naming: null,
  stitchIds: null,
});

export const usePlace = <S>(select: (p: Place) => S): S => useStore(place, select);
export const move = (part: Partial<Place>) => place.set((now) => ({ ...now, ...part }));

/** What nothing is drawn from. */
export const memory = {
  scroll: 0,
  /** The cards as they stand on the page. */
  rows: [] as Row[],
  /** The clips behind each card, for selecting. */
  clips: new Map<string, string[]>(),
  /** The block of cards each card is in. */
  blocks: new Map<string, string>(),
  /** The screenshot that was open last: coming back from it, the keyboard goes on there. */
  shot: null as string | null,
  /** Where a selection with Shift begins. */
  pickedFrom: null as string | null,
  /** How everything stood before something was looked for; `then`: the keyboard's card after that. */
  before: null as { scroll: number; current: string | null; then: string | null } | null,
};

/** Blocks of cards that are on the page; the others only keep their room. */
export const blocks = createStore<ReadonlySet<string>>(new Set());
/** Evenings that are in sight right now. */
export const inSight = createStore<ReadonlySet<string>>(new Set());

export const isFiltered = ({ query, game, starred, kind }: Filter) =>
  query.trim() !== "" || game !== null || starred || kind !== "all";
export const showAll = () => move(EVERYTHING);

export const cardOf = (key: string) => document.querySelector<HTMLElement>(`[data-card="${CSS.escape(key)}"]`);
/** Nothing has the keyboard: what had it left the page, or the user clicked beside the cards. */
export const nothingHasKeyboard = () => {
  const at = document.activeElement;
  return !at || at === document.body || at.matches(".lib-list");
};
/** The card the keyboard is in, or one of its buttons. */
export const focusedCard = (): string | null =>
  document.activeElement?.closest<HTMLElement>("[data-card]")?.dataset.card ?? null;

/** Puts a card on the page, wherever it is, and gives its element. */
function fetchCard(key: string): HTMLElement | null {
  const block = memory.blocks.get(key);
  flushSync(() => {
    if (block && !blocks.get().has(block)) blocks.set(new Set(blocks.get()).add(block));
    move({ current: key });
  });
  return cardOf(key);
}

/** Gives a card the keyboard and leaves the page as it stands. */
export const giveKeyboard = (key: string) =>
  fetchCard(key)?.querySelector<HTMLElement>("[data-open]")?.focus({ preventScroll: true });

/** Gives a card the keyboard and brings it into sight. */
export function goTo(key: string | null, scroll: ScrollLogicalPosition = "nearest") {
  if (!key) return;
  giveKeyboard(key);
  cardOf(key)?.scrollIntoView({ block: scroll });
}

/** Brings a card into sight. It gets the keyboard only when that is at the cards or nowhere. */
export function showCard(key: string) {
  if (nothingHasKeyboard() || focusedCard()) goTo(key, "center");
  else fetchCard(key)?.scrollIntoView({ block: "center" });
}

/**
 * An arrow key: from the card with the keyboard, else from the one that had it last. Where
 * there are only screenshots it leads to them, and their own arrow keys go on from there.
 */
export function step(to: Step) {
  const key = stepFrom(memory.rows, focusedCard() ?? place.get().current ?? "", to);
  if (key) return goTo(key);
  const shots = document.querySelectorAll<HTMLElement>("[data-shot]");
  shots[to === "last" ? shots.length - 1 : 0]?.focus();
}

/** From the screenshots of an evening: up to its last cards, or down to those of the next one. */
export function leaveShots(evening: string, down: boolean, column: number) {
  const row = down
    ? memory.rows.find((r) => r.evening < evening)
    : memory.rows.filter((r) => r.evening >= evening).at(-1);
  goTo(row?.keys.filter((k) => !k.startsWith("save-")).slice(0, column + 1).at(-1) ?? null);
}

/** The evening comes to the top; Tab and the arrows go on at its first card. */
export function goToEvening(evening: string) {
  document.querySelector(`[data-evening="${evening}"]`)?.scrollIntoView({ block: "start" });
  const first = memory.rows.find((r) => r.evening === evening)?.keys.find((k) => !k.startsWith("save-"));
  if (first) move({ current: first });
}

export const closePile = () => {
  const { pile } = place.get();
  if (!pile) return;
  const head = memory.rows.flatMap((r) => r.keys).find((k) => k.startsWith("head-"));
  const back = head?.slice("head-".length) ?? null;
  const inIt = [head, ...pile].includes(focusedCard() ?? "");
  flushSync(() => move({ pile: null, current: back }));
  if (inIt || nothingHasKeyboard()) goTo(back);
};

export function openPile(cell: ClipCell) {
  const ids = clipsOf(cell).map((c) => c.id);
  flushSync(() => move({ pile: ids }));
  goTo(ids[0]);
}

// --- Selecting ---

export const pick = (ids: Iterable<string>) => move({ picked: new Set(ids) });
export const pickNone = () => {
  memory.pickedFrom = null;
  flushSync(() => move({ picked: NONE }));
  // The bar has gone, and the button that had the keyboard with it.
  const { current } = place.get();
  if (current && nothingHasKeyboard()) giveKeyboard(current);
};

const behind = (key: string) => memory.clips.get(key) ?? [];

/** Selects a card, or takes it out again: all saves of its moment when it is a closed pile. */
export function togglePicked(key: string) {
  const { picked } = place.get();
  const ids = behind(key);
  const next = new Set(picked);
  if (ids.some((id) => picked.has(id))) for (const id of ids) next.delete(id);
  else for (const id of ids) next.add(id);
  memory.pickedFrom = key;
  flushSync(() => move({ picked: next, current: key }));
  // The bar takes its room from the list: the card stays in sight.
  if (picked.size === 0) cardOf(key)?.scrollIntoView({ block: "nearest" });
}

/** Selects everything from the last card that was clicked up to this one. */
export function pickUpTo(key: string) {
  const line = memory.rows.flatMap((r) => r.keys);
  const from = line.indexOf(memory.pickedFrom ?? place.get().current ?? key);
  const to = line.indexOf(key);
  const range = from < 0 ? [key] : line.slice(Math.min(from, to), Math.max(from, to) + 1);
  move({ picked: new Set([...place.get().picked, ...range.flatMap(behind)]), current: key });
}

export const pickAll = () => pick([...memory.clips.values()].flat());

/**
 * The cards stand differently now: clips came, went or were filtered. The selection keeps
 * what is still shown, and the keyboard goes on next to a card that has left.
 */
export function settle(shelves: readonly Shelf[], columns: number) {
  const { pile, current, picked } = place.get();
  const before = memory.rows.flatMap((r) => r.keys);
  memory.rows = rowsOf(shelves, columns, pile);
  memory.clips = new Map();
  memory.blocks = new Map();
  for (const { evening, cells } of shelves) {
    blocksOf(cells, columns).forEach((block, i) => {
      for (const cell of block) {
        if (cell.save) continue;
        const open = isOpen(cell, pile);
        const ids = clipsOf(cell).map((c) => c.id);
        for (const key of open ? [headKey(cell.key), ...ids] : [cell.key]) memory.blocks.set(key, blockId(evening, i));
        if (open) for (const id of ids) memory.clips.set(id, [id]);
        else memory.clips.set(cell.key, ids);
      }
    });
  }
  // Of its saves only one is left, or none is shown: there is nothing open any more.
  if (pile && !shelves.some((s) => s.cells.some((c) => !c.save && isOpen(c, pile)))) move({ pile: null });
  const shown = new Set(shelves.flatMap((s) => s.clips.map((c) => c.id)));
  const still = [...picked].filter((id) => shown.has(id));
  if (still.length < picked.size) pick(still);

  if (!current || memory.blocks.has(current)) return;
  // A clip that joined a pile is found at the pile.
  const pileOf = [...memory.clips].find(([, ids]) => ids.includes(current))?.[0];
  const next = pileOf ?? neighbourOf(before, current, (key) => memory.blocks.has(key));
  move({ current: next });
  // Its card had the keyboard. (React is still at work here, so that comes right after.)
  if (next && nothingHasKeyboard()) queueMicrotask(() => goTo(next));
}
