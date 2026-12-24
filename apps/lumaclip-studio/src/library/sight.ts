// What is in sight of the list of evenings, and what is near enough to be put on the page.
import { useLayoutEffect, useState, type RefObject } from "react";
import { blocks, inSight, memory } from "./place";
import { columnsFor } from "./shelf";

/** So far above and below what is seen (in heights of the list) the cards are there already. */
const NEAR = 1.2;

let list: HTMLElement | null = null;

/** After everything that moves the list: scrolling, a jump, other clips, another size. */
export function look() {
  if (!list) return;
  memory.scroll = list.scrollTop;
  const { top, bottom, height } = list.getBoundingClientRect();
  const near = height * NEAR;
  const seen: string[] = [];
  const come: string[] = [];
  for (const section of list.querySelectorAll<HTMLElement>("[data-evening]")) {
    const box = section.getBoundingClientRect();
    if (box.bottom < top - near) continue;
    if (box.top > bottom + near) break;
    if (box.bottom > top && box.top < bottom) seen.push(section.dataset.evening!);
    for (const block of section.querySelectorAll<HTMLElement>(".is-far")) {
      const at = block.getBoundingClientRect();
      if (at.bottom > top - near && at.top < bottom + near) come.push(block.dataset.block!);
    }
  }
  if (come.length > 0) blocks.set(new Set([...blocks.get(), ...come]));
  const before = inSight.get();
  if (seen.length !== before.size || seen.some((e) => !before.has(e))) inSight.set(new Set(seen));
}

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
        look();
      });
    };
    element.addEventListener("scroll", scrolled, { passive: true });
    return () => {
      watch.disconnect();
      cancelAnimationFrame(waiting);
      element.removeEventListener("scroll", scrolled);
      list = null;
    };
  }, [ref]);
  return grid;
}
