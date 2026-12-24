// One clip with its place bar and its sound. Two of them are on the screen at most: the
// clip one looks at and, unseen, the next one, which waits where it will start.
import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { useLaneSound, useRestingFilm } from "../kit/film";
import { pictureOf, useLibrary } from "../state/library";
import type { ClipRecord } from "../types";
import { momentOf } from "../utils/clips";
import { clock } from "../utils/format";
import type { Preparing } from "./prepare";
import { startOf } from "./round";
import { usePlayable } from "./usePlayable";

interface PlayerProps {
  clip: ClipRecord;
  /** The one to look at. The other one is the next. */
  current: boolean;
  /** Getting ready is allowed now. */
  mayPrepare: boolean;
  preparing: Preparing;
  soundOn: boolean;
  onSound: () => void;
  /** Runs, and nothing more is being got ready for it: there is time for the next clip. */
  onReady: () => void;
  /** Played up to its moment. */
  onMoment: () => void;
  /** Stands over the film for a moment: what was just decided. */
  said: string | null;
}

export function Player({ clip, current, mayPrepare, preparing, soundOn, onSound, onReady, onMoment, said }: PlayerProps) {
  const [film, setFilm] = useState<HTMLVideoElement | null>(null);
  const [playing, setPlaying] = useState(false);
  const [loaded, setLoaded] = useState(false);
  const has = usePlayable(clip, mayPrepare, preparing);
  // Its picture may change while one looks: read again with every new one.
  useLibrary((l) => l.pictures);
  const picture = pictureOf(clip);
  const { src, lanes } = has;
  const from = startOf(clip) / 1000;

  useEffect(() => {
    if (film && src) film.currentTime = from;
  }, [film, src, from]);
  // Refused, or behind a game: the button under the film shows that it does not run.
  useEffect(() => {
    if (film && src && current) void film.play().catch(() => undefined);
  }, [film, src, current]);
  useRestingFilm(film);
  const mix = useMemo(
    () => (soundOn || !lanes ? null : lanes.map((l) => ({ track_index: l.track_index, muted: true, gain: 1 }))),
    [soundOn, lanes]
  );
  useLaneSound(film, current ? lanes : null, mix);
  useEffect(() => {
    if (film) film.volume = soundOn ? 1 : 0;
  }, [film, soundOn]);

  const ready = current && has.settled && (loaded || has.film === "failed");
  const tell = useRef({ onReady, onMoment });
  tell.current = { onReady, onMoment };
  useEffect(() => {
    if (ready) tell.current.onReady();
  }, [ready]);

  const toggle = () => {
    if (!film || !src) return;
    if (!film.paused) return film.pause();
    if (film.ended) film.currentTime = from;
    void film.play().catch(() => undefined);
  };
  useKeys(
    (key, e) => {
      if (key !== "Space") return false;
      if (!e.repeat) toggle();
      return true;
    },
    { active: current }
  );

  return (
    <div className="night-player" hidden={!current}>
      <div
        className="night-fit"
        style={{ "--ratio": clip.width > 0 && clip.height > 0 ? clip.width / clip.height : 16 / 9 } as CSSProperties}
      >
        <div className="night-film">
          <video
            ref={setFilm}
            src={src ?? undefined}
            poster={picture ?? undefined}
            preload={current ? "auto" : "metadata"}
            playsInline
            disablePictureInPicture
            aria-label="The clip"
            onClick={toggle}
            onPlay={() => setPlaying(true)}
            onPause={() => setPlaying(false)}
            onCanPlayThrough={() => setLoaded(true)}
            onError={has.cannotPlay}
            // A film whose picture the page cannot read is played as sound only.
            onLoadedMetadata={(e) => e.currentTarget.videoWidth === 0 && has.cannotPlay()}
          />
          {has.film === "getting" && <p className="night-over">Getting this clip ready</p>}
          {has.film === "failed" && (
            <p className="night-over">
              This clip cannot be played here
              <small>{has.trouble}</small>
            </p>
          )}
          {said && <p className="night-said">{said}</p>}
        </div>
        <div className="night-line">
          <button
            type="button"
            className="btn plain square"
            aria-label={playing ? "Stop" : "Play"}
            title={`${playing ? "Stop" : "Play"} (Space)`}
            disabled={has.film === "failed"}
            onClick={toggle}
          >
            <Icon name={playing ? "pause" : "play"} />
          </button>
          <Place
            film={film}
            clip={clip}
            disabled={has.film === "failed"}
            onMoment={() => tell.current.onMoment()}
          />
          <SoundButton on={soundOn} sound={has.sound} onClick={onSound} />
        </div>
      </div>
    </div>
  );
}

