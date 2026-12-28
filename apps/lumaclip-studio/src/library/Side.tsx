import { memo, useMemo, useRef, useState } from "react";
import { Segmented } from "../kit/controls";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { useLibrary } from "../state/library";
import type { ClipRecord, Screenshot } from "../types";
import { playedAt } from "../utils/clips";
import { count } from "../utils/format";
import { NightMap } from "./NightMap";
import { move, usePlace, type Filter } from "./place";
import type { Shelf } from "./shelf";
import { SmallPicture } from "./SmallPicture";
import { Storage } from "./Storage";
import { bothText } from "./words";

interface Game {
  name: string;
  clips: number;
  screenshots: number;
  /** The newest clip that has a picture. */
  clip: ClipRecord | null;
  /** The newest screenshot: its picture, when no clip has one. */
  shot: Screenshot | null;
}

/** The games there are clips or screenshots of, the one played last first. */
function gamesOf(clips: readonly ClipRecord[], screenshots: readonly Screenshot[]): Game[] {
  const games = new Map<string, Game & { last: number }>();
  const gameOf = (one: ClipRecord | Screenshot) => {
    const name = one.game_name;
    const game = games.get(name) ?? { name, clips: 0, screenshots: 0, clip: null, shot: null, last: 0 };
    game.last = Math.max(game.last, playedAt(one).getTime());
    games.set(name, game);
    return game;
  };
  for (const clip of clips) {
    const game = gameOf(clip);
    game.clips++;
    if (clip.thumbnail_path) game.clip ??= clip;
  }
  for (const shot of screenshots) {
    const game = gameOf(shot);
    game.screenshots++;
    game.shot ??= shot;
  }
  return [...games.values()].sort((a, b) => b.last - a.last);
}

/** The column at the left: what is shown, the nights, the games, and how much room the clips take. */
export const Side = memo(function Side({ shelves, today }: { shelves: readonly Shelf[]; today: string }) {
  const kind = usePlace((p) => p.kind);
  const isChosen = usePlace((p) => p.game !== null);
  const isAny = useLibrary(
    (l) => (kind !== "screenshot" && l.clips.length > 0) || (kind !== "clip" && l.screenshots.length > 0)
  );
  return (
    <nav className="lib-side" aria-label="Nights and games">
      <Kinds />
      <NightMap shelves={shelves} today={today} />
      {isAny || isChosen ? <Games /> : <span className="grow" />}
      <Storage />
    </nav>
  );
});

const KINDS: { value: Filter["kind"]; label: string }[] = [
  { value: "all", label: "All" },
  { value: "clip", label: "Clips" },
  { value: "screenshot", label: "Screenshots" },
];

/** Shows only the clips, or only the screenshots. Of these none has a star. */
function Kinds() {
  const kind = usePlace((p) => p.kind);
  return (
    <Segmented
      label="Show"
      options={KINDS}
      value={kind}
      onChange={(kind) => move(kind === "screenshot" ? { kind, starred: false } : { kind })}
    />
  );
}

/** Shows only what there is of one game, or only the clips with a star. Tab stops here once. */
function Games() {
  const list = useRef<HTMLUListElement>(null);
  const [active, setActive] = useState(false);
  const clips = useLibrary((l) => l.clips);
  const screenshots = useLibrary((l) => l.screenshots);
  const only = usePlace((p) => p.game);
  const starred = usePlace((p) => p.starred);
  const kind = usePlace((p) => p.kind);
  const all = useMemo(() => gamesOf(clips, screenshots), [clips, screenshots]);
  // Counted is what the filter shows, with or without a star. But no screenshot can have one.
  // The game that is chosen stays, or it could not be left.
  const games = all
    .map((game) => ({
      ...game,
      clips: kind === "screenshot" ? 0 : game.clips,
      screenshots: kind === "clip" || starred ? 0 : game.screenshots,
    }))
    .filter((game) => game.clips + game.screenshots > 0 || game.name === only);
  const nameOf = (game: Game) => `${game.name}, ${bothText(game.clips, game.screenshots) || "none"}`;
  const stars = clips.filter((c) => c.starred).length;
  // The one that is chosen, else the first: from there the arrows go on.
  const stop = games.some((g) => g.name === only) ? only : kind === "screenshot" ? games[0]?.name : null;
  useKeys(
    (key) => {
      const by = key === "ArrowDown" ? 1 : key === "ArrowUp" ? -1 : 0;
      const buttons = [...(list.current?.querySelectorAll("button") ?? [])];
      const at = buttons.indexOf(document.activeElement as HTMLButtonElement);
      // The one that had the keyboard can be gone: then the keys are for the page again.
      if (by === 0 || at < 0) return false;
      buttons[at + by]?.focus();
      return true;
    },
    { active }
  );
  return (
    <section className="lib-games">
      <h2 className="lib-part">
        Games <span>last played first</span>
      </h2>
      <ul ref={list} onFocus={() => setActive(true)} onBlur={() => setActive(false)}>
        {kind !== "screenshot" && (
          <li>
            <button
              type="button"
              tabIndex={!stop ? 0 : -1}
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
        )}
        {games.map((game) => (
          <li key={game.name}>
            <button
              type="button"
              tabIndex={stop === game.name ? 0 : -1}
              aria-pressed={only === game.name}
              aria-label={nameOf(game)}
              title={nameOf(game)}
              onClick={() => move({ game: only === game.name ? null : game.name })}
            >
              <SmallPicture clip={game.clip} shot={game.shot} />
              <span className="cut">{game.name}</span>
              <span className="num">{game.clips + game.screenshots}</span>
            </button>
          </li>
        ))}
      </ul>
    </section>
  );
}
