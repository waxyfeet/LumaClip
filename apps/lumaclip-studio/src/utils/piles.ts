// Several saves of one moment: pressing the key twice, or again a few seconds later, makes
// clips that show nearly the same. They lie on one pile.
import type { ClipRecord } from "../types";
import { ownName, playedAt } from "./clips";

/** Presses further apart than this were for different moments. */
const SAME_MOMENT_MS = 30_000;

function sameMoment(a: ClipRecord, b: ClipRecord): boolean {
  if (a.origin !== "replay" || b.origin !== "replay" || a.game_exe !== b.game_exe) return false;
  const apart = Math.abs(playedAt(a).getTime() - playedAt(b).getTime());
  // Both end where the key was pressed. At least half of the shorter one is in the other.
  const shared = Math.min(a.duration_ms, b.duration_ms, Math.max(a.duration_ms, b.duration_ms) - apart);
  return apart <= SAME_MOMENT_MS && shared * 2 >= Math.min(a.duration_ms, b.duration_ms);
}

/** The one to show for all: with a star, else with a name, else the longest. */
function best(pile: ClipRecord[]): ClipRecord {
  return (
    pile.find((c) => c.starred) ??
    pile.find((c) => ownName(c) !== null) ??
    pile.reduce((a, b) => (b.duration_ms > a.duration_ms ? b : a))
  );
}

/**
 * The clips as piles, most of them with one clip. In the order of the list, which is in
 * order of time; the clip to show stands first in its pile.
 */
export function pilesOf(clips: readonly ClipRecord[]): ClipRecord[][] {
  const piles: ClipRecord[][] = [];
  for (const clip of clips) {
    // Compared with the first of the pile only: a chain of saves is not one moment.
    const last = piles.at(-1);
    if (last && sameMoment(last[0], clip)) last.push(clip);
    else piles.push([clip]);
  }
  return piles.map((pile) => {
    const top = best(pile);
    return pile[0] === top ? pile : [top, ...pile.filter((c) => c !== top)];
  });
}
