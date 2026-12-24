// The film of the clip that is open: where it stands, playing only what is kept, and one
// film taking the place of another. It draws nothing itself. The place is known and can be
// moved before there is a film, and also for a clip that this window cannot play.
import { createStore } from "../state/store";
import type { ClipEdit } from "../types";
import { frameStep, keptPieces, lastFrame, playFrom } from "../utils/edit";

/** This close to the end there is nothing left to play. */
const END_MS = 40;

export class Player {
  /** Where the film stands, in milliseconds of the recording. */
  readonly at;
  /** Playing, or about to as soon as the film is there. */
  readonly playing = createStore(false);
  /** A picture of the film that is in stands on the screen. */
  readonly shown = createStore(false);
  /** The address of a film that this window could not play. */
  readonly refused = createStore<string | null>(null);
  readonly loop = createStore(true);
  /** Silent here. What friends hear is not changed by it. */
  readonly quiet = createStore(false);

  private film: HTMLVideoElement | null = null;
  private frame = 0;
  /** Where to go as soon as the film is done with the place it is being sent to. */
  private next: number | null = null;
  /** Another film was put in and is not ready yet. */
  private changing = false;
  /** The place was chosen by hand. Until then Play begins at the beginning. */
  private chosen = false;
  /** What plays is outside of what is kept: somebody looks for a better start or end. */
  private outside = false;

  constructor(
    private readonly edit: () => ClipEdit,
    private readonly clip: { durationMs: number; fps: number },
    at: number
  ) {
    this.at = createStore(at);
  }

  /** Works with this element from now on; the function it gives ends that. */
  attach(film: HTMLVideoElement): () => void {
    this.film = film;
    const stop = new AbortController();
    const on = (event: string, act: () => void) =>
      film.addEventListener(event, act, { signal: stop.signal });
    on("loadedmetadata", () => {
      // Sound without a picture: the film's format is unknown here.
      if (film.videoWidth === 0) return this.refuse();
      film.playbackRate = this.edit().options.speed;
      film.currentTime = this.at.get() / 1000;
    });
    on("seeked", () => {
      if (this.next !== null) return this.send(this.next);
      if (film.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA) this.ready();
    });
    on("loadeddata", () => {
      if (!film.seeking) this.ready();
    });
    on("error", () => this.refuse());
    on("ended", () => this.atEnd());
    // Not by this class: the window lies behind a game.
    on("pause", () => {
      if (!this.changing && !film.ended) this.halt();
    });
    on("emptied", () => this.shown.set(false));
    return () => {
      stop.abort();
      window.cancelAnimationFrame(this.frame);
      film.pause();
      film.removeAttribute("src");
      film.load();
      this.film = null;
    };
  }

  /**
   * Puts a film of this clip in, or (null) takes it out. What plays is stopped first, sound
   * and all, and goes on at the same place.
   */
  show(url: string | null) {
    const { film } = this;
    if (!film || film.getAttribute("src") === url) return;
    this.changing = true;
    film.pause();
    this.shown.set(false);
    this.next = null;
    if (url === null) {
      this.halt();
      film.removeAttribute("src");
    } else {
      film.src = url;
    }
    film.load();
  }

  /** The place where the film is let go of and taken up again (`useRestingFilm`) stays. */
  get address(): string | null {
    return this.film?.getAttribute("src") ?? null;
  }

  play() {
    const edit = this.edit();
    const first = keptPieces(edit)[0]?.[0] ?? edit.start_ms;
    const at = this.at.get();
    const played = at >= edit.end_ms - END_MS && at <= edit.end_ms + END_MS;
    this.outside = this.chosen && !played && (at < edit.start_ms || at > edit.end_ms);
    if (!this.chosen || played) this.go(first);
    else if (!this.outside) this.go(playFrom(edit, at) ?? first);
    this.playing.set(true);
    const { film } = this;
    if (film && !this.changing && film.getAttribute("src")) this.start(film);
  }

  pause() {
    this.halt();
    this.film?.pause();
  }

  toggle() {
    if (this.playing.get()) this.pause();
    else this.play();
  }

  /** The user goes to a place. What plays goes on there, also outside of what is kept. */
  seek(ms: number) {
    const to = Math.round(Math.max(0, Math.min(ms, this.clip.durationMs)));
    const { start_ms, end_ms } = this.edit();
    this.chosen = true;
    this.outside = to < start_ms || to > end_ms;
    this.go(to);
  }

  /** The last picture that is kept; the first is at the start. */
  seekEnd() {
    this.seek(lastFrame(this.edit(), this.clip.fps));
  }

  /** One picture on (1) or back (-1). */
  stepFrame(by: number) {
    this.pause();
    this.seek(Math.min(frameStep(this.at.get(), this.clip.fps, by), this.clip.durationMs));
  }

  setSpeed(speed: number) {
    if (this.film) this.film.playbackRate = speed;
  }

  private go(ms: number) {
    this.at.set(ms);
    this.send(ms);
  }

  /** One place at a time: while the film looks for one, only the newest wish is kept. */
  private send(ms: number) {
    const { film } = this;
    // A film that is not there yet starts at `at` by itself.
    if (!film || film.readyState === 0) return;
    if (film.seeking) {
      this.next = ms;
      return;
    }
    this.next = null;
    film.currentTime = ms / 1000;
  }

  private ready() {
    if (!this.film?.getAttribute("src")) return;
    this.changing = false;
    this.shown.set(true);
    if (this.playing.get()) this.start(this.film);
  }

  private start(film: HTMLVideoElement) {
    film.playbackRate = this.edit().options.speed;
    if (film.paused) void film.play().catch(() => this.halt());
    window.cancelAnimationFrame(this.frame);
    this.frame = window.requestAnimationFrame(this.follow);
  }

  private halt() {
    window.cancelAnimationFrame(this.frame);
    this.playing.set(false);
  }

  /** Once per picture on the screen: tells the place, and jumps over what was cut out. */
  private readonly follow = () => {
    const { film } = this;
    if (!film || !this.playing.get()) return;
    this.frame = window.requestAnimationFrame(this.follow);
    if (film.seeking || this.changing || film.paused) return;
    const now = film.currentTime * 1000;
    const edit = this.edit();
    if (this.outside && now >= edit.start_ms && now < edit.end_ms) this.outside = false;
    if (!this.outside) {
      const goOn = playFrom(edit, now);
      if (goOn === null) return this.atEnd();
      if (goOn !== now) return this.go(goOn);
    }
    this.at.set(Math.min(this.clip.durationMs, Math.round(now)));
  };

  private atEnd() {
    const { film } = this;
    if (!film) return;
    this.outside = false;
    if (!this.loop.get()) {
      this.pause();
      this.go(lastFrame(this.edit(), this.clip.fps));
      return;
    }
    const edit = this.edit();
    this.go(keptPieces(edit)[0]?.[0] ?? edit.start_ms);
    if (film.paused) this.start(film);
  }

  private refuse() {
    const url = this.address;
    if (!url) return;
    this.halt();
    this.shown.set(false);
    this.refused.set(url);
  }
}
