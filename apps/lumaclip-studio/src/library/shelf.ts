// What stands where in the Library: evenings, and in each of them the cards in rows. Pure,
// so that "which card is below this one" can be answered without looking at the page.
import type { ClipRecord, Screenshot } from "../types";
import { playedAt } from "../utils/clips";
import { byEvening, eveningOf } from "../utils/evenings";
import type { PendingSave } from "../utils/pendingSaves";
import { pilesOf } from "../utils/piles";

/** One place in an evening: a save under way, or a clip with the other saves of its moment. */
export type Cell =
  | { key: string; save: PendingSave }
  | { key: string; save: null; clip: ClipRecord; below: readonly ClipRecord[] };

export type ClipCell = Extract<Cell, { save: null }>;

export interface Shelf {
  /** `eveningOf` */
  evening: string;
  cells: Cell[];
  /** All clips of it, those lower in a pile too. */
  clips: ClipRecord[];
  /** Newest first. They stand in a row of their own below the cards. */
  shots: readonly Screenshot[];
}

/** The evening that has the main button of the screen: the first one with clips. -1: none has any. */
export const mainOf = (shelves: readonly Shelf[]) => shelves.findIndex((s) => s.cells.length > 0);

const NOTHING: readonly ClipRecord[] = [];
const NO_SHOTS: readonly Screenshot[] = [];

const cellOf = (pile: ClipRecord[]): ClipCell => ({
  key: pile[0].id,
  save: null,
  clip: pile[0],
  below: pile.length > 1 ? pile.slice(1) : NOTHING,
});

const sameItems = <T>(a: readonly T[], b: readonly T[]) => a.length === b.length && a.every((one, i) => one === b[i]);

/**
 * The clips by evening, newest first, in the order they were played, and the screenshots of
 * each. An evening in which nothing changed keeps its object from `before`, so that it is
 * not drawn again.
 */
export function shelvesOf(
  clips: readonly ClipRecord[],
  saves: readonly PendingSave[],
  before: readonly Shelf[] = [],
  screenshots: readonly Screenshot[] = []
): Shelf[] {
  const at = new Map(clips.map((c) => [c, playedAt(c).getTime()]));
  const inTime = [...clips].sort((a, b) => at.get(b)! - at.get(a)!);
  const old = new Map(before.map((s) => [s.evening, s]));
  const taken = new Map(byEvening(screenshots).map((e) => [e.key, e.clips]));
  const shelfOf = (evening: string, list: ClipRecord[]): Shelf => {
    const shots = taken.get(evening) ?? NO_SHOTS;
    const same = old.get(evening);
    if (same && same.cells.every((c) => !c.save) && sameItems(same.clips, list) && sameItems(same.shots, shots)) {
      return same;
    }
    return { evening, clips: list, cells: pilesOf(list).map(cellOf), shots };
  };
  const shelves = byEvening(inTime).map(({ key, clips: list }) => shelfOf(key, list));
  for (const evening of taken.keys()) {
    if (!shelves.some((s) => s.evening === evening)) shelves.push(shelfOf(evening, []));
  }
  shelves.sort((a, b) => (a.evening < b.evening ? 1 : -1));
  // Saves are few, and the evening they belong to may have no clip yet.
  for (const save of [...saves].reverse()) {
    const evening = eveningOf(new Date(save.startedAtMs));
    const cell: Cell = { key: `save-${save.id}`, save };
    const i = shelves.findIndex((s) => s.evening === evening);
    if (i >= 0) shelves[i] = { ...shelves[i], cells: [cell, ...shelves[i].cells] };
    else shelves.unshift({ evening, clips: [], cells: [cell], shots: NO_SHOTS });
  }
  return shelves;
}

/** The clips a card stands for. */
export const clipsOf = (cell: ClipCell): ClipRecord[] => [cell.clip, ...cell.below];

/** Whether the pile that was opened with these clips is this one. */
export const isOpen = (cell: ClipCell, open: readonly string[] | null): boolean =>
  open !== null && cell.below.length > 0 && clipsOf(cell).some((c) => open.includes(c.id));

/** The head of an open pile is a place of its own: its clips stand in the row below it. */
export const headKey = (key: string) => `head-${key}`;

/** How many cards stand next to each other in a list this wide. */
export const columnsFor = (width: number): number =>
  1 + [460, 680, 960, 1400, 1800, 2240].filter((from) => width >= from).length;

const ROWS_IN_BLOCK = 4;

/** The cards of an evening in blocks of a few whole rows, which are put on the page together. */
export function blocksOf(cells: readonly Cell[], columns: number): Cell[][] {
  const size = columns * ROWS_IN_BLOCK;
  return Array.from({ length: Math.ceil(cells.length / size) }, (_, i) => cells.slice(i * size, (i + 1) * size));
}

export const blockId = (evening: string, nr: number) => `${evening}/${nr}`;

/** A row of cards as it stands on the page, by their keys. */
export interface Row {
  evening: string;
  keys: string[];
}

/** All rows from top to bottom. The clips of an open pile follow the row that it is in. */
export function rowsOf(shelves: readonly Shelf[], columns: number, open: readonly string[] | null): Row[] {
  const rows: Row[] = [];
  const cut = (evening: string, keys: string[]) => {
    for (let i = 0; i < keys.length; i += columns) rows.push({ evening, keys: keys.slice(i, i + columns) });
  };
  for (const { evening, cells } of shelves) {
    for (let i = 0; i < cells.length; i += columns) {
      const row = cells.slice(i, i + columns);
      const pile = row.find((c): c is ClipCell => !c.save && isOpen(c, open));
      cut(evening, row.map((c) => (c === pile ? headKey(c.key) : c.key)));
      if (pile) cut(evening, clipsOf(pile).map((c) => c.id));
    }
  }
  return rows;
}

export type Step = "left" | "right" | "up" | "down" | "first" | "last";

/** The card a key leads to from `key`; `key` itself at the edge. A save has no keyboard. */
export function stepFrom(rows: readonly Row[], key: string, step: Step): string | null {
  const places = rows.map((r) => r.keys.map((k) => (k.startsWith("save-") ? null : k)));
  const line = places.flat().filter((k) => k !== null);
  if (line.length === 0) return null;
  if (step === "first") return line[0];
  if (step === "last") return line[line.length - 1];
  const i = line.indexOf(key);
  if (i < 0) return line[0];
  if (step === "left") return line[Math.max(0, i - 1)];
  if (step === "right") return line[Math.min(line.length - 1, i + 1)];
  const row = places.findIndex((r) => r.includes(key));
  const column = places[row].indexOf(key);
  for (let r = row + (step === "up" ? -1 : 1); r >= 0 && r < places.length; r += step === "up" ? -1 : 1) {
    // A shorter row: its last card is the one that stands nearest.
    const cards = places[r].filter((k) => k !== null);
    const there = places[r].slice(0, column + 1).filter((k) => k !== null).at(-1) ?? cards[0];
    if (there) return there;
  }
  return key;
}

/**
 * Where the keyboard goes when its card has left: the card that came after it, else the one
 * before it. `order` is how the cards stood while it was still there.
 */
export function neighbourOf(order: readonly string[], key: string, isThere: (key: string) => boolean): string | null {
  const i = order.indexOf(key);
  if (i < 0) return null;
  return order.slice(i + 1).find(isThere) ?? order.slice(0, i).filter(isThere).at(-1) ?? null;
}
