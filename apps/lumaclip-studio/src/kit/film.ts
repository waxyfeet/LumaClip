// What every film in the window needs: the sound tracks of a clip, and rest while a game
// is running.
import { useEffect, useRef } from "react";
import { telemetry } from "../state/recorder";
import type { PreparedAudioLane, TrackMixSetting } from "../types";

/** Further away from the picture than this, sound is moved back to it. */
const DRIFT_SECS = 0.05;

type Mix = readonly Pick<TrackMixSetting, "track_index" | "muted" | "gain">[];

/** Plays sound files in step with a film, until `close`. */
class LaneSound {
  private readonly ctx = new AudioContext();
  private readonly lanes: { index: number; sound: HTMLAudioElement; volume: GainNode }[] = [];
  private readonly stop = new AbortController();

  constructor(
    private readonly film: HTMLVideoElement,
    lanes: readonly PreparedAudioLane[]
  ) {
    for (const lane of lanes) {
      if (!lane.audio_url) continue;
      const sound = new Audio();
      sound.crossOrigin = "anonymous";
      sound.preload = "auto";
      sound.src = lane.audio_url;
      const volume = this.ctx.createGain();
      this.ctx.createMediaElementSource(sound).connect(volume).connect(this.ctx.destination);
      this.lanes.push({ index: lane.track_index, sound, volume });
    }
    const on = (events: string, act: () => void) => {
      for (const e of events.split(" ")) film.addEventListener(e, act, { signal: this.stop.signal });
    };
    on("playing seeked ratechange", () => this.follow());
    on("timeupdate", () => this.keepUp());
    on("pause waiting seeking ended emptied", () => this.rest());
    // The page plays the first track of the film by itself.
    film.muted = true;
    this.follow();
  }

  mix(mix: Mix) {
    for (const lane of this.lanes) {
      const m = mix.find((t) => t.track_index === lane.index);
      const gain = m ? (m.muted ? 0 : m.gain) : 1;
      // A short slope: a jump would click.
      lane.volume.gain.setTargetAtTime(gain, this.ctx.currentTime, 0.015);
    }
  }

  close() {
    this.stop.abort();
    for (const { sound } of this.lanes) {
      sound.pause();
      sound.removeAttribute("src");
      sound.load();
    }
    this.film.muted = false;
    void this.ctx.close().catch(() => undefined);
  }

  private follow() {
    const { film } = this;
    if (film.paused || film.seeking) return this.rest();
    void this.ctx.resume().catch(() => undefined);
    for (const { sound } of this.lanes) {
      sound.playbackRate = film.playbackRate;
      sound.currentTime = film.currentTime;
      void sound.play().catch(() => undefined);
    }
  }

  private keepUp() {
    if (this.film.paused || this.film.seeking) return;
    for (const { sound } of this.lanes) {
      if (Math.abs(sound.currentTime - this.film.currentTime) > DRIFT_SECS && !sound.ended) {
        sound.currentTime = this.film.currentTime;
      }
    }
  }

  private rest() {
    for (const { sound } of this.lanes) sound.pause();
    // A sound output that is open keeps the sound device awake.
    void this.ctx.suspend().catch(() => undefined);
  }
}

/**
 * Plays the sound tracks of a clip with its film: a page can only play the first one.
 * Pass null until the tracks are ready; until then the film is heard with that first one.
 */
export function useLaneSound(
  film: HTMLVideoElement | null,
  lanes: readonly PreparedAudioLane[] | null,
  mix: Mix | null = null
) {
  const sound = useRef<LaneSound | null>(null);
  const wanted = useRef(mix);
  wanted.current = mix;
  useEffect(() => {
    if (!film || !lanes || lanes.length === 0) return;
    const playing = new LaneSound(film, lanes);
    playing.mix(wanted.current ?? []);
    sound.current = playing;
    return () => {
      sound.current = null;
      playing.close();
    };
  }, [film, lanes]);
  useEffect(() => {
    if (mix) sound.current?.mix(mix);
  }, [mix]);
}

/** A film that nobody looks at gives its memory on the graphics card back after this. */
const RELEASE_MS = 60_000;

/** The recorder looks for games and there is none. */
const noGameRuns = () => {
  const lamp = telemetry.get()?.health.lamp;
  return lamp === "waiting" || lamp === "closed";
};

/**
 * Stops a film while the window lies behind a game: decoding it takes from the game. After
 * a minute the film is let go of, too; it comes back, paused at the same place, with the
 * window. Give the element a `poster`: that is what stands there meanwhile.
 */
export function useRestingFilm(film: HTMLVideoElement | null) {
  useEffect(() => {
    if (!film) return;
    let released: { src: string; at: number } | null = null;
    let timer = 0;
    const release = () => {
      const src = film.getAttribute("src");
      if (!src) return;
      released = { src, at: film.currentTime };
      film.removeAttribute("src");
      film.load();
    };
    const look = () => {
      if (!document.hidden && document.hasFocus()) {
        window.clearTimeout(timer);
        timer = 0;
        // Another film may have been put in meanwhile.
        if (released && !film.getAttribute("src")) {
          film.src = released.src;
          film.currentTime = released.at;
        }
        released = null;
      } else if (document.hidden || !noGameRuns()) {
        film.pause();
        if (!timer) timer = window.setTimeout(release, RELEASE_MS);
      }
    };
    const events: [EventTarget, string][] = [
      [window, "blur"],
      [window, "focus"],
      [document, "visibilitychange"],
    ];
    for (const [target, name] of events) target.addEventListener(name, look);
    // A game that starts while the film plays behind another window.
    const stopHearing = telemetry.subscribe(look);
    return () => {
      window.clearTimeout(timer);
      for (const [target, name] of events) target.removeEventListener(name, look);
      stopHearing();
    };
  }, [film]);
}
