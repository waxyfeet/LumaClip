// What is in sight of the list of evenings, and what is near enough to be put on the page.
import { useLayoutEffect, useState, type RefObject } from "react";
import { blocks, inSight, memory, place } from "./place";
import { columnsFor } from "./shelf";

/** So far above and below what is seen (in heights of the list) the cards are there already. */
const NEAR = 1.2;
/** And from here on they are taken off the page again: a long Library stays as light as a short one. */
const FAR = 4;

let list: HTMLElement | null = null;

/** The card with the keyboard and an open pile stay on the page, wherever they are. */
function kept(): Set<string> {
  const { current, pile } = place.get();
  return new Set([current, pile?.[0]].flatMap((key) => (key && memory.blocks.get(key)) || []));
}

/** After everything that moves the list: scrolling, a jump, other clips, another size. */
export function look() {
  if (!list) return;
  const { top, bottom, height } = list.getBoundingClientRect();
  const isWithin = (e: Element, screens: number) => {
    const box = e.getBoundingClientRect();
    return box.bottom > top - screens * height && box.top < bottom + screens * height;
  };
  const before = blocks.get();
  const now = new Set(before);
  const seen = new Set<string>();
  const stay = kept();
  for (const block of list.querySelectorAll<HTMLElement>(".lib-grid:not(.is-far)")) {
    const id = block.dataset.block!;
    if (!isWithin(block, FAR) && !stay.has(id)) now.delete(id);
  }
  for (const section of list.querySelectorAll<HTMLElement>("[data-evening]")) {
    if (!isWithin(section, NEAR)) continue;
    if (isWithin(section, 0)) seen.add(section.dataset.evening!);
    for (const block of section.querySelectorAll<HTMLElement>(".is-far")) {
      if (isWithin(block, NEAR)) now.add(block.dataset.block!);
    }
  }
  if (!isSame(now, before)) blocks.set(now);
  if (!isSame(seen, inSight.get())) inSight.set(seen);
}

const isSame = (a: ReadonlySet<string>, b: ReadonlySet<string>) =>
  a.size === b.size && [...a].every((x) => b.has(x));

/** How the cards stand, from the width of the list. The heights are for the style sheet. */
export interface Grid {
  columns: number;
  frame: number;
}

export const CARD_GAP = 18;

/** Watches the list while it is on screen. Null only before it has been measured. */
export function useGrid(ref: RefObject<HTMLElement | null>): Grid | null {
  const [grid, setGrid] = useState<Grid | null>(null);
  useLayoutEffect(() => {
    const element = ref.current;
    if (!element) return;
    list = element;
    const measure = () => {
      const { paddingLeft, paddingRight } = getComputedStyle(element);
      const width = element.clientWidth - parseFloat(paddingLeft) - parseFloat(paddingRight);
      const columns = columnsFor(width);
      const frame = Math.round((((width - (columns - 1) * CARD_GAP) / columns) * 9) / 16);
      setGrid((now) => (now?.columns === columns && now.frame === frame ? now : { columns, frame }));
      look();
    };
    measure();
    const watch = new ResizeObserver(measure);
    watch.observe(element);
    let waiting = 0;
    const scrolled = () => {
      waiting ||= requestAnimationFrame(() => {
        waiting = 0;
        memory.scroll = element.scrollTop;
        look();
      });
    };
    element.addEventListener("scroll", scrolled, { passive: true });
    return () => {
      watch.disconnect();
      cancelAnimationFrame(waiting);
      element.removeEventListener("scroll", scrolled);
      list = null;
      // Coming back begins with these, and everything is as tall as it was.
      blocks.set(kept());
    };
  }, [ref]);
  return grid;
}
