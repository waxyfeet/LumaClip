import { useEffect, useLayoutEffect, useRef, useState } from "react";
import { setLibraryVisible } from "../api";
import { JobsButton, LampButton, SaveButton, SettingsButton } from "../kit/TopBar";
import { library, readUnsaved, refreshOnReturn, useLibrary } from "../state/library";
import { besideName, eveningName, eveningOf } from "../utils/evenings";
import { Bar } from "./Bar";
import { NoClips, NoMatch, NoShots, Reading } from "./Empty";
import { Evening } from "./Evening";
import { Find } from "./Find";
import { KeysDialog } from "./KeysDialog";
import { Lines } from "./Lines";
import { giveKeyboard, isFiltered, memory, move, nothingHasKeyboard, place, settle, showCard, usePlace } from "./place";
import { watchPreview } from "./preview";
import { CARD_GAP, look, useGrid } from "./sight";
import { mainOf } from "./shelf";
import { Side } from "./Side";
import { StitchDialog } from "./StitchDialog";
import { useLibraryKeys } from "./useLibraryKeys";
import { useMinute } from "./useMinute";
import { useShelves, type Shown } from "./useShelves";
import "./library.css";
import "./card.css";
import "./side.css";

/** The clips by evening: find the moment, send it. */
export function Library() {
  const list = useRef<HTMLElement>(null);
  const [keys, setKeys] = useState(false);
  const now = new Date(useMinute() * 60_000);
  const today = eveningOf(now);
  const shown = useShelves(today);
  const { shelves, query, game, starred, kind } = shown;
  const grid = useGrid(list);
  const pile = usePlace((p) => p.pile);
  const stitchIds = usePlace((p) => p.stitchIds);
  const picking = usePlace((p) => p.picked.size > 0);
  const allClips = useLibrary((l) => l.clips);
  const loaded = useLibrary((l) => l.loaded);
  const noClips = allClips.length === 0;
  const noShots = useLibrary((l) => l.screenshots.length === 0);
  const shotsLoaded = useLibrary((l) => l.shotsLoaded);
  /** All clips are shown, with or without the screenshots. */
  const whole = kind !== "screenshot" && !isFiltered({ ...shown, kind: "all" });
  const main = mainOf(shelves);
  const columns = grid?.columns ?? 0;

  useLibraryKeys(() => setKeys(true));
  useVisible();
  useComeBack(list, columns > 0);
  useStanding(list, shown, columns, pile);
  // The filter of a game of which everything has gone would show nothing for ever.
  useEffect(() => {
    const { clips, screenshots } = library.get();
    if (game && loaded && ![...clips, ...screenshots].some((c) => c.game_name === game)) move({ game: null });
  }, [game, loaded, shelves]);

  return (
    <div className="app">
      <header className="top">
        <LampButton />
        <Find shelves={shelves} />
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
            <Reading what="clips" />
          ) : shelves.length === 0 ? (
            noShots && kind === "screenshot" ? (
              shotsLoaded ? <NoShots /> : <Reading what="screenshots" />
            ) : noClips && (noShots || kind === "clip") ? (
              <NoClips />
            ) : (
              <NoMatch query={query} game={game} starred={starred} kind={kind} />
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
                main={i === main}
                whole={whole}
                columns={columns}
                open={pile && shelf.clips.some((c) => pile.includes(c.id)) ? pile : null}
              />
            ))
          )}
          {/* Only screenshots so far: how to get clips is said below them. */}
          {loaded && noClips && whole && shelves.length > 0 && main < 0 && <NoClips />}
        </main>
        <Bar />
      </div>
      {keys && <KeysDialog onClose={() => setKeys(false)} />}
      {stitchIds && (
        <StitchDialog
          clipIds={stitchIds}
          clips={allClips}
          onClose={() => move({ stitchIds: null })}
        />
      )}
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

/**
 * Keeps in step with the cards as they stand. What is looked for begins at the top. When
 * the search is over, the list is where it was before, or at the clip that was found.
 */
function useStanding(
  list: React.RefObject<HTMLElement | null>,
  { shelves, query, game, starred, kind }: Shown,
  columns: number,
  pile: readonly string[] | null
) {
  const filter = JSON.stringify([query, game, starred, kind]);
  const last = useRef(filter);
  useLayoutEffect(() => {
    if (columns === 0) return;
    const { current } = place.get();
    const { scroll } = memory;
    settle(shelves, columns);
    if (last.current !== filter && list.current) {
      last.current = filter;
      const { before } = memory;
      const now = place.get().current;
      if (isFiltered({ query, game, starred, kind })) {
        list.current.scrollTop = 0;
        memory.before = { scroll: before?.scroll ?? scroll, current: before ? before.current : current, then: now };
      } else if (before) {
        memory.before = null;
        const isFound = now !== null && now !== before.then;
        list.current.scrollTop = before.scroll;
        if (!isFound) move({ current: before.current });
        else queueMicrotask(() => showCard(now));
      }
    }
    look();
  }, [list, shelves, filter, columns, pile, query, game, starred, kind]);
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
      const { shot } = memory;
      memory.shot = null;
      if (shot && nothingHasKeyboard()) {
        document.querySelector<HTMLElement>(`[data-shot="${CSS.escape(shot)}"]`)?.focus({ preventScroll: true });
      }
      const { current } = place.get();
      if (current && nothingHasKeyboard()) giveKeyboard(current);
    });
  }, [isMeasured, list]);
}
