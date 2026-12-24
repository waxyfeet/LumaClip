// What every film in the window needs: the sound tracks of a clip, and rest while a game
// is running.
import { useEffect, useRef } from "react";
import { telemetry } from "../state/recorder";
import { isInFront } from "../state/start";
import type { PreparedAudioLane, TrackMixSetting } from "../types";

/** Further from the picture than this, sound catches up with it, until it is this close. */
const OFF_SECS = 0.03;
const IN_STEP_SECS = 0.01;
/** Further away than this it jumps to its place. Only then: every jump is a gap one hears. */
const JUMP_SECS = 0.35;
/** The most it plays faster or slower to catch up, and how fast a difference goes. */
const CATCH_UP = 0.1;
const CATCH_UP_SECS = 0.6;
/** Sound that has only just started may still have to find its place. */
const SETTLE_MS = 900;
/** An open sound output keeps the sound device awake; opening it again takes a moment. */
const SLEEP_AFTER_MS = 1500;

type Mix = readonly Pick<TrackMixSetting, "track_index" | "muted" | "gain">[];

interface Lane {
  index: number;
  sound: HTMLAudioElement;
  volume: GainNode;
  /** When it was last moved to its place. */
  moved: number;
}

/** Plays sound files in step with a film, until `close`. */
class LaneSound {
  private readonly ctx = new AudioContext();
  private lanes: Lane[] = [];
  private readonly stop = new AbortController();
  private readonly mutedBefore: boolean;
  private wanted: Mix = [];
  /** The lanes are heard, and the film's own sound is not. */
  private heard = false;
  private sleep = 0;

  constructor(
    private readonly film: HTMLVideoElement,
    lanes: readonly PreparedAudioLane[]
  ) {
    const { signal } = this.stop;
    this.mutedBefore = film.muted;
    for (const { track_index: index, audio_url } of lanes) {
      const sound = new Audio();
      sound.crossOrigin = "anonymous";
      sound.preload = "auto";
      sound.src = audio_url;
      const volume = this.ctx.createGain();
      volume.gain.value = 0;
      this.ctx.createMediaElementSource(sound).connect(volume).connect(this.ctx.destination);
      const lane: Lane = { index, sound, volume, moved: 0 };
      sound.addEventListener("error", () => this.lose(lane), { signal });
      this.lanes.push(lane);
    }
    const on = (events: string, act: () => void) => {
      for (const e of events.split(" ")) film.addEventListener(e, act, { signal });
    };
    on("play", () => this.getReady());
    on("playing seeked", () => this.follow());
    on("timeupdate ratechange", () => this.keepUp());
    on("pause waiting ended emptied", () => this.rest());
    on("seeking", () => {
      this.rest();
      this.getReady();
    });
    // A film that plays keeps its own sound until the lanes are in step: no gap.
    if (film.paused) this.takeOver();
    else this.getReady();
    this.follow();
  }

  mix(mix: Mix) {
    this.wanted = mix;
    if (this.heard) this.setVolumes();
  }

  close() {
    this.stop.abort();
    window.clearTimeout(this.sleep);
    for (const { sound } of this.lanes) {
      sound.pause();
      sound.removeAttribute("src");
      sound.load();
    }
    this.film.muted = this.mutedBefore;
    void this.ctx.close().catch(() => undefined);
  }

  private setVolumes() {
    for (const lane of this.lanes) {
      const m = this.wanted.find((t) => t.track_index === lane.index);
      const gain = m ? (m.muted ? 0 : m.gain) : 1;
      // A short slope: a jump would click.
      lane.volume.gain.setTargetAtTime(gain, this.ctx.currentTime, 0.015);
    }
  }

  private takeOver() {
    if (this.heard || this.lanes.length === 0) return;
    this.heard = true;
    // The page plays the first track of the film by itself.
    this.film.muted = true;
    this.setVolumes();
  }

  /** A lane that cannot be played. Without any the film is heard with its own sound again. */
  private lose(lane: Lane) {
    this.lanes = this.lanes.filter((l) => l !== lane);
    if (this.lanes.length > 0 || !this.heard) return;
    this.heard = false;
    this.film.muted = this.mutedBefore;
  }

