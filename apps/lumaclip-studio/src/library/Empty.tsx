import { useEffect, useState } from "react";
import { addLostClips, findLostClips } from "../api";
import { keyCap } from "../kit/keys";
import { useConfig } from "../state/config";
import { refreshLibrary, useLibrary } from "../state/library";
import { toast, toastError } from "../state/toasts";
import type { LostClip } from "../types";
import { count } from "../utils/format";
import { showAll, type Filter } from "./place";

/** There is no clip at all yet. */
export function NoClips() {
  const config = useConfig();
  const key = config?.hotkeys.save_replay;
  const [lost, setLost] = useState<LostClip[]>([]);
  const [adding, setAdding] = useState(false);

  // An empty Library with videos in its folder has lost its list: only then this is asked.
  useEffect(() => {
    let gone = false;
    findLostClips()
      .then((found) => !gone && setLost(found))
      .catch(console.error);
    return () => {
      gone = true;
    };
  }, []);

  const add = async () => {
    setAdding(true);
    try {
      const added = await addLostClips(lost.map((c) => c.path));
      toast(`${count(added, "video")} added.`);
      await refreshLibrary();
    } catch (e) {
      toastError("Not added", e);
      setAdding(false);
    }
  };

  return (
    <div className="lib-empty">
      <h1>No clips yet</h1>
      <p className="soft">
        {key ? (
          <>
            Play something and press <kbd>{keyCap(key)}</kbd> when it was good.
          </>
        ) : (
          "Play something, and press Save when it was good."
        )}
      </p>
      {lost.length > 0 && (
        <div className="lib-lost">
          <p>
            {count(lost.length, "video")} in the clips folder {lost.length === 1 ? "is" : "are"} not in the Library.
          </p>
          <button type="button" className="btn" disabled={adding} onClick={() => void add()}>
            {lost.length === 1 ? "Add it" : "Add them"}
          </button>
        </div>
      )}
    </div>
  );
}

/** Only screenshots are to be shown, and there is none. */
export function NoShots() {
  const key = useConfig()?.hotkeys.take_screenshot;
  return (
    <div className="lib-empty">
      <h1>No screenshots</h1>
      <p className="soft">
        {key ? (
          <>
            Press <kbd>{keyCap(key)}</kbd> in a game to take one.
          </>
        ) : (
          "In Settings, under Keys, you can choose a key to take one."
        )}
      </p>
    </div>
  );
}

/** Nothing fits what is looked for. */
export function NoMatch({ query, game, starred, kind }: Filter) {
  const which = [starred && "with a star", game && `of ${game}`].filter(Boolean).join(" ");
  return (
    <div className="lib-empty">
      <h1>
        No {kind === "screenshot" ? kind : "clip"} {which} {query && `matches "${query}"`}
      </h1>
      <button type="button" className="btn" onClick={showAll}>
        {query && !which && kind === "all" ? "Empty the search" : "Show everything"}
      </button>
    </div>
  );
}

/** A list that takes longer than a blink says so; a quick one never flickers. */
export function Reading({ what }: { what: "clips" | "screenshots" }) {
  const [late, setLate] = useState(false);
  const failed = useLibrary((l) => l.error !== null);
  useEffect(() => {
    const timer = window.setTimeout(() => setLate(true), 400);
    return () => window.clearTimeout(timer);
  }, []);
  return late && !failed && <p className="lib-empty soft">Reading your {what}</p>;
}
