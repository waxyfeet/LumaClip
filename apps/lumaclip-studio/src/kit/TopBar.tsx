// The parts of the bar at the top. Each screen puts its own bar together from them, so
// that the light, Save and the work under way stand in the same place everywhere.
import { useRef, useState } from "react";
import { useConfig } from "../state/config";
import { cancel, dismiss, jobs, openJobs, tryAgain } from "../state/jobs";
import { recordOrStop, saveNow, useHealth } from "../state/recorder";
import { useStore } from "../state/store";
import { openSettings, showRecorder, useView } from "../state/view";
import { clock, count } from "../utils/format";
import { jobStage } from "./controls";
import { Icon } from "./icons";
import { keyCap } from "./keys";
import { Lamp } from "./Lamp";
import { Popover } from "./Popover";

/** The state of the recorder in one line; a click shows what is behind it. */
export function LampButton() {
  const health = useHealth();
  const open = useView((v) => v.recorder);
  return (
    <button
      type="button"
      id="lamp"
      className="lampbtn"
      aria-expanded={open}
      aria-haspopup="dialog"
      onClick={() => showRecorder(!open)}
    >
      <Lamp health={health} />
      <b>{health.title}</b>
      {health.line && <span>{health.line}</span>}
      <Icon name="down" size={16} />
    </button>
  );
}

/** Saves the replay, and says how much of it there is. */
export function SaveButton() {
  const { ready_secs, target_secs, recording_secs } = useHealth();
  const key = useConfig()?.hotkeys.save_replay;
  const [busy, setBusy] = useState(false);
  const secs = Math.floor(ready_secs);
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
        className="btn"
        disabled={secs < 1 || busy}
        title={secs < 1 ? "Nothing is recorded yet that could be saved" : undefined}
        onClick={() => {
          setBusy(true);
          void saveNow().finally(() => setBusy(false));
        }}
      >
        Save last {clock((secs < 1 ? target_secs : secs) * 1000)}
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

/** Copies, posts and files that are being made, wherever they were started. */
export function JobsButton() {
  const open = openJobs(useStore(jobs));
  const button = useRef<HTMLButtonElement>(null);
  const [shown, setShown] = useState(false);
  if (open.length === 0) return null;
  const failed = open.filter((j) => j.state === "failed").length;
  const running = open.find((j) => j.state === "running") ?? null;
  return (
    <>
      <button
        ref={button}
        type="button"
        className="btn plain"
        aria-expanded={shown}
        aria-haspopup="dialog"
        onClick={() => setShown(!shown)}
      >
        {running
          ? jobStage(running) + (open.length > 1 ? ` (1 of ${open.length})` : "")
          : failed === open.length
            ? `${count(failed, "copy", "copies")} did not work`
            : count(open.length, "copy waits", "copies wait")}
        <Icon name="down" size={16} />
      </button>
      {shown && (
        <Popover anchor={button} align="right" label="Work under way" onClose={() => setShown(false)}>
          <ul className="jobs">
            {open.map((job) => (
              <li key={job.id}>
                <span className="cut">{job.title}</span>
                {job.state === "failed" ? (
                  <span className="row">
                    {job.can_retry && (
                      <button type="button" className="link" onClick={() => void tryAgain(job.id)}>
                        Try again
                      </button>
                    )}
                    <button type="button" className="link" onClick={() => void dismiss(job.id)}>
                      Remove
                    </button>
                  </span>
                ) : (
                  <button type="button" className="link" onClick={() => void cancel(job.id)}>
                    Stop
                  </button>
                )}
                <small className={job.state === "failed" ? "bad selectable" : "soft"}>
                  {job.state === "failed" ? job.error : job.state === "waiting" ? "Waiting" : jobStage(job)}
                </small>
                {job.state === "running" && job.progress !== null && (
                  <div className="meter">
                    <i style={{ width: `${job.progress * 100}%` }} />
                  </div>
                )}
              </li>
            ))}
          </ul>
        </Popover>
      )}
    </>
  );
}
