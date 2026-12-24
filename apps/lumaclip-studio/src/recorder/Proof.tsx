// The last seconds of the replay as a film: better than any light that says all is well.
import { useState } from "react";
import { playLastSeconds } from "../api";
import { useRestingFilm } from "../kit/film";
import { Icon } from "../kit/icons";
import { sentence } from "../state/toasts";
import { count } from "../utils/format";
import { proofSecs } from "./words";

type Phase = { is: "idle" | "getting" } | { is: "film"; src: string; nr: number } | { is: "failed"; why: string };

/** `main`: this is the button to press here. */
export function Proof({ readySecs, main }: { readySecs: number; main: boolean }) {
  const [phase, setPhase] = useState<Phase>({ is: "idle" });
  const [film, setFilm] = useState<HTMLVideoElement | null>(null);
  const [over, setOver] = useState(false);
  useRestingFilm(film);
  const secs = proofSecs(readySecs);

  const play = async () => {
    if (phase.is === "getting") return;
    const nr = phase.is === "film" ? phase.nr + 1 : 1;
    setPhase({ is: "getting" });
    setOver(false);
    try {
      setPhase({ is: "film", src: await playLastSeconds(secs), nr });
    } catch (e) {
      setPhase({ is: "failed", why: sentence(e) });
    }
  };

  return (
    <div className="rec-proof">
      {phase.is === "film" && (
        <video
          // The next film has the same address: only a new element reads it again.
          key={phase.nr}
          ref={setFilm}
          src={phase.src}
          autoPlay
          playsInline
          disablePictureInPicture
          aria-label="The last seconds that were recorded"
          onClick={(e) => (e.currentTarget.paused ? void e.currentTarget.play() : e.currentTarget.pause())}
          onPlay={() => setOver(false)}
          onEnded={() => setOver(true)}
          onError={(e) => {
            // One that rests behind a game has no address, and that is no error.
            if (e.currentTarget.getAttribute("src")) setPhase({ is: "failed", why: "the film cannot be shown here" });
          }}
        />
      )}
      {(phase.is !== "film" || over) && (
        <div className={over ? "rec-again" : undefined}>
          {secs < 1 && phase.is !== "getting" ? (
            <p className="soft">Nothing is recorded yet. In a few seconds you can watch it here.</p>
          ) : (
            <button
              type="button"
              className={main ? "btn main" : "btn"}
              aria-busy={phase.is === "getting"}
              onClick={() => void play()}
            >
              <Icon name="play" />
              {phase.is === "getting" ? "Reading it back" : `Play the last ${count(secs, "second")}`}
            </button>
          )}
          {phase.is === "failed" && (
            <p className="rec-why" role="alert">
              Not played: {phase.why}
            </p>
          )}
        </div>
      )}
    </div>
  );
}
