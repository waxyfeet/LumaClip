// The parts of the bar at the top. Each screen puts its own bar together from them, so
// that the light, Save and the work under way stand in the same place everywhere.
//
// The recorder tells how it is every second. What has not changed is not drawn again, and
// what counts up keeps its width.
import { useRef, useState } from "react";
import { useConfig } from "../state/config";
import { cancel, copyNow, dismiss, jobs, openJobs, tryAgain } from "../state/jobs";
import { useLibrary } from "../state/library";
import { recordOrStop, saveNow, useHealth } from "../state/recorder";
import { useStore } from "../state/store";
import { toast } from "../state/toasts";
import { openSettings, showRecorder, useView } from "../state/view";
import type { JobInfo } from "../types";
import { clock } from "../utils/format";
import { copyNowText, doneMessage, isToCopy } from "../utils/jobs";
import { whyNothing } from "../utils/lamp";
import { replaySaveUnderWay } from "../utils/pendingSaves";
import { jobStage } from "./controls";
import { Icon } from "./icons";
import { keyCap } from "./keys";
import { Lamp } from "./Lamp";
import { Popover } from "./Popover";

/** The state of the recorder in one line; a click shows what is behind it. */
export function LampButton() {
  const health = useHealth();
  const { title, line, lamp, problems } = health;
  const open = useView((v) => v.recorder);
  const wrong = lamp === "stopped" || lamp === "missing";
  return (
    <>
      <button
        type="button"
        id="lamp"
        className="lampbtn"
        title={line ? `${title}\n${line}` : title}
        aria-expanded={open}
        aria-haspopup="dialog"
        onClick={() => showRecorder(!open)}
      >
        <Lamp health={health} />
        <b>{title}</b>
        {line && <span>{line}</span>}
        <Icon name="down" size={16} />
      </button>
      {/* Read out when it comes about. The line itself counts the seconds. */}
      <span className="unseen" role="status">
        {wrong && [title, ...problems.map((p) => p.text)].join(": ")}
      </span>
    </>
  );
}

/** The recorder does not take a second press that comes sooner than this. */
const AGAIN_AFTER_MS = 1500;

/** Saves the replay, and says how much of it there is. */
export function SaveButton() {
  const health = useHealth();
  const { ready_secs, target_secs, recording_secs } = health;
  const key = useConfig()?.hotkeys.save_replay;
  // Also one that was started with the key.
  const underWay = useLibrary((l) => replaySaveUnderWay(l.saves));
  const [press, setPress] = useState<"saving" | "saved" | "failed" | null>(null);
  const secs = Math.floor(ready_secs);
  const saving = underWay || press === "saving";
  const said = saving ? "Saving" : press === "saved" ? "Saved" : null;

  const save = async () => {
    if (saving || press !== null) return;
    if (secs < 1) return void toast(whyNothing(health), { key: "save" });
    setPress("saving");
    const again = new Promise((r) => window.setTimeout(r, AGAIN_AFTER_MS));
    setPress((await saveNow()) === null ? "failed" : "saved");
    await again;
    setPress(null);
  };
  return (
    <>
      {recording_secs !== null && (
        <button type="button" className="btn" onClick={() => void recordOrStop()}>
          <Icon name="record" />
          Stop recording <span className="num">{clock(recording_secs * 1000)}</span>
        </button>
      )}
      <button
        type="button"
        className={secs < 1 && !said ? "btn save empty" : "btn save"}
        aria-disabled={secs < 1 || saving || press !== null}
        aria-busy={saving}
        title={secs < 1 && !said ? whyNothing(health) : undefined}
        onClick={() => void save()}
      >
        <span>
          <span style={said ? { visibility: "hidden" } : undefined}>
            Save last {clock((secs < 1 ? target_secs : secs) * 1000)}
          </span>
          {said && <span>{said}</span>}
        </span>
        {key && <kbd>{keyCap(key)}</kbd>}
      </button>
    </>
  );
}

export function SettingsButton() {
  return (
    <button
      type="button"
      className="btn plain square"
      aria-label="Settings"
      title="Settings"
      onClick={() => openSettings()}
    >
      <Icon name="gear" />
    </button>
  );
}

/** What the button says about the work under way. One digit takes the place of two. */
function jobsText(open: readonly JobInfo[]): string {
  const running = open.find((j) => j.state === "running");
  if (running) {
    const more = open.filter((j) => j.state === "waiting").length;
    return jobStage(running).replace(/ (\d) %$/, " \u2007$1 %") + (more > 0 ? `, ${more} more` : "");
  }
  const unsure = open.filter((j) => j.unsure).length;
  const failed = open.filter((j) => j.state === "failed").length - unsure;
  const ready = open.filter(isToCopy).length;
  if (failed > 0) return `${failed} did not work`;
  if (unsure > 0) return `${unsure} may not have arrived`;
  if (ready > 0) return ready === 1 ? "A copy is ready" : `${ready} copies are ready`;
  return `${open.length} waiting`;
}

/** Copies, posts and files that are being made, wherever they were started. */
export function JobsButton() {
  const open = openJobs(useStore(jobs));
  // A part of its own: with the last job its list is closed, too, and stays so for the next.
  return open.length > 0 ? <OpenJobs open={open} /> : null;
}

function OpenJobs({ open }: { open: JobInfo[] }) {
  const button = useRef<HTMLButtonElement>(null);
  const [shown, setShown] = useState(false);
  return (
    <>
      <button
        ref={button}
        type="button"
        className="btn plain jobsbtn"
        title="Copies, posts and files that are being made"
        aria-expanded={shown}
        aria-haspopup="dialog"
        onClick={() => setShown(!shown)}
      >
        {open.some((j) => j.state === "failed") && (
          <span className="bad">
            <Icon name="warning" />
          </span>
        )}
        <span className="cut">{jobsText(open)}</span>
        <Icon name="down" size={16} />
      </button>
      {shown && (
        <Popover anchor={button} align="right" label="Work under way" onClose={() => setShown(false)}>
          <ul className="jobs">
            {open.map((job) => (
              <JobRow key={job.id} job={job} />
            ))}
          </ul>
        </Popover>
      )}
    </>
  );
}

function JobRow({ job }: { job: JobInfo }) {
  const failed = job.state === "failed";
  const ready = isToCopy(job);
  const over = failed || ready;
  return (
    <li>
      <span className="cut" title={job.title}>
        {job.title}
      </span>
      <span className="row">
        {failed && job.can_retry && (
          <button type="button" className="link" onClick={() => void tryAgain(job.id)}>
            Try again
          </button>
        )}
        {ready && (
          <button type="button" className="link" onClick={() => void copyNow(job)}>
            {copyNowText(job)}
          </button>
        )}
        <button type="button" className="link" onClick={() => void (over ? dismiss : cancel)(job.id)}>
          {over ? "Remove" : "Stop"}
        </button>
      </span>
      <small className={failed ? "bad selectable" : "soft"}>
        {failed ? job.error : ready ? doneMessage(job) : job.state === "waiting" ? "Waiting" : jobStage(job)}
      </small>
      {job.state === "running" && job.progress !== null && (
        <div className="meter">
          <i style={{ width: `${job.progress * 100}%` }} />
        </div>
      )}
    </li>
  );
}
