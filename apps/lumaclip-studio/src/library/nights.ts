// The map of the last weeks: one square for each evening, Monday to Sunday, newest week on
// top. Pure: what is drawn is worked out here.
import { count } from "../utils/format";
import { DAYS, dateOf, eveningBefore, eveningOf, MONTHS, noonOf } from "../utils/evenings";
import type { Shelf } from "./shelf";

export const WEEKS = 12;

/** What is counted: the clips, or the screenshots when only those are shown. */
export type What = "clip" | "screenshot";

export interface Night {
  evening: string;
  count: number;
  starred: number;
}

export interface Week {
  /** "Dec" where a month begins, seen from the top; else empty. */
  month: string;
  /** Monday first. Null for days that are still to come. */
  nights: (Night | null)[];
}

/** 0 for Monday to 6 for Sunday. */
const weekday = (evening: string) => (noonOf(evening).getDay() + 6) % 7;

export function weeksOf(shelves: readonly Shelf[], now: Date, what: What = "clip"): Week[] {
  const there = new Map(shelves.map((s) => [s.evening, what === "clip" ? s.clips : s.shots]));
  const tonight = eveningOf(now);
  const monday = eveningBefore(tonight, weekday(tonight));
  let month = -1;
  return Array.from({ length: WEEKS }, (_, w) => {
    const first = eveningBefore(monday, w * 7);
    // A week belongs to the month that has its Thursday, so to the one with more of it.
    const itsMonth = noonOf(eveningBefore(first, -3)).getMonth();
    const label = itsMonth === month ? "" : MONTHS[itsMonth].slice(0, 3);
    month = itsMonth;
    const nights = Array.from({ length: 7 }, (_, d) => {
      const evening = eveningBefore(first, -d);
      if (evening > tonight) return null;
      const found = there.get(evening) ?? [];
      return { evening, count: found.length, starred: found.filter((c) => c.starred).length };
    });
    return { month: label, nights };
  });
}

/** How strong the colour of a night is, 0 to 1: a few clips are told apart, many are many. */
export const strengthOf = (clips: number): number =>
  clips === 0 ? 0 : Math.min(0.8, 0.16 + Math.min(clips, 12) * 0.055);

/** "Friday 25 December, 7 clips, 2 with a star" */
export function nightName({ evening, count: n, starred }: Night, now: Date, what: What = "clip"): string {
  const day = `${DAYS[noonOf(evening).getDay()]} ${dateOf(evening, now)}`;
  if (n === 0) return `${day}, no ${what}s`;
  return `${day}, ${count(n, what)}${starred > 0 ? `, ${starred} with a star` : ""}`;
}

export type MapStep = "ArrowLeft" | "ArrowRight" | "ArrowUp" | "ArrowDown" | "Home" | "End";

/** The night an arrow key leads to: a day to the side, a week up (newer) or down. */
export function nightFrom(weeks: readonly Week[], evening: string, step: MapStep): string {
  const all = weeks.flatMap((w) => w.nights).filter((n) => n !== null);
  const ends = all.map((n) => n.evening).sort();
  const days = { ArrowLeft: 1, ArrowRight: -1, ArrowUp: -7, ArrowDown: 7 };
  const to =
    step === "Home" ? ends[ends.length - 1] : step === "End" ? ends[0] : eveningBefore(evening, days[step]);
  return ends.includes(to) ? to : evening;
}
