// One clip: cut it, see what friends get, send it. Nothing is decided by leaving: the edit
// is kept with the clip, and what is being sent goes on.
import { useCallback, useEffect, useRef, useState } from "react";
import { defaultTone, setOpenClip } from "../api";
import { jobStage } from "../kit/controls";
import { Icon } from "../kit/icons";
import { useKeys } from "../kit/keys";
import { cancel, jobs } from "../state/jobs";
import { useLibrary } from "../state/library";
import { useStore } from "../state/store";
import { openLibrary } from "../state/view";
import type { ClipRecord, JobInfo, ToneMapParams } from "../types";
import { Head } from "./Head";
import { KeysHelp } from "./KeysHelp";
import { USUAL_TONE } from "./looks";
import { useMaterial } from "./material";
import { OpenClipContext, useOpenedClip } from "./open";
import { Overview } from "./Overview";
import { Picture } from "./Picture";
import { Times } from "./KeptFrame";
import { Send } from "./send/Send";
import { Sound } from "./Sound";
import { Strip } from "./Strip";
import { Tools } from "./Tools";
import "./picture.css";
import "./tools.css";
import "./overview.css";
import "./strip.css";
import "./send.css";
// Last: it says how the others get smaller.
import "./editor.css";

/** Asked for once: it does not change while the program runs. */
let naturalTone: ToneMapParams | null = null;

function useNaturalTone(): ToneMapParams | null {
  const [tone, setTone] = useState(naturalTone);
  useEffect(() => {
    if (tone) return;
    let here = true;
    const take = (t: ToneMapParams) => {
      naturalTone = t;
      if (here) setTone(t);
    };
    defaultTone().then(take, () => take(USUAL_TONE));
    return () => {
      here = false;
    };
  }, [tone]);
  return tone;
}

export function Editor({ clipId }: { clipId: string }) {
  const clip = useLibrary((l) => l.clips.find((c) => c.id === clipId));
  const loaded = useLibrary((l) => l.loaded);
  const natural = useNaturalTone();

  useEffect(() => {
    const say = (id: string | null) => void setOpenClip(id).catch(console.warn);
    const gone = () => say(null);
    say(clipId);
    window.addEventListener("pagehide", gone);
    return () => {
      window.removeEventListener("pagehide", gone);
      gone();
    };
  }, [clipId]);

  if (!clip) return loaded ? <Gone /> : null;
  // The picture is there at once; this answer takes no longer than one frame.
  if (!natural) return null;
  // A file that was replaced is opened anew: other lengths, other pictures.
  return <Opened key={`${clip.file_size_bytes} ${clip.duration_ms}`} clip={clip} natural={natural} />;
}

function Opened({ clip: first, natural }: { clip: ClipRecord; natural: ToneMapParams }) {
  // As it was when it was opened: a new name or a star does not open it once more.
  const [clip] = useState(first);
  const open = useOpenedClip(clip, natural);
  const { material, again } = useMaterial(clip);
  const [help, setHelp] = useState(false);
  const closeHelp = useCallback(() => setHelp(false), []);
  const freeKeyboard = useFreeKeyboard();
  const changing = useStore(jobs, (all) => all.find((j) => changesFile(j, clip.id)) ?? null);
  useKeys((key) => {
    if (key !== "?") return false;
    setHelp(true);
    return true;
  });
  return (
    <OpenClipContext value={open}>
      <div className="app">
        <Head />
        {material.failed !== null && !changing ? (
          <Failed reason={material.failed} again={again} />
        ) : (
          <div className="ed-body" onFocus={freeKeyboard}>
            <main className="ed-main" inert={changing !== null}>
              <Picture material={changing ? LET_GO : material} />
              <Tools />
              <Overview />
              <Strip material={material} />
              <Times />
              <Sound failed={material.lanesFailed} />
              <button type="button" className="btn plain square ed-help" aria-label="Keys" title="Keys (?)" onClick={() => setHelp(true)}>
                <Icon name="help" />
              </button>
            </main>
            <Send inert={changing !== null} />
            {changing && <Changing job={changing} />}
          </div>
        )}
      </div>
      {help && <KeysHelp onClose={closeHelp} />}
    </OpenClipContext>
  );
}

const changesFile = (job: JobInfo, clipId: string) =>
  (job.kind === "replace_original" || job.kind === "shrink") &&
  (job.state === "waiting" || job.state === "running") &&
  job.clip_ids.includes(clipId);

/** No film while the file is replaced: Windows would refuse. The still stays. */
const LET_GO = {
  film: null,
  preview: null,
  lanes: null,
  lanesFailed: false,
  pictures: [],
  failed: null,
};

/** Over the picture while its recording is replaced. The rest of the window stays usable. */
function Changing({ job }: { job: JobInfo }) {
  useKeys((key) => !["Escape", "PageUp", "PageDown", "?"].includes(key));
  return (
    <div className="ed-changing" role="status">
      <h3>{job.kind === "shrink" ? "Making the recording smaller" : "Replacing the recording"}</h3>
      <p className="soft num">{jobStage(job)}</p>
      <div className="meter">
        <i style={{ width: `${(job.progress ?? 0) * 100}%` }} />
      </div>
      <div className="row">
        <p className="small soft grow">You can go on with other clips.</p>
        <button type="button" className="btn" onClick={() => void cancel(job.id)}>
          Stop
        </button>
      </div>
    </div>
  );
}

function Failed({ reason, again }: { reason: string; again: () => void }) {
  return (
    <div className="ed-failed" role="alert">
      <h2>This clip does not open</h2>
      <p className="soft selectable">{reason}</p>
      <div className="row">
        <button type="button" className="btn main" onClick={again}>
          Try again
        </button>
        <button type="button" className="btn" onClick={openLibrary}>
          Back to the Library
        </button>
      </div>
    </div>
  );
}

function Gone() {
  useKeys((key) => {
    if (key !== "Escape") return false;
    openLibrary();
    return true;
  });
  return (
    <div className="app">
      <header className="top" />
      <div className="ed-failed" role="alert">
        <h2>This clip is not in the Library any more</h2>
        <button type="button" className="btn main" onClick={openLibrary}>
          Back to the Library
        </button>
      </div>
    </div>
  );
}

/**
 * A button that was clicked with the mouse does not keep the keyboard, so that Space plays
 * and does not press it once more. Whoever goes there with Tab keeps the focus.
 */
function useFreeKeyboard() {
  const byMouse = useRef(false);
  useEffect(() => {
    const stop = new AbortController();
    const on = { capture: true, signal: stop.signal };
    window.addEventListener("pointerdown", () => (byMouse.current = true), on);
    window.addEventListener("keydown", () => (byMouse.current = false), on);
    return () => stop.abort();
  }, []);
  return useCallback((e: React.FocusEvent<HTMLElement>) => {
    // Menus and dialogs are drawn elsewhere and need it.
    if (byMouse.current && e.target instanceof HTMLButtonElement && e.currentTarget.contains(e.target)) {
      e.target.blur();
    }
  }, []);
}