  /** Where the sound has to be now to be heard with this picture. */
  private place(): number {
    const { film, ctx } = this;
    return film.currentTime + (ctx.baseLatency + (ctx.outputLatency || 0)) * film.playbackRate;
  }

  private moveTo(lane: Lane, place: number) {
    lane.sound.currentTime = place;
    lane.moved = performance.now();
  }

  /** The film is about to play from here: opens the output and moves the sound there. */
  private getReady() {
    if (this.film.paused || this.lanes.length === 0) return;
    window.clearTimeout(this.sleep);
    this.sleep = 0;
    void this.ctx.resume().catch(() => undefined);
    const place = this.place();
    for (const lane of this.lanes) {
      const { sound } = lane;
      if (sound.paused && Math.abs(sound.currentTime - place) > IN_STEP_SECS) this.moveTo(lane, place);
    }
  }

  private follow() {
    const { film } = this;
    if (film.paused || film.seeking || film.readyState < HTMLMediaElement.HAVE_FUTURE_DATA) return;
    this.getReady();
    for (const { sound } of this.lanes) {
      sound.playbackRate = film.playbackRate;
      // Playing a lane that ends before the film would start it from the beginning.
      if (sound.paused && !(film.currentTime >= sound.duration)) void sound.play().catch(() => undefined);
    }
  }

  private keepUp() {
    const { film } = this;
    if (film.paused || film.seeking) return;
    const place = this.place();
    let inStep = true;
    for (const lane of this.lanes) {
      const { sound } = lane;
      if (sound.paused || sound.ended) continue;
      const ahead = sound.currentTime - place;
      if (Math.abs(ahead) > JUMP_SECS && performance.now() - lane.moved > SETTLE_MS) {
        this.moveTo(lane, place);
        inStep = false;
        continue;
      }
      const close = sound.playbackRate === film.playbackRate ? OFF_SECS : IN_STEP_SECS;
      const by = Math.abs(ahead) <= close ? 0 : -ahead / CATCH_UP_SECS;
      const rate = film.playbackRate * (1 + Math.max(-CATCH_UP, Math.min(CATCH_UP, by)));
      if (sound.playbackRate !== rate) sound.playbackRate = rate;
      if (Math.abs(ahead) > OFF_SECS) inStep = false;
    }
    if (inStep) this.takeOver();
  }

  private rest() {
    for (const { sound } of this.lanes) sound.pause();
    window.clearTimeout(this.sleep);
    this.sleep = window.setTimeout(() => void this.ctx.suspend().catch(() => undefined), SLEEP_AFTER_MS);
  }
}

/**
 * Plays the sound tracks of a clip with its film: a page can only play the first one.
 * Pass null until the tracks are ready; until then the film is heard with that first one.
 * Without a `mix` all tracks are heard as they were recorded.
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
    const playable = lanes?.filter((lane) => lane.audio_url !== "") ?? [];
    if (!film || playable.length === 0) return;
    const playing = new LaneSound(film, playable);
    playing.mix(wanted.current ?? []);
    sound.current = playing;
    return () => {
      sound.current = null;
      playing.close();
    };
  }, [film, lanes]);
  useEffect(() => sound.current?.mix(mix ?? []), [mix]);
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
    let released: { src: string; at: number; speed: number } | null = null;
    let timer = 0;
    const release = () => {
      const src = film.getAttribute("src");
      if (!src) return;
      released = { src, at: film.currentTime, speed: film.playbackRate };
      film.removeAttribute("src");
      film.load();
    };
    const look = () => {
      if (isInFront()) {
        window.clearTimeout(timer);
        timer = 0;
        // Another film may have been put in meanwhile.
        if (released && !film.getAttribute("src")) {
          film.src = released.src;
          film.currentTime = released.at;
          film.playbackRate = released.speed;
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
      // Started by something that took a while, when the window was already behind.
      [film, "play"],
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