const SOUND = { all: "Sound on", game: "Game sound only", none: "No sound" };
const SOUND_WHY = {
  all: "Every sound track of the clip is heard",
  game: "Voices and music are tracks of their own. They join in when they are ready",
  none: "This clip was recorded without sound",
};

function SoundButton({ on, sound, onClick }: { on: boolean; sound: keyof typeof SOUND; onClick: () => void }) {
  const heard = on && sound !== "none";
  return (
    <button
      type="button"
      className="btn plain night-sound"
      title={on || sound === "none" ? SOUND_WHY[sound] : "Nothing of the clip is heard"}
      disabled={sound === "none"}
      onClick={onClick}
    >
      <Icon name={heard ? "volume" : "muted"} />
      <span>{on || sound === "none" ? SOUND[sound] : "Sound off"}</span>
      <kbd>M</kbd>
    </button>
  );
}

interface PlaceProps {
  film: HTMLVideoElement | null;
  clip: ClipRecord;
  disabled: boolean;
  onMoment: () => void;
}

/** The place in the clip: a click or a drag goes there. The moment is marked on it. */
function Place({ film, clip, disabled, onMoment }: PlaceProps) {
  const bar = useRef<HTMLInputElement>(null);
  const time = useRef<HTMLSpanElement>(null);
  /** Where a drag wants to be while the film is still on its way to an earlier place. */
  const wanted = useRef<number | null>(null);
  const whole = clip.duration_ms;
  const moment = momentOf(clip);
  const start = startOf(clip);
  const reached = useRef(onMoment);
  reached.current = onMoment;

  // Moved with every picture of the film, without drawing the screen again.
  useEffect(() => {
    if (!film) return;
    let there = false;
    const show = () => {
      // Before the film has loaded it says 0, and it will start further on.
      const at = wanted.current ?? (film.readyState > 0 ? film.currentTime * 1000 : start);
      const text = clock(at);
      if (bar.current) {
        bar.current.value = String(at);
        if (time.current?.textContent !== text) bar.current.setAttribute("aria-valuetext", `${text} of ${clock(whole)}`);
      }
      if (time.current && time.current.textContent !== text) time.current.textContent = text;
      if (!film.paused && at >= moment && !there) {
        there = true;
        reached.current();
      }
    };
    const arrived = () => {
      const next = wanted.current;
      wanted.current = null;
      if (next !== null && Math.abs(film.currentTime * 1000 - next) > 20) film.currentTime = next / 1000;
      show();
    };
    let frame = 0;
    const step = () => {
      show();
      frame = film.requestVideoFrameCallback(step);
    };
    step();
    film.addEventListener("seeked", arrived);
    film.addEventListener("ended", show);
    return () => {
      film.cancelVideoFrameCallback(frame);
      film.removeEventListener("seeked", arrived);
      film.removeEventListener("ended", show);
    };
  }, [film, whole, moment, start]);

  const goTo = (ms: number) => {
    if (!film) return;
    wanted.current = ms;
    if (time.current) time.current.textContent = clock(ms);
    if (film.seeking) return;
    film.currentTime = ms / 1000;
  };
  return (
    <>
      <div className="night-place">
        <input
          ref={bar}
          type="range"
          min={0}
          max={whole}
          step="any"
          disabled={disabled}
          defaultValue={start}
          aria-label={`Place in the clip. The moment is at ${clock(moment)}`}
          onChange={(e) => goTo(Number(e.currentTarget.value))}
        />
        <i style={{ left: `${(moment / whole) * 100}%` }} />
      </div>
      <span className="night-time num">
        <span ref={time}>{clock(start)}</span> / {clock(whole)}
      </span>
    </>
  );
}
