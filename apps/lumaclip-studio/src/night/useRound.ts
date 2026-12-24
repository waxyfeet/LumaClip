// One round through an evening: which clip is on, what was decided, and how it ends.
import { useEffect, useMemo, useRef, useState } from "react";
import { markClipsReviewed } from "../api";
import { library, patchClips, removeClips, rename, star, useLibrary } from "../state/library";
import { sentence, toast } from "../state/toasts";
import { openLibrary } from "../state/view";
import type { ClipRecord } from "../types";
import {
  decide,
  gotName,
  looked,
  markOf,
  newRound,
  takeBack,
  takeEvening,
  tally,
  type Mark,
} from "./round";

/** Long enough to read the one word that says what was done, before the next clip comes. */
const HOLD_MS = 260;

/** Tells the program which clips were looked at. The next round starts after them. */
async function remember(ids: string[]) {
  if (ids.length === 0) return;
  patchClips(ids, { reviewed_at: new Date().toISOString() });
  try {
    await markClipsReviewed(ids);
  } catch (e) {
    const what = `LumaClip will ask about these clips again: ${sentence(e)}`;
    toast(what, { bad: true, key: "reviewed" });
  }
}

export function useRound(evening: string) {
  const [taken] = useState(() => {
    const { clips, offline } = library.get();
    return takeEvening(clips, evening, offline.clips);
  });
  const all = useLibrary((l) => l.clips);
  const clips = useMemo(() => {
    const now = new Map(all.map((c) => [c.id, c]));
    return taken.ids.flatMap((id) => now.get(id) ?? []);
  }, [all, taken]);

  const [round, setRound] = useState(() => newRound(taken.reviewed));
  const [id, setId] = useState(taken.first);
  const [ended, setEnded] = useState(false);
  const [said, setSaid] = useState<Mark | "name" | null>(null);
  const [leaving, setLeaving] = useState(false);
  /** Looked at and passed on to the program already. */
  const told = useRef(new Set<string>());

  // A clip may leave the Library meanwhile: then the one that takes its place is on.
  const place = useRef(0);
  const found = clips.findIndex((c) => c.id === id);
  if (found >= 0) place.current = found;
  const at = found >= 0 ? found : Math.min(place.current, clips.length - 1);
  const clip = clips[at] as ClipRecord | undefined;

  /** One on the pile is only told at the end: until then nothing has happened to it. */
  const pass = (list: readonly ClipRecord[], now = round, pileToo = false) => {
    const ids = list
      .map((c) => c.id)
      .filter((i) => now.seen.has(i) && !told.current.has(i) && (pileToo || !now.pile.has(i)));
    for (const i of ids) told.current.add(i);
    return remember(ids);
  };

  const show = (to: number, now = round) => {
    if (clip) void pass([clip], now);
    if (to >= clips.length) setEnded(true);
    else {
      setId(clips[Math.max(0, to)].id);
      setEnded(false);
    }
  };

  const act = (mark: Mark, how: Mark | "name" = mark) => {
    // What was decided is still being said: the next clip has not been seen yet.
    if (!clip || said !== null || ended) return;
    const { round: next, star: starred } = decide(round, clip, mark);
    setRound(next);
    if (starred !== null) void star([clip.id], starred);
    setSaid(how);
  };

  const goOn = useRef(() => {});
  goOn.current = () => show(at + 1);
  useEffect(() => {
    if (said === null) return;
    const timer = window.setTimeout(() => {
      setSaid(null);
      goOn.current();
    }, HOLD_MS);
    return () => window.clearTimeout(timer);
  }, [said]);

  return {
    taken,
    clips,
    clip,
    at,
    round,
    ended,
    /** What was just decided, for a moment; "name": kept by giving it a name. */
    said,
    leaving,
    sum: useMemo(() => tally(round, clips), [round, clips]),
    markOf: (c: ClipRecord) => markOf(round, c),
    act,
    /** Goes on without deciding: this one counts as looked at. */
    skip: () => {
      if (!clip || said !== null) return;
      const next = looked(round, clip.id);
      setRound(next);
      show(at + 1, next);
    },
    back: () => {
      if (said === null && at > 0) show(at - 1);
    },
    /** To a clip of the strip. */
    goTo: (c: ClipRecord) => {
      if (said === null) show(clips.indexOf(c));
    },
    /** From the end back to the clips, where one was. */
    reopen: () => setEnded(false),
    reachedMoment: (c: ClipRecord) => setRound((r) => looked(r, c.id)),
    name: (c: ClipRecord, text: string) => {
      setRound((r) => gotName(r, c.id, text.trim() !== ""));
      void rename(c, text);
    },
    takeBack: (ids: readonly string[]) => setRound((r) => takeBack(r, ids)),
    /** "Stop here": to the end when there is something to decide about there. */
    stop: () => {
      if (round.pile.size > 0) return setEnded(true);
      void pass(clips);
      openLibrary();
    },
    finish: async () => {
      if (leaving) return;
      setLeaving(true);
      const pile = clips.filter((c) => round.pile.has(c.id)).map((c) => c.id);
      // First what was looked at: a clip that comes back with Undo has been looked at, too.
      await pass(clips, round, true);
      await removeClips(pile);
      openLibrary();
    },
  };
}

export type RoundNow = ReturnType<typeof useRound>;
