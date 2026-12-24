// What the program prepares for the clip that is open: the film, its sound tracks one by
// one, the pictures for the strip. Answers come in any order and can take long; one for a
// clip that is not open any more changes nothing.
import { useCallback, useEffect, useMemo, useState } from "react";
import {
  prepareEditor,
  prepareEditorSound,
  prepareFilmstrip,
  preparePreviewFilm,
  prepareStripPart,
} from "../api";
import { sentence } from "../state/toasts";
import type { ClipRecord, PreparedAudioLane, StripPicture } from "../types";
import { spreadOver, type StripView } from "./stripView";

const underWay = new Map<string, Promise<unknown>>();

/** Never asks for the same thing twice at a time: two would write the same file. */
function once<T>(what: string, ask: () => Promise<T>): Promise<T> {
  const open = underWay.get(what);
  if (open) return open as Promise<T>;
  const answer = ask().finally(() => underWay.delete(what));
  underWay.set(what, answer);
  return answer;
}

export interface Material {
  /** The address of the recording; null until it is known. */
  film: string | null;
  /** The film for normal screens, when it was made before. */
  preview: string | null;
  /** The sound tracks one by one; null until they are there. */
  lanes: PreparedAudioLane[] | null;
  /** They cannot be had: only the first one is heard here, and it cannot be changed. */
  lanesFailed: boolean;
  /** Pictures of the whole clip. */
  pictures: StripPicture[];
  /** Why the clip cannot be opened. */
  failed: string | null;
}

export const NOTHING: Material = {
  film: null,
  preview: null,
  lanes: null,
  lanesFailed: false,
  pictures: [],
  failed: null,
};

export function useMaterial(clip: ClipRecord): { material: Material; again: () => void } {
  const [material, setMaterial] = useState(NOTHING);
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    let here = true;
    const put = (part: Partial<Material>) => {
      if (here) setMaterial((now) => ({ ...now, ...part }));
    };
    const pictures = (urls: string[]) => put({ pictures: spreadOver(urls, clip.duration_ms) });
    const open = async () => {
      const bundle = await once(`editor ${clip.id}`, () => prepareEditor(clip.id));
      put({ film: bundle.video_url, preview: bundle.proxy_url ?? null });
      if (bundle.filmstrip_urls.length > 0) pictures(bundle.filmstrip_urls);
      else if (here) {
        // Without them the strip is dark, and everything still works.
        void once(`strip ${clip.id}`, () => prepareFilmstrip(clip.id)).then(pictures, console.warn);
      }
      if (clip.tracks.length === 0) return;
      if (bundle.audio_ready && bundle.audio_tracks.length > 0) {
        put({ lanes: bundle.audio_tracks });
      } else if (here) {
        void once(`sound ${clip.id}`, () => prepareEditorSound(clip.id)).then(
          (lanes) => put(lanes.length > 0 ? { lanes } : { lanesFailed: true }),
          (e) => {
            console.warn(e);
            put({ lanesFailed: true });
          }
        );
      }
    };
    setMaterial(NOTHING);
    open().catch((e) => put({ failed: sentence(e) }));
    return () => {
      here = false;
    };
  }, [clip, attempt]);
  return { material, again: useCallback(() => setAttempt((n) => n + 1), []) };
}

/** Making a preview film takes a while; nobody makes the same one twice at a time. */
export const previewFilm = (clipId: string): Promise<string> =>
  once(`preview ${clipId}`, () => preparePreviewFilm(clipId));

/** A part this long has 40 pictures of its own; a longer one makes do with those of the clip. */
const LONGEST_PART_MS = 120_000;
/** The strip has to stand still for this long: while it is dragged nothing is made. */
const STANDS_STILL_MS = 250;

/** The pictures for the part in view: those of the whole clip, and closer ones when it is small. */
export function useStripPictures(clip: ClipRecord, ofClip: StripPicture[], view: StripView): StripPicture[] {
  const [parts, setParts] = useState<{ from: number; to: number; pictures: StripPicture[] }[]>([]);
  const length = view.to - view.from;
  const small = length < clip.duration_ms / 2 && length <= LONGEST_PART_MS;
  const known = parts.some((p) => p.from <= view.from && p.to >= view.to);
  useEffect(() => {
    if (!small || known || ofClip.length === 0) return;
    let here = true;
    const { from, to } = view;
    const timer = window.setTimeout(() => {
      once(`part ${clip.id} ${from} ${to}`, () => prepareStripPart(clip.id, from, to)).then(
        (pictures) => here && setParts((now) => [...now, { from, to, pictures }]),
        console.warn
      );
    }, STANDS_STILL_MS);
    return () => {
      here = false;
      window.clearTimeout(timer);
    };
  }, [clip, view, small, known, ofClip]);
  return useMemo(() => [...ofClip, ...parts.flatMap((p) => p.pictures)], [ofClip, parts]);
}
