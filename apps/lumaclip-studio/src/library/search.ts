// Finding clips by what people remember: names, games, stars and days as they say them.
import type { ClipRecord } from "../types";
import { ownName, playedAt, type Played } from "../utils/clips";
import { DAYS, eveningBefore, eveningOf, MONTHS, noonOf } from "../utils/evenings";

/** A clip, a save under way, or a screenshot. */
export type Findable = Played & Pick<ClipRecord, "title" | "game_name" | "starred">;

/** Capitals and accents do not matter: "pokemon" finds "Pokémon". */
const plain = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();

/** From so many letters on, the beginning of a day's name counts as that day. */
const SHORTEST = 3;
const begins = (whole: string, typed: string) => typed.length >= SHORTEST && whole.startsWith(typed);

interface Facts {
  /** Its own name and its game. The name LumaClip made up has a date in it, which would mislead. */
  text: string;
  evening: string;
  year: string;
  month: number;
  day: number;
  weekday: string;
}

const known = new WeakMap<Findable, Facts>();

function factsOf(clip: Findable): Facts {
  const before = known.get(clip);
  if (before) return before;
  const evening = eveningOf(playedAt(clip));
  const [year, month, day] = evening.split("-");
  const facts = {
    text: plain(`${ownName(clip) ?? ""} ${clip.game_name}`),
    evening,
    year,
    month: Number(month) - 1,
    day: Number(day),
    weekday: plain(DAYS[noonOf(evening).getDay()]),
  };
  known.set(clip, facts);
  return facts;
}

/** What a word can mean besides being part of a name. */
type Meaning = (facts: Facts, clip: Findable) => boolean;

function meaningsOf(word: string, withMonth: boolean, now: Date): Meaning[] {
  const tonight = eveningOf(now);
  const found: Meaning[] = [];
  if (begins("today", word) || begins("tonight", word)) found.push((f) => f.evening === tonight);
  if (begins("yesterday", word)) found.push((f) => f.evening === eveningBefore(tonight, 1));
  if (begins("starred", word)) found.push((_, clip) => clip.starred);
  if (DAYS.some((d) => begins(plain(d), word))) found.push((f) => begins(f.weekday, word));
  if (MONTHS.some((m) => begins(plain(m), word))) found.push((f) => begins(plain(MONTHS[f.month]), word));
  if (/^20\d\d$/.test(word)) found.push((f) => f.year === word);
  // "18 October": the number is a day only next to a month, or "2" would find every 2nd.
  const day = /^(\d{1,2})(?:st|nd|rd|th)?$/.exec(word);
  if (day && withMonth) found.push((f) => f.day === Number(day[1]));
  return found;
}

/**
 * Says for each clip whether every word of the query fits it: as a part of its name or its
 * game, or as a day it was played on. Null for an empty query.
 */
export function matcher(query: string, now: Date): ((clip: Findable) => boolean) | null {
  const words = plain(query).split(/[\s,]+/).filter(Boolean);
  if (words.length === 0) return null;
  const withMonth = words.some((w) => MONTHS.some((m) => begins(plain(m), w)));
  const tests: Meaning[] = [];
  for (let i = 0; i < words.length; i++) {
    const word = words[i];
    // "last night" is one thing, also while it is being typed.
    const next = words[i + 1];
    if (word === "last" && next && "night".startsWith(next)) {
      const evening = eveningBefore(eveningOf(now), 1);
      tests.push((f) => f.evening === evening || f.text.includes(`last ${next}`));
      i += 1;
      continue;
    }
    const meanings = meaningsOf(word, withMonth, now);
    tests.push((f, clip) => f.text.includes(word) || meanings.some((fits) => fits(f, clip)));
  }
  return (clip) => {
    const facts = factsOf(clip);
    return tests.every((fits) => fits(facts, clip));
  };
}
