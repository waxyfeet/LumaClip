// The proof on the page of the first start: LumaClip records the screen, and the player's
// own key press saves a clip.
import { useCallback, useEffect, useRef, useState } from "react";
import { deleteClips, getTelemetry, onRecorderEvent, trialRecording } from "../api";
import { refreshLibrary } from "../state/library";
import { dismissKey, sentence } from "../state/toasts";

/** Ends by itself after 90 seconds, so it is asked for again and again. */
const ASK_AGAIN_MS = 30_000;

export interface Made {
  id: string;
  ms: number;
  notes: string[];
  /** Only the screen was recorded. A clip of a game is a real one, and never thrown away here. */
  isTest: boolean;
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
    // With its window closed or minimised, LumaClip does not go on recording the screen.
    const askIfSeen = () => {
      if (!document.hidden) void ask();
    };
    askIfSeen();
    const again = window.setInterval(askIfSeen, ASK_AGAIN_MS);
    document.addEventListener("visibilitychange", askIfSeen);
    return () => {
      window.clearInterval(again);
      document.removeEventListener("visibilitychange", askIfSeen);
      void trialRecording(false).catch(console.error);
    };
  }, [isActive, ask]);

  useEffect(() => {
    let isGone = false;
    let stop: (() => void) | undefined;
    void onRecorderEvent(async (event) => {
      if (event.kind !== "nothing_to_save" && event.kind !== "replay_saved") return;
      // What the usual notice says stands on this page itself, and larger.
      dismissKey("save");
      if (event.kind === "nothing_to_save") return setNothing(event.message);
      const isTest = await getTelemetry().then(
        (now) => now.health.game === null,
        () => false
      );
      if (isTest) made.current.push(event.clip_id);
      setNothing(null);
      setKept(false);
      setClip({ id: event.clip_id, ms: event.duration_ms, notes: event.notes, isTest });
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
