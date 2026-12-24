// The line under the newest evening: which game ran when, where clips were saved, and what
// was not recorded. Pure: places are shares of a stretch, 0 to 1.
import type { PlaySession } from "../types";
import { playedAt } from "../utils/clips";
import { eveningOf } from "../utils/evenings";
import type { Shelf } from "./shelf";

const MINUTE = 60_000;
/** A break up to this long takes the room its time takes; a longer one is only named. */
export const LONGEST_BREAK_MS = 60 * MINUTE;
/** What a game left can still be saved for a while after it has closed. */
const SAVED_AFTERWARDS_MS = 5 * MINUTE;

export interface Stretch {
  id: string;
  game: string;
  startedAt: number;
  minutes: number;
  gaps: { from: number; to: number; reason: string }[];
  marks: { key: string; at: number }[];
  /** The time before it that nobody played, as minutes; 0 for the first one. */
  breakBefore: number;
}

export interface NightLine {
  stretches: Stretch[];
  startedAt: number;
  endedAt: number;
  sentence: string;
}

const time = (iso: string) => new Date(iso).getTime();
const share = (at: number, from: number, to: number) =>
  Math.min(1, Math.max(0, to > from ? (at - from) / (to - from) : 0));

/** "6 minutes", "1 hour 20 minutes", "40 seconds" */
export function spell(ms: number): string {
  const say = (n: number, what: string) => `${n} ${what}${n === 1 ? "" : "s"}`;
  if (ms < MINUTE) return say(Math.max(1, Math.round(ms / 1000)), "second");
  const minutes = Math.round(ms / MINUTE);
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  return [hours > 0 && say(hours, "hour"), (rest > 0 || hours === 0) && say(rest, "minute")]
    .filter(Boolean)
    .join(" ");
}

/** The one sentence about it. The reasons come from the recorder and stay as they are. */
export function recordedSentence(playedMs: number, gaps: readonly { ms: number; reason: string }[]): string {
  const missing = gaps.reduce((ms, g) => ms + g.ms, 0);
  if (missing < 1000) return "Everything was recorded.";
  const longest = new Map<string, number>();
  for (const g of gaps) longest.set(g.reason, (longest.get(g.reason) ?? 0) + g.ms);
  const reasons = [...longest].sort((a, b) => b[1] - a[1]).map(([reason]) => reason);
  const why = reasons.length > 2 ? `${reasons.slice(0, 2).join(", ")}, and more` : reasons.join(", ");
  const told = why ? `: ${why}` : "";
  return missing > playedMs / 2
    ? `Only ${spell(Math.max(0, playedMs - missing))} of ${spell(playedMs)} were recorded${told}.`
    : `Everything was recorded, except ${spell(missing)}${told}.`;
}

/**
 * The line for an evening; null when nothing is known about it. `runningUntil`: a game is
 * running, so the last stretch goes on until now.
 */
export function nightLineOf(
  shelf: Shelf,
  sessions: readonly PlaySession[],
  runningUntil: number | null
): NightLine | null {
  const played = sessions
    .filter((s) => eveningOf(new Date(s.started_at)) === shelf.evening)
    .map((s) => ({ session: s, from: time(s.started_at), to: time(s.ended_at) }))
    .sort((a, b) => a.from - b.from);
  const last = played.at(-1);
  if (!last) return null;
  if (runningUntil !== null) last.to = Math.max(last.to, runningUntil);

  const marks = played.map((): Stretch["marks"] => []);
  for (const cell of shelf.cells) {
    if (cell.save) continue;
    const at = playedAt(cell.clip).getTime();
    const itsGame = played.findIndex(
      (p) => p.session.game_exe === cell.clip.game_exe && at >= p.from && at <= p.to + SAVED_AFTERWARDS_MS
    );
    const i = itsGame >= 0 ? itsGame : played.findIndex((p) => at >= p.from && at <= p.to);
    if (i >= 0) marks[i].push({ key: cell.key, at: share(at, played[i].from, played[i].to) });
  }
  const missing: { ms: number; reason: string }[] = [];
  let playedMs = 0;
  const stretches = played.map(({ session, from, to }, i): Stretch => {
    playedMs += to - from;
    for (const g of session.gaps) missing.push({ ms: Math.max(0, time(g.to) - time(g.from)), reason: g.reason });
    return {
      id: session.id,
      game: session.game_name,
      startedAt: from,
      minutes: Math.max(0.5, (to - from) / MINUTE),
      gaps: session.gaps.map((g) => ({
        from: share(time(g.from), from, to),
        to: share(time(g.to), from, to),
        reason: g.reason,
      })),
      marks: marks[i],
      breakBefore: i === 0 ? 0 : Math.max(0, (from - played[i - 1].to) / MINUTE),
    };
  });
  return {
    stretches,
    startedAt: played[0].from,
    endedAt: last.to,
    sentence: recordedSentence(playedMs, missing),
  };
}
