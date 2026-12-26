// What was not recorded of an evening, in one sentence.
import type { PlaySession } from "../types";
import { eveningOf } from "../utils/evenings";

const MINUTE = 60_000;
/** In the recorder's words. Nobody played then. */
const NOTHING_TO_RECORD = ["The game was closed", "The PC was asleep"];

/** "6 minutes", "1 hour 20 minutes" */
function spell(ms: number): string {
  const say = (n: number, what: string) => `${n} ${what}${n === 1 ? "" : "s"}`;
  const minutes = Math.round(ms / MINUTE);
  const [hours, rest] = [Math.floor(minutes / 60), minutes % 60];
  return [hours > 0 && say(hours, "hour"), rest > 0 && say(rest, "minute")].filter(Boolean).join(" ");
}

/**
 * Null when everything was recorded, as it nearly always is: that is not worth a word, and
 * neither is less than a minute. The reasons come from the recorder and stay as they are.
 */
export function whatIsMissing(evening: string, sessions: readonly PlaySession[]): string | null {
  const byReason = new Map<string, number>();
  for (const session of sessions) {
    if (eveningOf(new Date(session.started_at)) !== evening) continue;
    for (const { from, to, reason } of session.gaps) {
      if (NOTHING_TO_RECORD.includes(reason)) continue;
      const ms = Math.max(0, new Date(to).getTime() - new Date(from).getTime());
      byReason.set(reason, (byReason.get(reason) ?? 0) + ms);
    }
  }
  const missing = [...byReason.values()].reduce((sum, ms) => sum + ms, 0);
  if (missing < MINUTE) return null;
  const reasons = [...byReason].sort((a, b) => b[1] - a[1]).map(([reason]) => reason);
  const why = reasons.length > 2 ? `${reasons.slice(0, 2).join(", ")}, and more` : reasons.join(", ");
  const time = spell(missing);
  return `${time} ${/^1 \w+$/.test(time) ? "was" : "were"} not recorded: ${why}.`;
}
