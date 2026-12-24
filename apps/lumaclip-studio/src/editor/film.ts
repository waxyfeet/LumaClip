// Which film stands in the picture: the recording, or the film for normal screens that the
// program makes from it. That one is needed for "What friends see", and for recordings
// that this window cannot play.
import { useEffect, useState } from "react";
import { useStore } from "../state/store";
import { sentence } from "../state/toasts";
import { sameTone } from "../utils/edit";
import { previewFilm, type Material } from "./material";
import { useOpen } from "./open";
import { filterOver, type LookFilter } from "./looks";

export interface FilmState {
  /** The film for normal screens is in the picture. */
  preview: boolean;
  /** It is being made. */
  making: boolean;
  /** Why it could not be made. */
  failed: string | null;
  /** The chosen look is laid over it. */
  filtered: LookFilter | null;
  /** Why there is no film at all, in a sentence. */
  trouble: string | null;
}

/** `hold` is called just before one film takes the place of another. */
export function useFilm(film: HTMLVideoElement | null, material: Material, hold: () => void): FilmState {
  const { clip, player, session, friends, natural } = useOpen();
  const wanted = useStore(friends);
  const refused = useStore(player.refused);
  const tone = useStore(session.edit, (e) => e.tone);
  const [made, setMade] = useState<string | null>(null);
  const [failed, setFailed] = useState<string | null>(null);
  const preview = material.preview ?? made;
  const unplayable = refused !== null && refused === material.film;
  const needed = material.film !== null && (wanted || unplayable);

  useEffect(() => {
    if (!needed || preview || failed) return;
    let here = true;
    previewFilm(clip.id).then(
      (url) => here && setMade(url),
      (e) => here && setFailed(sentence(e))
    );
    return () => {
      here = false;
    };
  }, [clip, needed, preview, failed]);
  // Another click on the switch is another try.
  useEffect(() => {
    if (!wanted) setFailed(null);
  }, [wanted]);

  const showPreview = needed && preview !== null && refused !== preview;
  const url = showPreview ? preview : unplayable ? null : material.film;
  useEffect(() => {
    if (!film) return;
    hold();
    player.show(url);
  }, [film, player, url, hold]);

  const making = needed && !preview && !failed;
  return {
    preview: showPreview,
    making,
    failed,
    filtered: wanted && showPreview && !sameTone(tone, natural) ? filterOver(tone, natural) : null,
    trouble: !unplayable || showPreview
      ? null
      : making
        ? "This window cannot play the recording itself. A film that it can play is being made."
        : "This clip cannot be played here. Cutting and sending still work.",
  };
}
