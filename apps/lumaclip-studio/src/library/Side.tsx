import { memo, useMemo } from "react";
import { Icon } from "../kit/icons";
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
  const clips = useLibrary((l) => l.clips);
  const only = usePlace((p) => p.game);
  const starred = usePlace((p) => p.starred);
  const games = useMemo(() => gamesOf(clips), [clips]);
  const stars = clips.filter((c) => c.starred).length;
  return (
    <nav className="lib-side" aria-label="Nights and games">
      <NightMap shelves={shelves} today={today} />
      <section className="lib-games">
        <h2 className="lib-part">
          Games <span>last played first</span>
        </h2>
        <ul>
          <li>
            <button
              type="button"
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
      <Storage />
    </nav>
  );
});
