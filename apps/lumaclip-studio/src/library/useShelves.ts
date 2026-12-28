import { useDeferredValue, useMemo, useRef } from "react";
import { useLibrary } from "../state/library";
import { savesToShow } from "../utils/pendingSaves";
import { usePlace, type Filter } from "./place";
import { matcher, type Findable } from "./search";
import { shelvesOf, type Shelf } from "./shelf";

/** What the shelves were made for: `query` is a step behind the field while many clips are searched. */
export interface Shown extends Filter {
  shelves: Shelf[];
}

/** The evenings with what is looked for. `today` changes with the date, for "yesterday". */
export function useShelves(today: string): Shown {
  const clips = useLibrary((l) => l.clips);
  const pending = useLibrary((l) => l.saves);
  const screenshots = useLibrary((l) => l.screenshots);
  const query = useDeferredValue(usePlace((p) => p.query)).trim();
  const game = usePlace((p) => p.game);
  const starred = usePlace((p) => p.starred);
  const kind = usePlace((p) => p.kind);
  const before = useRef<Shelf[]>([]);

  const matches = useMemo(() => matcher(query, new Date(`${today}T12:00:00`)), [query, today]);
  const shelves = useMemo(() => {
    const fits = (c: Findable) =>
      (game === null || c.game_name === game) && (!starred || c.starred) && (!matches || matches(c));
    const saves = savesToShow(pending).filter((s) => {
      const at = new Date(s.startedAtMs).toISOString();
      return fits({ title: s.gameName, game_name: s.gameName, starred: false, recorded_at: at, created_at: at });
    });
    const everything = game === null && !starred && !matches;
    const [shown, shots] = everything ? [clips, screenshots] : [clips.filter(fits), screenshots.filter(fits)];
    return (before.current =
      kind === "screenshot"
        ? shelvesOf([], [], before.current, shots)
        : shelvesOf(shown, saves, before.current, kind === "clip" ? [] : shots));
  }, [clips, pending, screenshots, game, starred, kind, matches]);
  return { shelves, query, game, starred, kind };
}
