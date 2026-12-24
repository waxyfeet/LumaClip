// What a clip needs to be watched here: a film that the page can play, and its sound
// tracks as files of their own (a page plays only the first track of a film).
import { useEffect, useState } from "react";
import { prepareEditorSound, preparePreviewFilm } from "../api";
import { useLibrary } from "../state/library";
import { sentence } from "../state/toasts";
import type { ClipRecord, PreparedAudioLane } from "../types";
import { offlineBadge, unreachablePlaceOf } from "../utils/offline";
import type { Preparing } from "./prepare";

/** Whoever goes past a clip quickly does not need its sound. */
const SETTLE_MS = 250;

export interface Playable {
  /** The film's address; null while it waits for its turn. */
  src: string | null;
  /** "own": the clip itself. "getting": a film that this page can play is being made. */
  film: "own" | "getting" | "preview" | "failed";
  /** Why it cannot be played. */
  trouble: string | null;
  /** Null: not ready, or not needed. */
  lanes: PreparedAudioLane[] | null;
  /** "game": only the game is heard, the other tracks are not ready. */
  sound: "all" | "game" | "none";
  /** Nothing more is being got ready for this clip. */
  settled: boolean;
  /** To be called when the page cannot play what it was given. */
  cannotPlay: () => void;
}

/** `wanted`: may be got ready now (it is on screen, or it is the next and there is time). */
export function usePlayable(clip: ClipRecord, wanted: boolean, preparing: Preparing): Playable {
  const mediaBase = useLibrary((l) => l.mediaBase);
  const away = useLibrary((l) => unreachablePlaceOf(l.offline.clips, clip.id));
  const [begun, setBegun] = useState(wanted);
  const [film, setFilm] = useState<Playable["film"]>("own");
  const [preview, setPreview] = useState<string | null>(null);
  const [trouble, setTrouble] = useState<string | null>(null);
  const [lanes, setLanes] = useState<PreparedAudioLane[] | null>(null);
  const [soundFailed, setSoundFailed] = useState(false);
  const { id } = clip;

  // Once it was given to the page it stays: the next clip is not loaded twice.
  if (wanted && !begun) setBegun(true);

  const makeFilm = wanted && film === "getting";
  useEffect(() => {
    if (!makeFilm) return;
    let on = true;
    preparing.get(`film ${id}`, () => preparePreviewFilm(id), () => on).then(
      (address) => {
        if (!on || address === null) return;
        setPreview(address);
        setFilm("preview");
      },
      (e) => {
        if (!on) return;
        setTrouble(sentence(e));
        setFilm("failed");
      }
    );
    return () => {
      on = false;
    };
  }, [makeFilm, id, preparing]);

  const severalTracks = clip.tracks.length > 1;
  const makeSound = wanted && severalTracks && lanes === null && !soundFailed;
  useEffect(() => {
    if (!makeSound) return;
    let on = true;
    const timer = window.setTimeout(() => {
      preparing.get(`sound ${id}`, () => prepareEditorSound(id), () => on).then(
        (got) => {
          if (on && got) setLanes(got);
        },
        (e) => {
          console.error(e);
          if (on) setSoundFailed(true);
        }
      );
    }, SETTLE_MS);
    return () => {
      on = false;
      window.clearTimeout(timer);
    };
  }, [makeSound, id, preparing]);

  const own = `${mediaBase}/video/${id}?v=${clip.file_size_bytes}`;
  return {
    src: begun && mediaBase && film !== "failed" ? (preview ?? own) : null,
    film,
    trouble: film === "failed" ? (away ? offlineBadge(away).detail : trouble) : null,
    lanes,
    sound: clip.tracks.length === 0 ? "none" : severalTracks && lanes === null ? "game" : "all",
    settled: film !== "getting" && (!severalTracks || lanes !== null || soundFailed),
    cannotPlay: () => {
      if (film === "own") setFilm("getting");
      else if (film === "preview") {
        setTrouble("the copy that was made for this window cannot be played either");
        setFilm("failed");
      }
    },
  };
}
