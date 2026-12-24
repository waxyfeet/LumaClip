// "Go through the night": the clips of one evening one after another, and four keys that
// say what becomes of each.
import { useEffect, useRef, useState } from "react";
import { useInFront } from "../kit/front";
import { useKeys } from "../kit/keys";
import { telemetry } from "../state/recorder";
import { useStore } from "../state/store";
import { openLibrary } from "../state/view";
import { ownName, playedAt } from "../utils/clips";
import { eveningName, timeOfDay } from "../utils/evenings";
import { Decide } from "./Decide";
import { Done } from "./Done";
import { Player } from "./Player";
import { Preparing } from "./prepare";
import { Reel } from "./Reel";
import { eveningInWords, type Mark } from "./round";
import { useRound } from "./useRound";
import "./night.css";

const SAID: Record<Mark | "name", string> = {
  star: "Starred",
  keep: "Kept",
  bin: "Goes to the bin",
  name: "Named and kept",
};

/** "M" is the key for the sound and the first letter of many names. Typed faster than this it was the letter. */
const LETTER_MS = 500;

/** The clip that is on is needed now. Anything for later waits until no game needs the PC. */
const gameRuns = () => {
  const health = telemetry.get()?.health;
  return health !== undefined && health.game !== null && health.lamp !== "closed";
};

/** A key that types something. AltGr counts as Ctrl and Alt at once. */
const types = (e: KeyboardEvent) =>
  e.key.length === 1 &&
  e.key !== " " &&
  (e.getModifierState("AltGraph") || (!e.ctrlKey && !e.altKey && !e.metaKey));

export function Night({ evening }: { evening: string }) {
  const round = useRound(evening);
  const { clip, clips, at, ended, said, taken } = round;
  const [preparing] = useState(() => new Preparing());
  const [soundOn, setSoundOn] = useState(true);
  /** The clip that runs and needs nothing more. */
  const [ready, setReady] = useState<string | null>(null);
  const front = useInFront();
  const busy = useStore(telemetry, gameRuns);
  const main = useRef<HTMLElement>(null);
  const field = useRef<HTMLInputElement>(null);
  const soundKeyAt = useRef(-LETTER_MS);
  const id = clip?.id ?? null;

  // The keyboard belongs to this screen: at the start, and whenever what had it is gone.
  useEffect(() => {
    if (!ended && document.activeElement === document.body) main.current?.focus({ preventScroll: true });
  }, [ended, id]);

  useKeys((key, e) => {
    if (ended) return false;
    if (!clip) return key === "Escape" ? (openLibrary(), true) : false;
    const target = e.target as HTMLElement;
    if (target === field.current) {
      if (key !== "Escape") return false;
      field.current.value = ownName(clip) ?? "";
      main.current?.focus({ preventScroll: true });
      return true;
    }
    // The place bar has the arrow keys while it has the keyboard.
    if (target.matches("input[type=range]") && /^(Arrow|Home|End|Page)/.test(key)) return false;
    const act = { ArrowUp: "star", Enter: "keep", ArrowDown: "bin" }[key] as Mark | undefined;
    if (act || key === "ArrowLeft" || key === "ArrowRight" || key === "Escape") {
      // Held down it would decide about clips that nobody has seen.
      if (e.repeat) return true;
      if (act) round.act(act);
      else if (key === "ArrowLeft") round.back();
      else if (key === "ArrowRight") round.skip();
      else round.stop();
      return true;
    }
    if (key === "M") {
      if (e.repeat) return true;
      soundKeyAt.current = performance.now();
      setSoundOn((on) => !on);
      return true;
    }
    if (!types(e) && key !== "F2") return false;
    // This clip is decided about, and the next is not here yet.
    if (said !== null || !field.current) return true;
    const input = field.current;
    input.focus();
    input.select();
    if (key === "F2") return true;
    if (performance.now() - soundKeyAt.current < LETTER_MS) {
      setSoundOn((on) => !on);
      input.value = "m";
    }
    // The field has the keyboard now and gets the letter itself.
    return false;
  });

  if (!clip) return <Nothing evening={evening} leftOut={taken.leftOut} />;
  const next = clips[at + 1];
  const place = `${at + 1} of ${clips.length}`;
  return (
    <div
      className="app night"
      // A click on a button leaves the keyboard where it is: Enter and Space are keys of this screen.
      onMouseDown={(e) => {
        if ((e.target as HTMLElement).closest("button")) e.preventDefault();
      }}
      onPointerUp={(e) => {
        if ((e.target as HTMLElement).matches("input[type=range]")) main.current?.focus({ preventScroll: true });
      }}
    >
      <header className="top">
        <h1 className="night-title">Go through the night</h1>
        <span className="soft cut">
          {eveningName(evening, new Date())}
          {!ended && (
            <>
              , clip <span className="num">{place}</span>
            </>
          )}
        </span>
        <span className="grow" />
        {!ended && (
          <>
            <span className="soft cut">Nothing is deleted until you finish.</span>
            <button type="button" className="btn" onClick={round.stop}>
              Stop here <kbd>Esc</kbd>
            </button>
          </>
        )}
      </header>
      {ended ? (
        <Done
          evening={evening}
          sum={round.sum}
          leaving={round.leaving}
          onTakeBack={round.takeBack}
          onFinish={() => void round.finish()}
          onBack={round.reopen}
        />
      ) : (
        <main ref={main} className="night-mid" tabIndex={-1} aria-label="Go through the night">
          <div className="night-stage">
            {[clip, next].map(
              (c) =>
                c && (
                  <Player
                    key={c.id}
                    clip={c}
                    current={c === clip}
                    mayPrepare={front && (c === clip || (ready === clip.id && !busy))}
                    preparing={preparing}
                    soundOn={soundOn}
                    onSound={() => setSoundOn(!soundOn)}
                    onReady={() => setReady(c.id)}
                    onMoment={() => round.reachedMoment(c)}
                    said={c === clip && said ? SAID[said] : null}
                  />
                )
            )}
          </div>
          <Decide
            clip={clip}
            again={taken.again.has(clip.id)}
            mark={round.markOf(clip)}
            sum={round.sum}
            leftOut={taken.leftOut}
            field={field}
            onAct={round.act}
            onName={round.name}
            // A name says that it stays. A star it has stays, too.
            onNamed={() => round.act(clip.starred ? "star" : "keep", "name")}
          />
        </main>
      )}
      {!ended && <Reel clips={clips} current={clip.id} markOf={round.markOf} onGo={round.goTo} />}
      <p className="unseen" role="status">
        {said
          ? SAID[said]
          : !ended &&
            `${place}: ${ownName(clip) ?? clip.game_name}, ${timeOfDay(playedAt(clip))}${
              taken.again.has(clip.id) ? ", the same moment as the one before" : ""
            }`}
      </p>
    </div>
  );
}

/** An evening without clips, or with none that can be reached now. */
function Nothing({ evening, leftOut }: { evening: string; leftOut: string | null }) {
  return (
    <div className="app night">
      <header className="top">
        <h1 className="night-title">Go through the night</h1>
        <span className="soft">{eveningName(evening, new Date())}</span>
      </header>
      <main className="night-end">
        <div>
          <h1>Nothing to go through</h1>
          <p className="soft night-open">
            {leftOut ?? `There are no clips of ${eveningInWords(evening, new Date())} in the Library any more.`}
          </p>
          <div className="row night-buttons">
            <button type="button" className="btn main big" onClick={openLibrary}>
              Back to the Library <kbd>Esc</kbd>
            </button>
          </div>
        </div>
      </main>
    </div>
  );
}
