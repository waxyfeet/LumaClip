// The proof on the page of the first start: LumaClip records the screen, and the player's
// own key press saves a clip.
import { useCallback, useEffect, useRef, useState } from "react";
import { deleteClips, onRecorderEvent, trialRecording } from "../api";
import { refreshLibrary } from "../state/library";
import { sentence } from "../state/toasts";

/** Ends by itself after 90 seconds, so it is asked for again and again. */
const ASK_AGAIN_MS = 30_000;

export interface Made {
  id: string;
  ms: number;
  notes: string[];
}

export function useProof(isActive: boolean) {
  const [problem, setProblem] = useState<string | null>(null);
  const [clip, setClip] = useState<Made | null>(null);
  /** The key was pressed, but there was nothing to save yet. */
  const [nothing, setNothing] = useState<string | null>(null);
  const [isKept, setKept] = useState(false);
  const made = useRef<string[]>([]);
  const kept = useRef(new Set<string>());

  const ask = useCallback(
    () =>
      trialRecording(true).then(
        () => setProblem(null),
        (e) => setProblem(sentence(e))
      ),
    []
  );
  useEffect(() => {
    if (!isActive) return;
    void ask();
    const again = window.setInterval(() => void ask(), ASK_AGAIN_MS);
    return () => {
      window.clearInterval(again);
      void trialRecording(false).catch(console.error);
    };
  }, [isActive, ask]);

  useEffect(() => {
    let isGone = false;
    let stop: (() => void) | undefined;
    void onRecorderEvent((event) => {
      if (event.kind === "nothing_to_save") return setNothing(event.message);
      if (event.kind !== "replay_saved") return;
      made.current.push(event.clip_id);
      setNothing(null);
      setKept(false);
      setClip({ id: event.clip_id, ms: event.duration_ms, notes: event.notes });
    }).then((unlisten) => (isGone ? unlisten() : (stop = unlisten)));
    return () => {
      isGone = true;
      stop?.();
    };
  }, []);

  const keep = (yes: boolean) => {
    if (!clip) return;
    if (yes) kept.current.add(clip.id);
    else kept.current.delete(clip.id);
    setKept(yes);
  };
  /** The clips of the test go, unless they are to be kept. */
  const clearUp = async () => {
    const ids = made.current.filter((id) => !kept.current.has(id));
    made.current = [];
    if (ids.length > 0) await deleteClips(ids);
    void refreshLibrary();
  };
  return { problem, clip, nothing, isKept, keep, clearUp, ask };
}
