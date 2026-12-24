import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { setLibraryVisible } from "../api";
import { JobsButton, LampButton, SaveButton, SettingsButton } from "../kit/TopBar";
import { library, readUnsaved, refreshOnReturn, useLibrary } from "../state/library";
import { besideName, eveningName, eveningOf } from "../utils/evenings";
import { Bar } from "./Bar";
import { NoClips, NoMatch, Reading } from "./Empty";
import { Evening } from "./Evening";
import { Find } from "./Find";
import { KeysDialog } from "./KeysDialog";
import { Lines } from "./Lines";
import { giveKeyboard, memory, move, place, settle, usePlace } from "./place";
import { watchPreview } from "./preview";
import { CARD_GAP, look, useGrid } from "./sight";
import { Side } from "./Side";
import { useLibraryKeys } from "./useLibraryKeys";
import { useMinute } from "./useMinute";
import { useShelves } from "./useShelves";
import "./library.css";
import "./card.css";
import "./side.css";

/** The clips by evening: find the moment, send it. */
export function Library() {
  const list = useRef<HTMLElement>(null);
  const [keys, setKeys] = useState(false);
  const now = new Date(useMinute() * 60_000);
  const today = eveningOf(now);
  const { shelves, query, game, starred } = useShelves(today);
  const grid = useGrid(list);
  const pile = usePlace((p) => p.pile);
  const picking = usePlace((p) => p.picked.size > 0);
  const loaded = useLibrary((l) => l.loaded);
  const isEmpty = useLibrary((l) => l.clips.length === 0);
  const found = shelves.reduce((sum, s) => sum + s.clips.length, 0);
  const whole = !query && !game && !starred;
  const columns = grid?.columns ?? 0;

  useLibraryKeys(() => setKeys(true));
  useVisible();
  useComeBack(list, columns > 0);
  useLayoutEffect(() => {
    if (columns === 0) return;
    settle(shelves, columns);
    look();
  }, [shelves, columns, pile]);
  // The filter of a game whose last clip has gone would show nothing for ever.
  useEffect(() => {
    if (game && loaded && !library.get().clips.some((c) => c.game_name === game)) move({ game: null });
  }, [game, loaded, shelves]);

  return (
    <div className="app">
      <header className="top">
        <LampButton />
        <Find found={found} />
        <JobsButton />
        <SaveButton />
        <SettingsButton />
      </header>
      <div className={picking ? "lib-body is-picking" : "lib-body"}>
        <Side shelves={shelves} today={today} />
        <main
          ref={list}
          className="lib-list"
          tabIndex={-1}
          style={{ "--cols": columns, "--frame": `${grid?.frame ?? 0}px`, "--gap": `${CARD_GAP}px` } as React.CSSProperties}
        >
          <Lines />
          {!loaded ? (
            <Reading />
          ) : shelves.length === 0 ? (
            isEmpty ? (
              <NoClips />
            ) : (
              <NoMatch query={query} game={game} starred={starred} />
            )
          ) : (
            grid &&
            shelves.map((shelf, i) => (
              <Evening
                key={shelf.evening}
                shelf={shelf}
                name={eveningName(shelf.evening, now)}
                beside={besideName(shelf.evening, now)}
                first={i === 0}
                whole={whole}
                columns={columns}
                open={pile && shelf.clips.some((c) => pile.includes(c.id)) ? pile : null}
              />
            ))
          )}
        </main>
        <Bar />
      </div>
      {keys && <KeysDialog onClose={() => setKeys(false)} />}
    </div>
  );
}

/** The program makes pictures of new clips at once only while somebody can see them. */
function useVisible() {
  useEffect(() => {
    const tell = () => void setLibraryVisible(!document.hidden).catch(console.error);
    tell();
    document.addEventListener("visibilitychange", tell);
    const film = watchPreview();
    void readUnsaved();
    if (Object.keys(library.get().offline.clips).length > 0) refreshOnReturn();
    return () => {
      document.removeEventListener("visibilitychange", tell);
      film();
      void setLibraryVisible(false).catch(console.error);
    };
  }, []);
}

/** Back from a clip the Library stands as it was left, with the keyboard at the same card. */
function useComeBack(list: React.RefObject<HTMLElement | null>, isMeasured: boolean) {
  const scroll = useRef(memory.scroll);
  useLayoutEffect(() => {
    if (!isMeasured || !list.current) return;
    list.current.scrollTop = scroll.current;
    look();
    // After the cards near it are on the page, and only when nothing else has it.
    queueMicrotask(() => {
      const { current } = place.get();
      if (current && document.activeElement === document.body) giveKeyboard(current);
    });
  }, [isMeasured, list]);
}
