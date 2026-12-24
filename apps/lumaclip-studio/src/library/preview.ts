// The moving picture under the mouse: seven silent seconds around the moment of a clip.
// There is one film for the whole Library; it is put into the card that asks for it, and
// the still picture stays under it until the film really shows something.
import { library, seen } from "../state/library";
import { isInFront } from "../state/start";
import type { ClipRecord } from "../types";
import { momentOf } from "../utils/clips";
import { unreachablePlaceOf } from "../utils/offline";

const REST_MS = 300;
const BEFORE_MS = 5000;
const AFTER_MS = 2000;

let film: HTMLVideoElement | null = null;
let shown: { id: string; from: number; to: number } | null = null;
let resting = 0;
/** Clips this page cannot play: their picture stays. */
const unplayable = new Set<string>();

function makeFilm(): HTMLVideoElement {
  const made = document.createElement("video");
  made.muted = true;
  made.playsInline = true;
  made.disablePictureInPicture = true;
  made.className = "lib-film";
  made.setAttribute("aria-hidden", "true");
  const again = () => {
    if (!shown) return;
    made.currentTime = shown.from;
    void made.play().catch(() => undefined);
  };
  made.addEventListener("loadedmetadata", again);
  made.addEventListener("ended", again);
  made.addEventListener("timeupdate", () => {
    if (shown && made.currentTime >= shown.to) again();
  });
  made.addEventListener("playing", () => {
    if (!shown || made.classList.contains("is-on")) return;
    made.classList.add("is-on");
    seen([shown.id]);
  });
  made.addEventListener("error", () => {
    if (!shown || !made.getAttribute("src")) return;
    unplayable.add(shown.id);
    stopPreview();
  });
  return made;
}

export function stopPreview() {
  window.clearTimeout(resting);
  if (!film || !shown) return;
  shown = null;
  film.pause();
  film.classList.remove("is-on");
  film.removeAttribute("src");
  // Lets go of the file and of the memory for its pictures.
  film.load();
  film.remove();
}

function play(clip: ClipRecord, host: HTMLElement) {
  const { mediaBase, offline } = library.get();
  if (!isInFront() || unplayable.has(clip.id) || unreachablePlaceOf(offline.clips, clip.id)) return;
  stopPreview();
  const moment = momentOf(clip);
  shown = {
    id: clip.id,
    from: Math.max(0, moment - BEFORE_MS) / 1000,
    to: Math.min(clip.duration_ms, moment + AFTER_MS) / 1000,
  };
  film ??= makeFilm();
  host.append(film);
  film.src = `${mediaBase}/video/${clip.id}`;
}

/** The mouse came onto a picture: the film starts when it stays there for a moment. */
export function mouseRests(clip: ClipRecord, host: HTMLElement) {
  window.clearTimeout(resting);
  resting = window.setTimeout(() => play(clip, host), REST_MS);
}

/** Space: plays the preview, or stops it. */
export function togglePreview(clip: ClipRecord, host: HTMLElement) {
  if (shown?.id === clip.id) stopPreview();
  else play(clip, host);
}

/** While the Library is on screen. Behind another window nothing plays. */
export function watchPreview(): () => void {
  const away = () => {
    if (!isInFront()) stopPreview();
  };
  window.addEventListener("blur", away);
  document.addEventListener("visibilitychange", away);
  return () => {
    window.removeEventListener("blur", away);
    document.removeEventListener("visibilitychange", away);
    stopPreview();
  };
}
