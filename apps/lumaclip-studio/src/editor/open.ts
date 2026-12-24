// What the parts of the screen share about the clip that is open.
import { createContext, useContext, useEffect, useState } from "react";
import { library, useLibrary } from "../state/library";
import { createStore, type Store } from "../state/store";
import type { ClipRecord, ToneMapParams } from "../types";
import { momentOf } from "../utils/clips";
import { Planner } from "./planner";
import { Player } from "./player";
import { EditSession } from "./session";
import { viewOf, type StripView } from "./stripView";

/** Stays the same object while the clip is open: what changes is in its stores. */
export interface OpenClip {
  /** As it was when it was opened, for what does not change. Name and star: `useClip`. */
  clip: ClipRecord;
  session: EditSession;
  player: Player;
  planner: Planner;
  /** The part of the recording that fills the strip. */
  view: Store<StripView>;
  /** "What friends see" instead of the HDR original. */
  friends: Store<boolean>;
  /** The look the program gives an HDR clip on normal screens by itself. */
  natural: ToneMapParams;
}

function openUp(clip: ClipRecord, natural: ToneMapParams): OpenClip {
  const session = new EditSession(clip, natural);
  const edit = session.now;
  // The film stands where the picture is from that was there before it: nothing jumps.
  const moment = momentOf(clip);
  const at = moment >= edit.start_ms && moment < edit.end_ms ? moment : edit.start_ms;
  return {
    clip,
    session,
    natural,
    player: new Player(
      () => session.edit.get(),
      { durationMs: clip.duration_ms, fps: clip.fps },
      at
    ),
    planner: new Planner(clip, session),
    view: createStore(viewOf(edit, clip.duration_ms)),
    friends: createStore(false),
  };
}

/** Opens a clip for as long as the component is on screen. */
export function useOpenedClip(clip: ClipRecord, natural: ToneMapParams): OpenClip {
  const [open] = useState(() => openUp(clip, natural));
  useEffect(() => {
    const { session, planner, player, view } = open;
    let shown = session.now;
    // The strip follows when a step is done, not while something is dragged. A change of
    // the sound leaves it where the user has moved it.
    const follow = () => {
      const { start_ms, end_ms } = session.now;
      if (start_ms !== shown.start_ms || end_ms !== shown.end_ms) {
        view.set(viewOf(session.now, clip.duration_ms));
      }
      shown = session.now;
    };
    const stop = [
      planner.start(),
      session.history.subscribe(follow),
      session.edit.subscribe(() => player.setSpeed(session.edit.get().options.speed)),
    ];
    const keep = () => void session.save();
    // The window can be gone a moment after it lost the front.
    window.addEventListener("blur", keep);
    window.addEventListener("pagehide", keep);
    return () => {
      window.removeEventListener("blur", keep);
      window.removeEventListener("pagehide", keep);
      for (const s of stop) s();
      keep();
    };
  }, [open, clip]);
  return open;
}

export const OpenClipContext = createContext<OpenClip | null>(null);

export function useOpen(): OpenClip {
  const open = useContext(OpenClipContext);
  if (!open) throw new Error("No clip is open");
  return open;
}

/** The clip as the Library has it now. */
export function useClip(): ClipRecord {
  const { clip } = useOpen();
  return useLibrary((l) => l.clips.find((c) => c.id === clip.id)) ?? clip;
}

export const clipNow = (clip: ClipRecord): ClipRecord =>
  library.get().clips.find((c) => c.id === clip.id) ?? clip;
