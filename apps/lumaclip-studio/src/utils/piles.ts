// Several saves of one moment: pressing the key twice, or again a few seconds later, makes
// clips that show nearly the same. They lie on one pile.
import type { ClipRecord } from "../types";
import { ownName, playedAt } from "./clips";

/** Presses further apart than this were for different moments. */
const SAME_MOMENT_MS = 30_000;

/** The recorder never puts two formats into one file: such clips have no picture in common. */
const sameFormat = (a: ClipRecord, b: ClipRecord) =>
  a.width === b.width && a.height === b.height && a.fps === b.fps && a.codec === b.codec && a.is_hdr === b.is_hdr;

/** Replays of version 1 began with a whole piece of footage, 3 seconds long: their lengths differ by up to that. */
const PIECE_MS = 3500;
const CUT_IN_VERSION_1 = /_trim_[0-9a-f]{8}\.mp4$/i;

/**
 * Version 1 did not write down where a clip came from, so the parts of a recording and what
 * its editor cut out read as replays, too. Real ones are told by their length: that of the
 * setting, or back to where the recorder had started. The later one is then as long as the
 * one before it, or longer by the time between them.
 */
function wereReplays(later: ClipRecord, earlier: ClipRecord, apart: number): boolean {
  if (later.recorded_at !== null && earlier.recorded_at !== null) return true;
  const longer = later.duration_ms - earlier.duration_ms;
  const cut = [later, earlier].some((c) => CUT_IN_VERSION_1.test(c.file_path));
  return !cut && longer > -PIECE_MS && longer < apart + PIECE_MS;
}

function sameMoment(a: ClipRecord, b: ClipRecord): boolean {
  if (a.origin !== "replay" || b.origin !== "replay" || a.game_exe !== b.game_exe || !sameFormat(a, b)) return false;
  const [later, earlier] = playedAt(a) >= playedAt(b) ? [a, b] : [b, a];
  const apart = playedAt(later).getTime() - playedAt(earlier).getTime();
  if (apart > SAME_MOMENT_MS || !wereReplays(later, earlier, apart)) return false;
  // Both end where the key was pressed. At least half of the shorter one is in the other.
  const shared = Math.min(a.duration_ms, b.duration_ms, Math.max(a.duration_ms, b.duration_ms) - apart);
  return shared * 2 >= Math.min(a.duration_ms, b.duration_ms);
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
