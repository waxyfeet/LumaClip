import { memo, useMemo, useRef, useState } from "react";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { playedAt } from "../utils/clips";
import { count } from "../utils/format";
import { NightMap } from "./NightMap";
import { move, usePlace } from "./place";
import type { Shelf } from "./shelf";
import { SmallPicture } from "./SmallPicture";
import { Storage } from "./Storage";

interface Game {
  name: string;
  clips: number;
  /** The newest clip that has a picture. */
  picture: ClipRecord | null;
}

/** The games there are clips of, the one played last first. */
function gamesOf(clips: readonly ClipRecord[]): Game[] {
  const games = new Map<string, Game & { last: number }>();
  for (const clip of clips) {
    const at = playedAt(clip).getTime();
    const game = games.get(clip.game_name) ?? { name: clip.game_name, clips: 0, picture: null, last: 0 };
    game.clips++;
    game.last = Math.max(game.last, at);
    if (!game.picture && clip.thumbnail_path) game.picture = clip;
    games.set(clip.game_name, game);
  }
  return [...games.values()].sort((a, b) => b.last - a.last);
}

/** The column at the left: the nights, the games, and how much room the clips take. */
export const Side = memo(function Side({ shelves, today }: { shelves: readonly Shelf[]; today: string }) {
  const isEmpty = useLibrary((l) => l.clips.length === 0);
  return (
    <nav className="lib-side" aria-label="Nights and games">
      <NightMap shelves={shelves} today={today} />
      {isEmpty ? <span className="grow" /> : <Games />}
      <Storage />
    </nav>
  );
});

/** Shows only the clips of one game, or only those with a star. Tab stops here once. */
function Games() {
  const list = useRef<HTMLUListElement>(null);
  const [active, setActive] = useState(false);
  const clips = useLibrary((l) => l.clips);
  const only = usePlace((p) => p.game);
  const starred = usePlace((p) => p.starred);
  const games = useMemo(() => gamesOf(clips), [clips]);
  const stars = clips.filter((c) => c.starred).length;
  // The one that is chosen, else the first: from there the arrows go on.
  const stop = games.some((g) => g.name === only) ? only : null;
  useKeys(
    (key) => {
      const by = key === "ArrowDown" ? 1 : key === "ArrowUp" ? -1 : 0;
      const buttons = [...(list.current?.querySelectorAll("button") ?? [])];
      const next = buttons[buttons.indexOf(document.activeElement as HTMLButtonElement) + by];
      if (by !== 0) next?.focus();
      return by !== 0;
    },
    { active }
  );
  return (
    <section className="lib-games">
      <h2 className="lib-part">
        Games <span>last played first</span>
      </h2>
      <ul ref={list} onFocus={() => setActive(true)} onBlur={() => setActive(false)}>
        <li>
          <button
            type="button"
            tabIndex={stop === null ? 0 : -1}
            aria-pressed={starred}
            aria-label={`Starred, ${count(stars, "clip")}`}
            onClick={() => move({ starred: !starred })}
          >
            <span className="lib-small">
              <Icon name="star" size={16} solid />
            </span>
            <span className="cut">Starred</span>
            <span className="num">{stars}</span>
          </button>
        </li>
        {games.map((game) => (
          <li key={game.name}>
            <button
              type="button"
              tabIndex={stop === game.name ? 0 : -1}
              aria-pressed={only === game.name}
              aria-label={`${game.name}, ${count(game.clips, "clip")}`}
              title={game.name}
              onClick={() => move({ game: only === game.name ? null : game.name })}
            >
              <SmallPicture clip={game.picture} />
              <span className="cut">{game.name}</span>
              <span className="num">{game.clips}</span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
