// "Go through the night": which clips of an evening there are to go through, what was
// decided about each, and what that comes to.
import type { ClipRecord, OfflineState } from "../types";
import { momentOf } from "../utils/clips";
import { byEvening, eveningName } from "../utils/evenings";
import { count, formatBytes } from "../utils/format";
import { placesText, summarizeOfflineClips } from "../utils/offline";
import { pilesOf } from "../utils/piles";

/** What becomes of a clip. */
export type Mark = "star" | "keep" | "bin";

/** Enough to see how a moment comes about. */
const LEAD_MS = 8000;

/** Where a clip starts to play. */
export const startOf = (clip: Parameters<typeof momentOf>[0]): number =>
  Math.max(0, momentOf(clip) - LEAD_MS);

/** The clips to go through. Taken once: what is saved meanwhile does not push in. */
export interface Taken {
  /** Oldest first. */
  ids: string[];
  /** The first that nobody has looked at yet; else the first of all. */
  first: string | null;
  /** Looked at before today's round. */
  reviewed: ReadonlySet<string>;
  /** Further saves of the moment that the clip before them shows. */
  again: ReadonlySet<string>;
  /** Clips that cannot be reached now, in words; null when there are none. */
  leftOut: string | null;
}

export function takeEvening(
  library: readonly ClipRecord[],
  evening: string,
  unreachable: OfflineState["clips"]
): Taken {
  const all = byEvening(library).find((e) => e.key === evening)?.clips ?? [];
  const away = summarizeOfflineClips(all, unreachable);
  const clips = all.filter((c) => !away.ids.includes(c.id));
  // The Library's list has the newest first, so the last of a pile was saved first.
  const again = pilesOf(clips).flatMap((pile) => {
    const saved = clips.filter((c) => pile.includes(c));
    return saved.slice(0, -1).map((c) => c.id);
  });
  clips.reverse();
  return {
    ids: clips.map((c) => c.id),
    first: (clips.find((c) => !c.reviewed_at) ?? clips[0])?.id ?? null,
    reviewed: new Set(clips.filter((c) => c.reviewed_at).map((c) => c.id)),
    again: new Set(again),
    leftOut: away.ids.length === 0 ? null : leftOutText(away),
  };
}

function leftOutText({ ids, drives, folders }: ReturnType<typeof summarizeOfflineClips>): string {
  const what = `${count(ids.length, "clip")} of this evening ${ids.length === 1 ? "is" : "are"} left out`;
  if (folders.length === 0) {
    return `${what}: ${placesText(drives, "drives")} ${drives.length === 1 ? "is" : "are"} not connected.`;
  }
  if (drives.length > 0) return `${what}: a drive is not connected, and a folder was not found.`;
  return `${what}: ${folders.length === 1 ? "the folder was" : "the folders were"} not found.`;
}

export interface Round {
  /** To be deleted at the end. */
  pile: ReadonlySet<string>;
  /** Decided about, now or in an earlier round. */
  decided: ReadonlySet<string>;
  /** Looked at: decided about, gone past, or played up to the moment. */
  seen: ReadonlySet<string>;
  /** Got the star in this round. */
  starred: ReadonlySet<string>;
  /** Got a name in this round. */
  named: ReadonlySet<string>;
}

export const newRound = (reviewed: ReadonlySet<string>): Round => ({
  pile: new Set(),
  decided: reviewed,
  seen: new Set(),
  starred: new Set(),
  named: new Set(),
});

const having = (set: ReadonlySet<string>, id: string) => (set.has(id) ? set : new Set([...set, id]));
const without = (set: ReadonlySet<string>, id: string) =>
  set.has(id) ? new Set([...set].filter((i) => i !== id)) : set;

export const looked = (round: Round, id: string): Round => ({ ...round, seen: having(round.seen, id) });
/** Got a name, or lost the one it had (`named` false). */
export const gotName = (round: Round, id: string, named = true): Round => ({
  ...round,
  named: (named ? having : without)(round.named, id),
});
/** Off the pile again: what else was decided about them stays. */
export const takeBack = (round: Round, ids: readonly string[]): Round => ({
  ...round,
  pile: ids.reduce(without, round.pile),
});

type Starrable = Pick<ClipRecord, "id" | "starred">;

/**
 * The round after a decision, and what has to happen to the clip's star (null: nothing).
 * "Keep" takes a star back that was given in this round, for whoever thinks again; one
 * from before stays, as does the star of a clip on the pile: it may come back.
 */
export function decide(round: Round, clip: Starrable, mark: Mark): { round: Round; star: boolean | null } {
  const { id } = clip;
  const next = looked({ ...round, decided: having(round.decided, id), pile: without(round.pile, id) }, id);
  if (mark === "bin") return { round: { ...next, pile: having(next.pile, id) }, star: null };
  if (mark === "star") {
    return clip.starred
      ? { round: next, star: null }
      : { round: { ...next, starred: having(next.starred, id) }, star: true };
  }
  const takeStar = clip.starred && round.starred.has(id);
  return { round: { ...next, starred: without(next.starred, id) }, star: takeStar ? false : null };
}

/** What becomes of a clip as things stand; null: nothing was decided. */
export function markOf(round: Round, clip: Starrable): Mark | null {
  if (round.pile.has(clip.id)) return "bin";
  if (clip.starred) return "star";
  return round.decided.has(clip.id) ? "keep" : null;
}

export interface Tally {
  starred: number;
  kept: number;
  named: number;
  /** Not looked at. They stay, and are asked about the next time. */
  open: number;
  pile: ClipRecord[];
  pileBytes: number;
}

/** What it comes to. Every clip counts once: starred, kept, on the pile, or open. */
export function tally(round: Round, clips: readonly ClipRecord[]): Tally {
  const sum: Tally = { starred: 0, kept: 0, named: 0, open: 0, pile: [], pileBytes: 0 };
  for (const clip of clips) {
    const mark = markOf(round, clip);
    if (mark === "bin") {
      sum.pile.push(clip);
      sum.pileBytes += clip.file_size_bytes;
      continue;
    }
    if (mark === "star") sum.starred += 1;
    else if (mark === "keep" || round.seen.has(clip.id)) sum.kept += 1;
    else sum.open += 1;
    if (round.named.has(clip.id)) sum.named += 1;
  }
  return sum;
}

/** "2 starred, 3 kept, 1 to delete"; empty while there is nothing to tell. */
export function soFar({ starred, kept, pile }: Pick<Tally, "starred" | "kept" | "pile">): string {
  const parts = [
    starred > 0 && `${starred} starred`,
    kept > 0 && `${kept} kept`,
    pile.length > 0 && `${pile.length} to delete`,
  ];
  return parts.filter(Boolean).join(", ");
}

/** "3 clips to delete, 1.20 GB" */
export const pileText = (clips: number, bytes: number): string =>
  `${count(clips, "clip")} to delete, ${formatBytes(bytes)}`;

/**
 * What becomes of them. Some drives have no Recycle Bin, or none that takes all of them; the
 * program says so when it deletes.
 */
export const afterText = (clips: number): string =>
  clips === 1
    ? "You can bring it back for 10 seconds. Then it goes to the Recycle Bin, if its drive has one that is large enough."
    : "You can bring them back for 10 seconds. Then they go to the Recycle Bin, if their drive has one that is large enough.";

/** The evening inside a sentence: "tonight", "last night", "Wednesday". */
export function eveningInWords(evening: string, now: Date): string {
  const name = eveningName(evening, now);
  return /^(Tonight|Today|Last night)$/.test(name) ? name.toLowerCase() : name;
}
