import { Fragment, useMemo } from "react";
import { telemetry } from "../state/recorder";
import { pictureOf, useLibrary } from "../state/library";
import { useStore } from "../state/store";
import type { ClipRecord } from "../types";
import { timeOfDay } from "../utils/evenings";
import { nightLineOf, LONGEST_BREAK_MS, spell } from "./nightLine";
import { goTo } from "./place";
import type { Shelf } from "./shelf";
import { useMinute } from "./useMinute";

/** The game that is running, also while nothing of it is recorded. */
const useRunningGame = () =>
  useStore(telemetry, (t) => (t && t.health.lamp !== "closed" ? t.health.game : null));

const percent = (share: number) => `${share * 100}%`;

/** What was played this evening, when clips were saved, and what is missing. */
export function EveningLine({ shelf }: { shelf: Shelf }) {
  const sessions = useLibrary((l) => l.sessions);
  const running = useRunningGame();
  const minute = useMinute();
  const line = useMemo(() => {
    const goesOn = running !== null && sessions.at(-1)?.game_name === running;
    return nightLineOf(shelf, sessions, goesOn ? minute * 60_000 : null);
  }, [shelf, sessions, running, minute]);
  if (!line) return null;
  const goesOn = running !== null && line.stretches.at(-1)?.game === running;
  return (
    <div className="lib-line">
      <div className="lib-stretches">
        {line.stretches.map((s, i) => {
          const long = s.breakBefore * 60_000 > LONGEST_BREAK_MS;
          return (
            <Fragment key={s.id}>
              {i > 0 && (
                <span className={long ? "lib-break is-long" : "lib-break"} style={long ? undefined : { flexGrow: s.breakBefore }}>
                  {long && `${spell(Math.round(s.breakBefore / 60) * 3_600_000)} later`}
                </span>
              )}
              <div className="lib-game" style={{ flexGrow: s.minutes }} title={`${s.game}, from ${timeOfDay(new Date(s.startedAt))}`}>
                <GamePicture clips={shelf.clips} game={s.game} />
                {s.gaps.map((g) => (
                  <i key={g.from} className="lib-gap" title={g.reason} style={{ left: percent(g.from), width: percent(g.to - g.from) }} />
                ))}
                <b className="cut">{s.game}</b>
                {s.marks.map((m) => (
                  <button
                    key={m.key}
                    type="button"
                    className="lib-mark"
                    tabIndex={-1}
                    aria-label={`The clip from ${timeOfDay(new Date(s.startedAt + m.at * s.minutes * 60_000))}`}
                    title={timeOfDay(new Date(s.startedAt + m.at * s.minutes * 60_000))}
                    style={{ left: percent(m.at) }}
                    onClick={() => goTo(m.key, "center")}
                  />
                ))}
                {goesOn && i === line.stretches.length - 1 && <i className="lib-now" title="Now" />}
              </div>
            </Fragment>
          );
        })}
      </div>
      <p>
        <span className="num">{timeOfDay(new Date(line.startedAt))}</span>
        <span>{line.sentence}</span>
        <span className="num">{timeOfDay(new Date(line.endedAt))}</span>
      </p>
    </div>
  );
}

/** A picture of the game, from this evening when there is one. */
function GamePicture({ clips, game }: { clips: readonly ClipRecord[]; game: string }) {
  const address = useLibrary((l) => {
    const fits = (c: ClipRecord) => c.game_name === game && Boolean(c.thumbnail_path);
    const clip = clips.find(fits) ?? l.clips.find(fits);
    return clip ? pictureOf(clip, l) : null;
  });
  return address && <img src={address} alt="" draggable={false} onError={(e) => e.currentTarget.remove()} />;
}
