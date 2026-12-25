// The end of a round: what it came to, and the clips to delete. Until the button here is
// pressed nothing has been deleted.
import { useEffect, useRef } from "react";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { pictureOf } from "../state/library";
import type { ClipRecord } from "../types";
import { ownName, playedAt } from "../utils/clips";
import { timeOfDay } from "../utils/evenings";
import { clock, count, formatBytes } from "../utils/format";
import { afterText, eveningInWords, pileText, type Tally } from "./round";

/** Enter kept the last clip a moment ago. The same key must not delete by accident. */
const DEAF_MS = 700;

interface DoneProps {
  evening: string;
  sum: Tally;
  leaving: boolean;
  onTakeBack: (ids: string[]) => void;
  /** Does it, and goes to the Library. */
  onFinish: () => void;
  /** To the clips again. */
  onBack: () => void;
}

export function Done({ evening, sum, leaving, onTakeBack, onFinish, onBack }: DoneProps) {
  const page = useRef<HTMLElement>(null);
  const openedAt = useRef(performance.now());
  useEffect(() => page.current?.focus({ preventScroll: true }), []);
  useKeys((key, e) => {
    if (key === "Escape" || key === "ArrowLeft") {
      if (!e.repeat) onBack();
      return true;
    }
    if (key !== "Enter") return false;
    if (!e.repeat && performance.now() - openedAt.current > DEAF_MS) onFinish();
    return true;
  });

  const { pile } = sum;
  const facts: [string, number][] = [
    ["Starred", sum.starred],
    ["Kept", sum.kept],
    ["Named", sum.named],
  ];
  return (
    <main ref={page} className="night-end" tabIndex={-1} aria-labelledby="night-done">
      <div>
        <h1 id="night-done">Done with {eveningInWords(evening, new Date())}</h1>
        <dl className="night-facts-end">
          {facts.map(
            ([what, n]) =>
              n > 0 && (
                <div key={what}>
                  <dt>{what}</dt>
                  <dd>{n}</dd>
                </div>
              )
          )}
        </dl>
        {sum.open > 0 && (
          <p className="soft night-open">
            {count(sum.open, "clip")} {sum.open === 1 ? "was" : "were"} not looked at. {sum.open === 1 ? "It waits" : "They wait"}{" "}
            for the next time.
          </p>
        )}
        {pile.length > 0 && (
          <section aria-labelledby="night-pile">
            <h2 id="night-pile">{pileText(pile.length, sum.pileBytes)}</h2>
            <ul className="night-pile">
              {pile.map((clip) => (
                <PileClip
                  key={clip.id}
                  clip={clip}
                  onKeep={() => {
                    onTakeBack([clip.id]);
                    page.current?.focus({ preventScroll: true });
                  }}
                />
              ))}
            </ul>
          </section>
        )}
        <div className="row night-buttons">
          <button type="button" className="btn main big" disabled={leaving} onClick={onFinish}>
            {pile.length > 0 ? `Delete ${count(pile.length, "clip")}` : "Back to the Library"}
            <kbd>↵</kbd>
          </button>
          {pile.length > 0 && (
            <button
              type="button"
              className="btn big plain"
              disabled={leaving}
              onClick={() => onTakeBack(pile.map((c) => c.id))}
            >
              Keep them all
            </button>
          )}
          <span className="grow" />
          <button type="button" className="btn big plain" disabled={leaving} onClick={onBack}>
            Back to the clips <kbd>Esc</kbd>
          </button>
        </div>
        {pile.length > 0 && <p className="soft small night-after">{afterText(pile.length)}</p>}
      </div>
    </main>
  );
}

function PileClip({ clip, onKeep }: { clip: ClipRecord; onKeep: () => void }) {
  const picture = pictureOf(clip);
  const name = ownName(clip) ?? clip.game_name;
  return (
    <li>
      <span className="night-thumb">{picture && <img src={picture} alt="" draggable={false} />}</span>
      <span className="night-what">
        <b className="cut" title={name}>
          {name}
        </b>
        <small className="cut">
          {timeOfDay(playedAt(clip))}, {clock(clip.duration_ms)}, {formatBytes(clip.file_size_bytes)}
        </small>
      </span>
      <button type="button" className="btn" aria-label={`Keep ${name}`} onClick={onKeep}>
        <Icon name="undo" />
        Keep it
      </button>
    </li>
  );
}
