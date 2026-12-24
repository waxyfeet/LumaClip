// The one white button of the screen, and what stands below it once a file is finished.
import { useEffect, useRef, useState, type ReactNode } from "react";
import { copyExportedFile, showInFolder } from "../../api";
import { jobStage, type useJobButton } from "../../kit/controls";
import { Icon, type IconName } from "../../kit/icons";
import { toast, toastError } from "../../state/toasts";
import type { JobResult } from "../../types";
import { describeResult } from "../../utils/jobs";

type JobButtonState = ReturnType<typeof useJobButton>;

interface MainButtonProps {
  /** From `useJobButton`, so that a key can start it, too. */
  job: JobButtonState;
  icon: IconName;
  done: string;
  keys?: string;
  disabled?: boolean;
  children: ReactNode;
}

export function MainButton({ job: { phase, job, run }, icon, done, keys, disabled, children }: MainButtonProps) {
  const text =
    phase === "working" ? jobStage(job) : phase === "done" ? done : phase === "failed" ? "Did not work. Try again" : null;
  return (
    <>
      <button
        type="button"
        className={`btn main big job ${phase}`}
        disabled={disabled}
        aria-busy={phase === "working"}
        style={{ "--fill": `${(phase === "working" ? (job?.progress ?? 0) : 0) * 100}%` } as React.CSSProperties}
        onClick={() => void run()}
      >
        <Icon name={phase === "done" ? "ok" : phase === "failed" ? "warning" : icon} />
        {text ?? children}
        {keys && text === null && <kbd>{keys}</kbd>}
      </button>
      {/* Read out at the start and at the end, not with every percent. */}
      <span className="unseen" role="status">
        {phase === "working" ? job?.stage : phase === "idle" ? "" : text}
      </span>
      {phase === "failed" && <p className="bad small selectable">{job?.error}</p>}
    </>
  );
}

/** The file that a job made last, for as long as the clip is open. */
export function useFinished({ job }: JobButtonState): JobResult | null {
  const [file, setFile] = useState<JobResult | null>(null);
  const known = useRef<string | null>(null);
  useEffect(() => {
    if (job?.state !== "done" || !job.result || known.current === job.id) return;
    known.current = job.id;
    setFile(job.result);
  }, [job]);
  return file;
}

/** "Show in folder" and "Copy the file" for it. */
export function FinishedFile({ file, children }: { file: JobResult; children?: ReactNode }) {
  const path = file.paths[0];
  if (!path) return null;
  return (
    <div className="ed-finished">
      <p className="small cut" title={path}>
        {path.split(/[\\/]/).pop()}
        <small className="soft">{describeResult(file)}</small>
      </p>
      {file.notes.map((note) => (
        <p key={note} className="small soft">
          {note}
        </p>
      ))}
      <div className="row">
        <button type="button" className="btn" onClick={() => void showInFolder(path).catch((e) => toastError("Not shown", e))}>
          Show in folder
        </button>
        <button
          type="button"
          className="btn"
          onClick={() =>
            void copyExportedFile(path).then(
              () => toast("The file is copied. Press Ctrl+V where you want it."),
              (e) => toastError("Not copied", e)
            )
          }
        >
          Copy the file
        </button>
      </div>
      {children}
    </div>
  );
}
