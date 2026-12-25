// Clips by the evening they were played in. An evening lasts until six in the morning: what
// happened at one o'clock at night belongs to the day before.
import type { ClipRecord } from "../types";
import { playedAt } from "./clips";

const STARTS_AT_HOUR = 6;
/** From this hour on it is "Tonight", before it "Today". */
const TONIGHT_FROM_HOUR = 17;
const isLate = (when: Date) => when.getHours() >= TONIGHT_FROM_HOUR || when.getHours() < STARTS_AT_HOUR;

export const DAYS = "Sunday|Monday|Tuesday|Wednesday|Thursday|Friday|Saturday".split("|");
export const MONTHS =
  "January|February|March|April|May|June|July|August|September|October|November|December".split("|");

const two = (n: number) => String(n).padStart(2, "0");

/** The evening a moment belongs to, as "2026-12-25". They sort in the order of time. */
export function eveningOf(when: Date): string {
  const d = new Date(when);
  d.setHours(d.getHours() - STARTS_AT_HOUR);
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
}

/** Noon of that day: safe to count days with, also when the clocks change. */
export const noonOf = (evening: string) => new Date(`${evening}T12:00:00`);

/** The evening `days` before (or after, with a negative number) another one. */
export function eveningBefore(evening: string, days: number): string {
  const d = noonOf(evening);
  d.setDate(d.getDate() - days);
  return `${d.getFullYear()}-${two(d.getMonth() + 1)}-${two(d.getDate())}`;
}

const daysBetween = (from: string, to: string) =>
  Math.round((noonOf(to).getTime() - noonOf(from).getTime()) / 86_400_000);

/** "21:48" */
export const timeOfDay = (when: Date): string => `${two(when.getHours())}:${two(when.getMinutes())}`;

/** "25 December", with the year when it is not this one. */
export function dateOf(evening: string, now: Date): string {
  const d = noonOf(evening);
  const year = d.getFullYear() === noonOf(eveningOf(now)).getFullYear() ? "" : ` ${d.getFullYear()}`;
  return `${d.getDate()} ${MONTHS[d.getMonth()]}${year}`;
}

/** What people call it: "Tonight", "Last night", "Wednesday"; the date after a week. */
export function eveningName(evening: string, now: Date): string {
  const ago = daysBetween(evening, eveningOf(now));
  const day = DAYS[noonOf(evening).getDay()];
  if (ago === 0) return isLate(now) ? "Tonight" : "Today";
  if (ago === 1) return "Last night";
  return ago > 1 && ago < 7 ? day : `${day} ${dateOf(evening, now)}`;
}

/** What stands beside that name: "Friday 25 December", "23 December"; empty when the name has the date. */
export function besideName(evening: string, now: Date): string {
  const ago = daysBetween(evening, eveningOf(now));
  if (ago === 0 || ago === 1) return `${DAYS[noonOf(evening).getDay()]} ${dateOf(evening, now)}`;
  return ago > 1 && ago < 7 ? dateOf(evening, now) : "";
}

export interface Evening {
  /** `eveningOf` */
  key: string;
  /** In the order of the list they came from (the Library's: newest first). */
  clips: ClipRecord[];
}

/** The clips by evening, newest evening first. */
export function byEvening(clips: readonly ClipRecord[]): Evening[] {
  const found = new Map<string, ClipRecord[]>();
  for (const clip of clips) {
    const key = eveningOf(playedAt(clip));
    const there = found.get(key);
    if (there) there.push(clip);
    else found.set(key, [clip]);
  }
  return [...found].map(([key, list]) => ({ key, clips: list })).sort((a, b) => (a.key < b.key ? 1 : -1));
}

/** "tonight 21:48", "yesterday 14:00", "Wednesday 21:08", "18 October 22:14": when, inside a sentence. */
export function whenPlayed(clip: Pick<ClipRecord, "recorded_at" | "created_at">, now: Date): string {
  const at = playedAt(clip);
  const evening = eveningOf(at);
  const ago = daysBetween(evening, eveningOf(now));
  const near = [["today", "tonight"], ["yesterday", "last night"]][ago]?.[isLate(at) ? 1 : 0];
  const name = near ?? (ago > 1 && ago < 7 ? eveningName(evening, now) : dateOf(evening, now));
  return `${name} ${timeOfDay(at)}`;
}
