// The column with the rows: which part one is looking at, and the way to a part or a row.
import { useRef, useState } from "react";
import type { SettingsPart } from "../state/view";

export function useColumn() {
  const column = useRef<HTMLDivElement>(null);
  const [current, setCurrent] = useState<SettingsPart>("recording");
  /** Where a click on a part has led: that part is the current one until one scrolls on. */
  const ledTo = useRef<number | null>(null);

  const follow = () => {
    const box = column.current;
    if (!box) return;
    if (ledTo.current !== null && Math.abs(box.scrollTop - ledTo.current) < 2) return;
    ledTo.current = null;
    // One reads a little below the top. The last parts never get up there: near the end
    // the line goes down to them.
    const left = box.scrollHeight - box.clientHeight - box.scrollTop;
    const line = box.scrollTop + Math.max(box.clientHeight / 4, box.clientHeight - left);
    const parts = Array.from(box.querySelectorAll<HTMLElement>("[data-part]"));
    const at = parts.filter((p) => p.offsetTop <= line).at(-1) ?? parts[0];
    if (at) setCurrent(at.dataset.part as SettingsPart);
  };

  const show = (part: SettingsPart, row: string | null = null) => {
    const box = column.current;
    const at = document.getElementById(row ? `row-${row}` : `set-${part}`);
    if (!box || !at) return;
    const above = row ? box.clientHeight / 3 : 16;
    // The first part begins with the sentence above it.
    box.scrollTop = part === "recording" && !row ? 0 : at.offsetTop - above;
    ledTo.current = box.scrollTop;
    setCurrent(part);
  };

  return { column, current, follow, show };
}

/** The first thing in a row that can be used. */
export const focusRow = (row: string) =>
  document
    .querySelector<HTMLElement>(
      `#row-${row} :is(.set-control, .set-below) :is(button, input):not(:disabled)`
    )
    ?.focus({ preventScroll: true });
